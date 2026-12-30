//! Kiro CLI (`kiro-cli`):
//! - v2: `<local_data>/kiro-cli/data.sqlite3` (`conversations_v2`).
//! - v3: `$KIRO_HOME/sessions/cli/*.json` with sibling `*.jsonl`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::Value;

use super::Lines;
use super::memory::{Found, Known};
use crate::session::{Agent, Details, Log, Session};

const MAX_META_BYTES: u64 = 2 * 1024 * 1024;

/// `known_v2` are the sessions of the database from the last time. They stay if it cannot be read at
/// this moment.
pub fn list(
    data_dir: &Path,
    sessions_dir: &Path,
    known: &mut Known,
    known_v2: &mut Vec<Found>,
    all: bool,
) -> Vec<Found> {
    let db = data_dir.join("data.sqlite3");
    if !db.is_file() {
        known_v2.clear();
    } else if let Some(found) =
        super::database(&db).and_then(|conn| list_v2(&conn, &db, known_v2).ok())
    {
        *known_v2 = found;
    }
    let mut by_id: HashMap<String, Found> = known_v2
        .iter()
        .map(|found| (found.session.id.clone(), found.clone()))
        .collect();
    let meta_files: Vec<_> = super::entries(sessions_dir)
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "json"))
        .map(|p| [p.clone(), p.with_extension("jsonl")])
        .collect();
    let v3 = known.sessions(
        &meta_files,
        |f| f,
        &[],
        all,
        |files| session_v3(&files[0], &files[1]),
    );
    for found in v3 {
        let replace = by_id
            .get(&found.session.id)
            .is_none_or(|old| found.session.updated >= old.session.updated);
        if replace {
            by_id.insert(found.session.id.clone(), found);
        }
    }
    by_id.into_values().collect()
}

fn epoch(raw: i64) -> SystemTime {
    if raw >= 10_000_000_000 {
        UNIX_EPOCH + Duration::from_millis(raw.max(0) as u64)
    } else {
        UNIX_EPOCH + Duration::from_secs(raw.max(0) as u64)
    }
}

/// A conversation is one JSON text and can be many megabytes long. It is only read if it is new or
/// has changed, its size is known without that.
fn list_v2(db: &Connection, file: &Path, known: &[Found]) -> rusqlite::Result<Vec<Found>> {
    let known: HashMap<_, _> = known
        .iter()
        .map(|found| {
            let Session { cwd, id, .. } = &found.session;
            ((cwd.as_path(), id.as_str()), found)
        })
        .collect();
    let mut stmt = db.prepare(
        "SELECT key, conversation_id, octet_length(value), updated_at FROM conversations_v2",
    )?;
    let mut value =
        db.prepare("SELECT value FROM conversations_v2 WHERE key = ?1 AND conversation_id = ?2")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for (cwd, id, size, updated_at) in rows.flatten() {
        if cwd.is_empty() || id.is_empty() {
            continue;
        }
        let updated = epoch(updated_at);
        let stamp = Some((updated, size.cast_unsigned()));
        if let Some(&found) = known.get(&(Path::new(&cwd), id.as_str()))
            && found.stamp == stamp
        {
            out.push(found.clone());
            continue;
        }
        let value = value.query_row([&cwd, &id], |row| row.get::<_, String>(0));
        let title = value
            .ok()
            .and_then(|value| v2_prompts(&value).into_iter().next())
            .and_then(|p| super::title(&p))
            .unwrap_or_else(|| id.clone());
        out.push(Found {
            session: Session {
                agent: Agent::Kiro,
                id,
                title,
                cwd: PathBuf::from(cwd),
                branch: None,
                updated,
                logs: vec![Log {
                    path: file.to_owned(),
                    until: None,
                }],
            },
            stamp,
        });
    }
    Ok(out)
}

