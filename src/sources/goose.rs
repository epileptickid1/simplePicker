//! Goose (`goose`): `<data_dir>/sessions/sessions.db`. JSON columns are parsed in Rust (no JSON1).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::Value;

use super::memory::{Found, titles};
use crate::session::{Agent, Details, Log, Session};

const PLACEHOLDER_NAMES: [&str; 4] = ["CLI Session", "New Chat", "ACP Session", "New session"];

pub fn list(file: &Path, known: &mut Vec<Found>) -> Vec<Found> {
    if !file.exists() {
        known.clear();
        return Vec::new();
    }
    if let Some(found) = super::database(file).and_then(|db| sessions(&db, file, known)) {
        *known = found;
    }
    known.clone()
}

fn epoch(raw: i64) -> SystemTime {
    if raw > 10_000_000_000 {
        UNIX_EPOCH + Duration::from_millis(raw.max(0) as u64)
    } else {
        UNIX_EPOCH + Duration::from_secs(raw.max(0) as u64)
    }
}

fn sessions(db: &Connection, file: &Path, known: &[Found]) -> Option<Vec<Found>> {
    let columns = super::table_columns(db, "sessions")?;
    if !columns.contains("id") || !columns.contains("working_dir") {
        return None;
    }
    let col = |name: &'static str, fallback: &'static str| {
        if columns.contains(name) {
            name
        } else {
            fallback
        }
    };
    let msg_cols = super::table_columns(db, "messages").unwrap_or_default();
    let has_msgs = ["session_id", "role", "content_json", "created_timestamp"]
        .iter()
        .all(|c| msg_cols.contains(*c));
    let query = format!(
        "SELECT CAST(id AS TEXT), CAST(working_dir AS TEXT), {name}, {description}, \
                CAST({session_type} AS TEXT), CAST({parent} AS TEXT), ({archived}) IS NOT NULL, \
                CAST({updated} AS TEXT), CAST({created} AS TEXT) \
         FROM sessions",
        name = col("name", "NULL"),
        description = col("description", "NULL"),
        session_type = col("session_type", "'user'"),
        parent = col("parent_session_id", "NULL"),
        archived = col("archived_at", "NULL"),
        updated = col("updated_at", "NULL"),
        created = col("created_at", "NULL"),
    );
    // Some messages have their time in milliseconds, the others in seconds. Asked for one by one,
    // both are found in the index without looking at all messages.
    let last = "SELECT max(
            ifnull((SELECT max(created_timestamp) FROM messages
                WHERE session_id = ?1 AND created_timestamp <= 10000000000), 0) * 1000,
            ifnull((SELECT max(created_timestamp) FROM messages
                WHERE session_id = ?1 AND created_timestamp > 10000000000), 0))";
    let mut last = has_msgs.then(|| db.prepare(last).ok()).flatten();
    let titles = titles(known);
    let mut stmt = db.prepare(&query).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let Some(id) = row
            .get::<_, Option<String>>(0)
            .ok()
            .flatten()
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let session_type = row
            .get::<_, Option<String>>(4)
            .ok()
            .flatten()
            .unwrap_or_else(|| "user".to_owned());
        let has_parent = row
            .get::<_, Option<String>>(5)
            .ok()
            .flatten()
            .is_some_and(|p| !p.is_empty());
        let archived = row.get::<_, bool>(6).unwrap_or(false);
        if session_type != "user" || has_parent || archived {
            continue;
        }
        let cwd = row
            .get::<_, Option<String>>(1)
            .ok()
            .flatten()
            .unwrap_or_default();
        let name = row.get::<_, Option<String>>(2).ok().flatten();
        let description = row.get::<_, Option<String>>(3).ok().flatten();
        let updated_str = row.get::<_, Option<String>>(7).ok().flatten();
        let created_str = row.get::<_, Option<String>>(8).ok().flatten();
        let last_msg = last.as_mut().and_then(|last| {
            let time = last.query_row([&id], |row| row.get(0)).ok()?;
            (time > 0).then(|| epoch(time))
        });
        let updated = last_msg
            .or_else(|| updated_str.as_deref().and_then(super::parse_iso_time))
            .or_else(|| created_str.as_deref().and_then(super::parse_iso_time))
            .unwrap_or(UNIX_EPOCH);
        let title = name
            .as_deref()
            .filter(|s| !PLACEHOLDER_NAMES.contains(&s.trim()))
            .and_then(super::title)
            .or_else(|| {
                description
                    .as_deref()
                    .filter(|s| !PLACEHOLDER_NAMES.contains(&s.trim()))
                    .and_then(super::title)
            })
            .or_else(|| {
                let title = titles.get(&(id.as_str(), updated));
                title.map(|&title| title.to_owned())
            })
            .or_else(|| {
                let has_meta = msg_cols.contains("metadata_json");
                let prompt = has_msgs.then(|| first_prompt(db, &id, has_meta));
                super::title(&prompt.flatten()?)
            })
            .unwrap_or_else(|| id.clone());
        out.push(Found {
            session: Session {
                agent: Agent::Goose,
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
            stamp: Some((updated, 0)),
        });
    }
    Some(out)
}

