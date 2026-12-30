//! Crush (`crush`, Charm): `<data_dir>/crush.db` indexed by `projects.json`.
//! JSON columns are parsed in Rust (no SQLite JSON1).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::Value;

use super::memory::{Found, titles};
use crate::session::{Agent, Details, Log, Session};

const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;
const PLACEHOLDER_TITLES: [&str; 2] = ["Untitled Session", "New Session"];

pub fn list(index: &Path, known: &mut Vec<Found>) -> Vec<Found> {
    if !index.exists() {
        known.clear();
        return Vec::new();
    }
    let Some(projects) = projects(index) else {
        return known.clone();
    };
    let mut found = Vec::new();
    for (data_dir, project_path) in projects {
        let db_path = data_dir.join("crush.db");
        if !db_path.is_file() {
            continue;
        }
        if let Some(db) = super::database(&db_path)
            && let Some(mut sessions) = sessions(&db, &db_path, &project_path, known)
        {
            found.append(&mut sessions);
        }
    }
    *known = found;
    known.clone()
}

fn projects(index: &Path) -> Option<Vec<(PathBuf, PathBuf)>> {
    if fs::metadata(index).ok()?.len() > MAX_INDEX_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(&fs::read(index).ok()?).ok()?;
    let mut by_dir: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut order = Vec::new();
    for project in value["projects"].as_array()? {
        let Some(path) = project["path"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let path = PathBuf::from(path);
        let data_dir = project["data_dir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|d| path.join(d))
            .unwrap_or_else(|| path.join(".crush"));
        let owns = data_dir.parent() == Some(path.as_path());
        match by_dir.get_mut(&data_dir) {
            Some(existing) => {
                if owns && data_dir.parent() != Some(existing.as_path()) {
                    *existing = path;
                }
            }
            None => {
                order.push(data_dir.clone());
                by_dir.insert(data_dir, path);
            }
        }
    }
    Some(
        order
            .into_iter()
            .map(|dir| {
                let path = by_dir.remove(&dir).expect("indexed project");
                (dir, path)
            })
            .collect(),
    )
}

fn epoch(raw: i64) -> SystemTime {
    if raw > 10_000_000_000 {
        UNIX_EPOCH + Duration::from_millis(raw.max(0) as u64)
    } else {
        UNIX_EPOCH + Duration::from_secs(raw.max(0) as u64)
    }
}

fn sessions(db: &Connection, file: &Path, cwd: &Path, known: &[Found]) -> Option<Vec<Found>> {
    let columns = super::table_columns(db, "sessions")?;
    if !columns.contains("id") {
        return None;
    }
    let col = |name: &'static str| {
        if columns.contains(name) { name } else { "NULL" }
    };
    let msg_cols = super::table_columns(db, "messages").unwrap_or_default();
    let has_msgs = ["session_id", "role", "parts"]
        .iter()
        .all(|c| msg_cols.contains(*c));
    let sql = format!(
        "SELECT CAST(id AS TEXT), {title}, CAST({parent} AS TEXT), {updated}, {created} \
         FROM sessions",
        title = col("title"),
        parent = col("parent_session_id"),
        updated = col("updated_at"),
        created = col("created_at"),
    );
    let titles = titles(known);
    let mut stmt = db.prepare(&sql).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let Some(id) = row
            .get::<_, Option<String>>(0)
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let has_parent = row
            .get::<_, Option<String>>(2)
            .ok()
            .flatten()
            .is_some_and(|p| !p.is_empty());
        if has_parent {
            continue;
        }
        let title = row.get::<_, Option<String>>(1).ok().flatten();
        let updated = row
            .get::<_, Option<i64>>(3)
            .ok()
            .flatten()
            .or_else(|| row.get::<_, Option<i64>>(4).ok().flatten())
            .map(epoch)
            .unwrap_or(UNIX_EPOCH);
        let title = title
            .as_deref()
            .filter(|t| !PLACEHOLDER_TITLES.contains(&t.trim()))
            .and_then(super::title)
            .or_else(|| {
                let title = titles.get(&(id.as_str(), updated));
                title.map(|&title| title.to_owned())
            })
            .or_else(|| {
                has_msgs
                    .then(|| first_prompt(db, &id, &msg_cols))
                    .flatten()
                    .and_then(|p| super::title(&p))
            })
            .unwrap_or_else(|| id.clone());
        out.push(Found {
            session: Session {
                agent: Agent::Crush,
                id,
                title,
                cwd: cwd.to_owned(),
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

fn first_prompt(
    db: &Connection,
    id: &str,
    msg_cols: &std::collections::HashSet<String>,
) -> Option<String> {
    let order = if msg_cols.contains("created_at") {
        "created_at, rowid"
    } else {
        "rowid"
    };
    let sql = format!(
        "SELECT parts FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY {order} LIMIT 10"
    );
    let mut stmt = db.prepare(&sql).ok()?;
    let mut rows = stmt.query([id]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let parts = row.get::<_, String>(0).ok()?;
        if let Some(text) = parts_text(&parts) {
            return Some(text);
        }
    }
    None
}

fn parts_text(parts_json: &str) -> Option<String> {
    let parts: Vec<Value> = serde_json::from_str(parts_json).ok()?;
    let text = parts
        .iter()
        .filter(|p| p["type"] == "text" && p["data"]["hidden"] != true)
        .filter_map(|p| p["data"]["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    super::clean(&text)
}

pub fn load(session: &Session) -> Details {
    let Some(file) = session.logs.first().map(|l| &l.path) else {
        return Details::default();
    };
    let Some(db) = super::database(file) else {
        return Details::default();
    };
    let msg_cols = super::table_columns(&db, "messages").unwrap_or_default();
    if !["session_id", "role", "parts"]
        .iter()
        .all(|c| msg_cols.contains(*c))
    {
        return Details::default();
    }
    let order = if msg_cols.contains("created_at") {
        "created_at, rowid"
    } else {
        "rowid"
    };
    let sql = format!(
        "SELECT parts FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY {order}"
    );
    let mut prompts = Vec::new();
    if let Ok(mut stmt) = db.prepare(&sql)
        && let Ok(mut rows) = stmt.query([&session.id])
    {
        while let Ok(Some(row)) = rows.next() {
            if let Ok(parts) = row.get::<_, String>(0) {
                prompts.extend(parts_text(&parts));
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
    use serde_json::json;

    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn lists_dedups_loads_and_leaves_no_trace() {
        let dir = TempDir::new("crush-src");
        let project = dir.0.join("proj");
        let data_dir = project.join(".crush");
        fs::create_dir_all(&data_dir).unwrap();
        let db_path = data_dir.join("crush.db");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT, updated_at INTEGER, created_at INTEGER);
             CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, parts TEXT, created_at INTEGER);
             INSERT INTO sessions VALUES
                ('c1', NULL, 'Untitled Session', 1797585164, 1797580000),
                ('c2', 'c1', 'Child', 1797585165, 1797580000);
             INSERT INTO messages VALUES
                ('m1', 'c1', 'user', '[{\"type\":\"text\",\"data\":{\"text\":\"hidden\",\"hidden\":true}}]', 1),
                ('m2', 'c1', 'user', '[{\"type\":\"text\",\"data\":{\"text\":\"Crush prompt\"}}]', 2);",
        )
        .unwrap();
        drop(db);
        let index = dir.0.join("projects.json");
        fs::write(
            &index,
            json!({"projects": [
                {"path": project.join("sub"), "data_dir": data_dir},
                {"path": project, "data_dir": data_dir},
            ]})
            .to_string(),
        )
        .unwrap();
        let before: Vec<_> = super::super::entries(&data_dir).collect();
        let found = list(&index, &mut Vec::new());
        let after: Vec<_> = super::super::entries(&data_dir).collect();
        assert_eq!(after, before);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session.title, "Crush prompt");
        assert_eq!(found[0].session.cwd, project);
        assert_eq!(load(&found[0].session).prompts, ["Crush prompt"]);

        // The first message is not looked for again until something happens.
        let mut known = found;
        let mut title = |change: &str| {
            let db = Connection::open(data_dir.join("crush.db")).unwrap();
            db.execute_batch(change).unwrap();
            drop(db);
            list(&index, &mut known)[0].session.title.clone()
        };
        let change = "UPDATE messages SET parts = replace(parts, 'Crush prompt', 'another')";
        assert_eq!(title(change), "Crush prompt");
        assert_eq!(
            title("UPDATE sessions SET updated_at = 1797585170"),
            "another"
        );
    }

    #[test]
    fn missing_index_is_empty() {
        let dir = TempDir::new("crush-missing");
        assert!(list(&dir.0.join("projects.json"), &mut Vec::new()).is_empty());
    }
}