fn session_v3(meta_path: &Path, events_path: &Path) -> Option<Session> {
    if fs::metadata(meta_path).ok()?.len() > MAX_META_BYTES {
        return None;
    }
    let meta: Value = serde_json::from_slice(&fs::read(meta_path).ok()?).ok()?;
    let stem = meta_path.file_stem()?.to_str()?;
    let id = [
        meta["session_id"].as_str(),
        meta["sessionId"].as_str(),
        meta["id"].as_str(),
        meta["session"]["id"].as_str(),
        meta["metadata"]["sessionId"].as_str(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| !s.is_empty())
    .unwrap_or(stem);
    let cwd = [
        meta["cwd"].as_str(),
        meta["workingDirectory"].as_str(),
        meta["session"]["cwd"].as_str(),
        meta["metadata"]["cwd"].as_str(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| !s.is_empty())?;
    let meta_time = [
        &meta["updated_at"],
        &meta["created_at"],
        &meta["updatedAt"],
        &meta["lastUpdated"],
        &meta["modifiedAt"],
        &meta["createdAt"],
    ]
    .into_iter()
    .filter_map(parse_ts)
    .max();
    let (event_time, first_prompt) = scan_v3_events(events_path);
    let updated = event_time
        .or(meta_time)
        .unwrap_or_else(|| super::modified(meta_path));
    let title = [
        meta["title"].as_str(),
        meta["name"].as_str(),
        meta["session"]["title"].as_str(),
        meta["metadata"]["title"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find_map(super::title)
    .or_else(|| first_prompt.as_deref().and_then(super::title))
    .unwrap_or_else(|| id.to_owned());
    let branch = meta["gitBranch"]
        .as_str()
        .or_else(|| meta["git"]["branch"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let log_path = if events_path.is_file() {
        events_path.to_owned()
    } else {
        meta_path.to_owned()
    };
    Some(Session {
        agent: Agent::Kiro,
        id: id.to_owned(),
        title,
        cwd: PathBuf::from(cwd),
        branch,
        updated,
        logs: vec![Log {
            path: log_path,
            until: None,
        }],
    })
}

fn parse_ts(value: &Value) -> Option<SystemTime> {
    match value {
        Value::Number(n) => Some(epoch(n.as_i64()?)),
        Value::String(s) => super::parse_iso_time(s),
        _ => None,
    }
}

fn scan_v3_events(path: &Path) -> (Option<SystemTime>, Option<String>) {
    let Ok(mut lines) = Lines::open(path) else {
        return (None, None);
    };
    let mut latest = None;
    let mut first = None;
    while let Some(line) = lines.next_line() {
        let Some(row) = super::parse(line) else {
            continue;
        };
        let role = match row["kind"].as_str() {
            Some("Prompt") => Some("user"),
            Some("AssistantMessage") => Some("assistant"),
            _ => row["role"]
                .as_str()
                .or_else(|| row["message"]["role"].as_str())
                .or_else(|| row["data"]["role"].as_str()),
        };
        if !matches!(role, Some("user" | "assistant")) {
            continue;
        }
        let ts = [
            &row["data"]["meta"]["timestamp"],
            &row["timestamp"],
            &row["createdAt"],
            &row["message"]["timestamp"],
        ]
        .into_iter()
        .filter_map(parse_ts)
        .max();
        latest = latest.max(ts);
        if role == Some("user") && first.is_none() {
            first = event_text(&row);
        }
    }
    (latest, first)
}

fn event_text(row: &Value) -> Option<String> {
    let content = if !row["content"].is_null() {
        &row["content"]
    } else if !row["message"]["content"].is_null() {
        &row["message"]["content"]
    } else {
        &row["data"]["content"]
    };
    match content {
        Value::String(s) => super::clean(s),
        Value::Array(blocks) => {
            let text = blocks
                .iter()
                .filter_map(|b| {
                    b["text"]
                        .as_str()
                        .or_else(|| (b["kind"] == "text").then(|| b["data"].as_str()).flatten())
                })
                .collect::<Vec<_>>()
                .join(" ");
            super::clean(&text)
        }
        _ => None,
    }
}

fn v2_prompts(value_json: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(value_json) else {
        return Vec::new();
    };
    let mut prompts = Vec::new();
    for entry in parsed["history"].as_array().into_iter().flatten() {
        let text = entry["user"]["content"]["Prompt"]["prompt"]
            .as_str()
            .or_else(|| entry["user"]["content"]["prompt"].as_str())
            .or_else(|| entry["user"]["Prompt"]["prompt"].as_str());
        prompts.extend(text.and_then(super::clean));
    }
    if prompts.is_empty() {
        for msg in parsed["messages"].as_array().into_iter().flatten() {
            if msg["role"] == "user" {
                prompts.extend(event_text(msg));
            }
        }
    }
    prompts
}

pub fn load(session: &Session) -> Details {
    let Some(path) = session.logs.first().map(|l| &l.path) else {
        return Details::default();
    };
    if path.extension().is_some_and(|e| e == "sqlite3") {
        let value = super::database(path).and_then(|db| {
            db.query_row(
                "SELECT value FROM conversations_v2 WHERE conversation_id = ?1",
                [&session.id],
                |row| row.get::<_, String>(0),
            )
            .ok()
        });
        return Details {
            prompts: value.map(|v| v2_prompts(&v)).unwrap_or_default(),
            ..Details::default()
        };
    }
    let mut prompts = Vec::new();
    if let Ok(mut lines) = Lines::open(path) {
        while let Some(line) = lines.next_line() {
            if let Some(row) = super::parse(line)
                && (row["kind"] == "Prompt"
                    || row["role"] == "user"
                    || row["message"]["role"] == "user"
                    || row["data"]["role"] == "user")
            {
                prompts.extend(event_text(&row));
            }
        }
    }
    Details {
        prompts,
        ..Details::default()
    }
}

/// Whether it is a session of Kiro v2: they are all in one file.
pub fn is_in_database(session: &Session) -> bool {
    let log = session.logs.first();
    log.is_some_and(|log| log.path.extension().is_some_and(|e| e == "sqlite3"))
}

pub fn files(data_dir: &Path, session: &Session) -> Result<Vec<PathBuf>, String> {
    let Some(path) = session.logs.first().map(|l| &l.path) else {
        return Ok(Vec::new());
    };
    if is_in_database(session) {
        return Err(
            "Kiro v2 keeps all sessions in one database, so there are no files to delete."
                .to_owned(),
        );
    }
    let db = data_dir.join("data.sqlite3");
    let copy = "SELECT 1 FROM conversations_v2 WHERE conversation_id = ?1";
    let has_copy = |db: Connection| db.query_row(copy, [&session.id], |_| Ok(())).is_ok();
    if db.is_file() && super::database(&db).is_some_and(has_copy) {
        return Err(
            "Kiro has an older copy of this session in its database. It would come back."
                .to_owned(),
        );
    }
    Ok(slice::from_ref(path)
        .iter()
        .flat_map(|p| [p.with_extension("json"), p.with_extension("jsonl")])
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn lists_v2_and_v3_deduplicating_by_newest_and_leaves_no_trace() {
        let dir = TempDir::new("kiro-src");
        let data_dir = dir.0.join("data");
        let sess_dir = dir.0.join("sessions/cli");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&sess_dir).unwrap();
        let db_path = data_dir.join("data.sqlite3");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE conversations_v2 (key TEXT, conversation_id TEXT, value TEXT, updated_at INTEGER);
             INSERT INTO conversations_v2 VALUES
                ('/work/k', 'shared', '{\"history\":[{\"user\":{\"content\":{\"Prompt\":{\"prompt\":\"old v2\"}}}}]}', 1000),
                ('/work/k', 'v2only', '{\"history\":[{\"user\":{\"content\":{\"Prompt\":{\"prompt\":\"v2 chat\"}}}}]}', 2000);",
        )
        .unwrap();
        drop(db);
        fs::write(
            sess_dir.join("transcript.json"),
            r#"{"session_id":"shared","title":"New V3","cwd":"/work/k","updated_at":1790000000}"#,
        )
        .unwrap();
        fs::write(
            sess_dir.join("transcript.jsonl"),
            r#"{"kind":"Prompt","data":{"content":[{"kind":"text","data":"v3 prompt"}],"meta":{"timestamp":1790000010}}}"#,
        )
        .unwrap();

        let before: Vec<_> = super::super::entries(&data_dir).collect();
        let mut sessions: Vec<_> = list(
            &data_dir,
            &sess_dir,
            &mut Known::default(),
            &mut Vec::new(),
            true,
        )
        .into_iter()
        .map(|f| f.session)
        .collect();
        let after: Vec<_> = super::super::entries(&data_dir).collect();
        assert_eq!(after, before);
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].title, "New V3");
        assert_eq!(load(&sessions[0]).prompts, ["v3 prompt"]);
        // Without its files the older copy would be shown again.
        assert!(files(&data_dir, &sessions[0]).is_err());
        assert_eq!(files(&dir.0, &sessions[0]).unwrap().len(), 2);
        assert_eq!(sessions[1].title, "v2 chat");
        assert_eq!(load(&sessions[1]).prompts, ["v2 chat"]);
        assert!(files(&data_dir, &sessions[1]).is_err());
    }

    #[test]
    fn missing_kiro_dirs_are_empty() {
        let dir = TempDir::new("kiro-missing");
        assert!(
            list(
                &dir.0.join("data"),
                &dir.0.join("sessions"),
                &mut Known::default(),
                &mut Vec::new(),
                true
            )
            .is_empty()
        );
    }

    #[test]
    fn a_long_conversation_is_read_whole_and_only_after_a_change() {
        let dir = TempDir::new("kiro-long");
        let file = dir.0.join("data.sqlite3");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE conversations_v2 (key TEXT, conversation_id TEXT, value TEXT, updated_at INTEGER)",
        )
        .unwrap();
        let value = |first: &str| {
            let prompts = [first, &"ї".repeat(400_000), "last"];
            let entry = |prompt| json!({"user": {"content": {"Prompt": {"prompt": prompt}}}});
            json!({"history": prompts.map(entry)}).to_string()
        };
        db.execute(
            "INSERT INTO conversations_v2 VALUES ('/work/k', 'long', ?1, 1000)",
            [value("first")],
        )
        .unwrap();
        let mut known = Vec::new();
        let mut title = || {
            let all = list(&dir.0, &dir.0, &mut Known::default(), &mut known, true);
            let [found] = all.try_into().ok().unwrap();
            let prompts = load(&found.session).prompts;
            assert_eq!(prompts.len(), 3);
            assert_eq!(prompts[2], "last");
            found.session.title
        };
        assert_eq!(title(), "first");
        // With the same time and size it is not read again.
        db.execute("UPDATE conversations_v2 SET value = ?1", [value("other")])
            .unwrap();
        assert_eq!(title(), "first");
        db.execute("UPDATE conversations_v2 SET updated_at = 2000", [])
            .unwrap();
        assert_eq!(title(), "other");
    }
}