fn first_prompt(db: &Connection, id: &str, has_meta: bool) -> Option<String> {
    let meta_col = if has_meta { "metadata_json" } else { "NULL" };
    let sql = format!(
        "SELECT content_json, {meta_col} FROM messages \
         WHERE session_id = ?1 AND role = 'user' \
         ORDER BY CASE WHEN created_timestamp > 10000000000 \
            THEN created_timestamp ELSE created_timestamp * 1000 END, rowid LIMIT 10"
    );
    let mut stmt = db.prepare(&sql).ok()?;
    let mut rows = stmt.query([id]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let content = row.get::<_, String>(0).ok()?;
        let meta = row.get::<_, Option<String>>(1).ok().flatten();
        if let Some(text) = user_text(&content, meta.as_deref()) {
            return Some(text);
        }
    }
    None
}

fn user_text(content_json: &str, metadata_json: Option<&str>) -> Option<String> {
    if let Some(meta) = metadata_json.and_then(|m| serde_json::from_str::<Value>(m).ok())
        && meta["userVisible"] == false
    {
        return None;
    }
    let blocks: Vec<Value> = serde_json::from_str(content_json).ok()?;
    let text = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    super::clean(&text)
}

pub fn load(session: &Session) -> Details {
    let Some(file) = session.logs.first().map(|log| &log.path) else {
        return Details::default();
    };
    let Some(db) = super::database(file) else {
        return Details::default();
    };
    let msg_cols = super::table_columns(&db, "messages").unwrap_or_default();
    if !msg_cols.contains("content_json") || !msg_cols.contains("session_id") {
        return Details::default();
    }
    let meta_col = if msg_cols.contains("metadata_json") {
        "metadata_json"
    } else {
        "NULL"
    };
    let order = if msg_cols.contains("created_timestamp") {
        "CASE WHEN created_timestamp > 10000000000 \
         THEN created_timestamp ELSE created_timestamp * 1000 END, rowid"
    } else {
        "rowid"
    };
    let sql = format!(
        "SELECT content_json, {meta_col} FROM messages \
         WHERE session_id = ?1 AND role = 'user' ORDER BY {order}"
    );
    let mut prompts = Vec::new();
    if let Ok(mut stmt) = db.prepare(&sql)
        && let Ok(mut rows) = stmt.query([&session.id])
    {
        while let Ok(Some(row)) = rows.next() {
            if let Ok(content) = row.get::<_, String>(0) {
                let meta = row.get::<_, Option<String>>(1).ok().flatten();
                prompts.extend(user_text(&content, meta.as_deref()));
            }
        }
    }
    Details {
        prompts,
        ..Details::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn lists_loads_skips_placeholders_and_leaves_no_trace() {
        let dir = TempDir::new("goose-src");
        let file = dir.0.join("sessions.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE sessions (
                id TEXT PRIMARY KEY, name TEXT, description TEXT, session_type TEXT,
                working_dir TEXT, created_at TEXT, updated_at TEXT, archived_at TEXT,
                parent_session_id TEXT
             );
             CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, role TEXT,
                content_json TEXT, created_timestamp INTEGER, metadata_json TEXT
             );
             INSERT INTO sessions VALUES
                ('g1', 'CLI Session', '', 'user', '/work/g', '2026-12-18 08:00:00', '2026-12-18 09:00:00', NULL, NULL),
                ('g2', 'Sub', '', 'sub_agent', '/work/g', '2026-12-18 08:00:00', '2026-12-18 09:00:00', NULL, 'g1'),
                ('g3', 'Arch', '', 'user', '/work/g', '2026-12-18 08:00:00', '2026-12-18 09:00:00', '2026-12-18 10:00:00', NULL);
             INSERT INTO messages (session_id, role, content_json, created_timestamp, metadata_json) VALUES
                ('g1', 'user', '[{\"type\":\"text\",\"text\":\"hidden\"}]', 1797580000, '{\"userVisible\":false}'),
                ('g1', 'user', '[{\"type\":\"text\",\"text\":\"Real Goose Prompt\"}]', 1797580100, '{\"userVisible\":true}'),
                ('g1', 'user', '[{\"type\":\"text\",\"text\":\"Second\"}]', 1797580200500, NULL);",
        )
        .unwrap();
        drop(db);

        let before: Vec<_> = super::super::entries(&dir.0).collect();
        let found = list(&file, &mut Vec::new());
        let after: Vec<_> = super::super::entries(&dir.0).collect();
        assert_eq!(after, before);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session.title, "Real Goose Prompt");
        assert_eq!(found[0].session.updated, epoch(1_797_580_200_500));
        assert_eq!(
            load(&found[0].session).prompts,
            ["Real Goose Prompt", "Second"]
        );

        // The first message is not looked for again until something happens.
        let mut known = found;
        let mut look = |change: &str| {
            let db = Connection::open(&file).unwrap();
            db.execute_batch(change).unwrap();
            drop(db);
            let session = list(&file, &mut known).remove(0).session;
            (session.title, session.updated)
        };
        let change = "UPDATE messages SET content_json = replace(content_json, 'Real', 'New')";
        let last = epoch(1_797_580_200_500);
        assert_eq!(look(change), ("Real Goose Prompt".to_owned(), last));
        // This one has seconds again, after one with milliseconds.
        let answer = "INSERT INTO messages (session_id, role, content_json, created_timestamp)
            VALUES ('g1', 'assistant', '[]', 1797580300)";
        let last = epoch(1_797_580_300);
        assert_eq!(look(answer), ("New Goose Prompt".to_owned(), last));
        let name = "UPDATE sessions SET name = 'Named'";
        assert_eq!(look(name), ("Named".to_owned(), last));
    }

    #[test]
    fn missing_goose_db_is_empty() {
        let dir = TempDir::new("goose-missing");
        assert!(list(&dir.0.join("sessions.db"), &mut Vec::new()).is_empty());
    }
}
