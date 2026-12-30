//! Hermes (`hermes`): `~/.hermes/state.db` (cwd-independent).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

use super::memory::{Found, titles};
use crate::session::{Agent, Details, Log, Session};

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

fn is_cli_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() >= 16
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'_'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'_'
}

fn epoch_secs(secs: f64) -> SystemTime {
    let ms = (secs.max(0.0) * 1000.0) as u64;
    UNIX_EPOCH + Duration::from_millis(ms)
}

fn strip_user_query(raw: &str) -> Option<String> {
    let stripped = raw
        .replace("<user_query>", " ")
        .replace("</user_query>", " ");
    super::clean(&stripped)
}

fn sessions(db: &Connection, file: &Path, known: &[Found]) -> Option<Vec<Found>> {
    let cols = super::table_columns(db, "sessions")?;
    if !cols.contains("id") {
        return None;
    }
    let has_msgs = super::table_columns(db, "messages")
        .is_some_and(|c| c.contains("session_id") && c.contains("content"));
    let col = |name: &'static str, fallback: &'static str| {
        if cols.contains(name) { name } else { fallback }
    };
    let last_expr = if has_msgs {
        "(SELECT MAX(timestamp) FROM messages WHERE session_id = sessions.id)"
    } else {
        "NULL"
    };
    let parent_filter = if cols.contains("parent_session_id") {
        "WHERE parent_session_id IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, {title}, {source}, {started}, {last_expr} FROM sessions {parent_filter}",
        title = col("title", "NULL"),
        source = col("source", "'cli'"),
        started = col("started_at", "0.0"),
    );
    let titles = titles(known);
    let mut stmt = db.prepare(&sql).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let id: String = row.get(0).ok()?;
        if id.is_empty() {
            continue;
        }
        let title = row.get::<_, Option<String>>(1).ok().flatten();
        let source = row
            .get::<_, Option<String>>(2)
            .ok()
            .flatten()
            .unwrap_or_else(|| "cli".to_owned());
        let started = row.get::<_, f64>(3).unwrap_or(0.0);
        let last = row.get::<_, Option<f64>>(4).ok().flatten();
        let updated = epoch_secs(last.unwrap_or(started));
        let first_prompt = || {
            if !has_msgs || !is_cli_id(&id) {
                return None;
            }
            db.query_row(
                "SELECT substr(content, 1, 4096) FROM messages \
                 WHERE session_id = ?1 AND role = 'user' AND content IS NOT NULL \
                 ORDER BY timestamp ASC LIMIT 1",
                [&id],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|s| strip_user_query(&s))
        };
        let title = title
            .as_deref()
            .and_then(super::title)
            .or_else(|| {
                let title = titles.get(&(id.as_str(), updated));
                title.map(|&title| title.to_owned())
            })
            .or_else(|| super::title(&first_prompt()?))
            .unwrap_or_else(|| format!("{source} session"));
        out.push(Found {
            session: Session {
                agent: Agent::Hermes,
                id,
                title,
                cwd: PathBuf::new(),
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

pub fn load(session: &Session) -> Details {
    if !is_cli_id(&session.id) {
        return Details::default();
    }
    let Some(file) = session.logs.first().map(|l| &l.path) else {
        return Details::default();
    };
    let Some(db) = super::database(file) else {
        return Details::default();
    };
    let mut prompts = Vec::new();
    if let Ok(mut stmt) = db.prepare(
        "SELECT substr(content, 1, 4096) FROM messages \
         WHERE session_id = ?1 AND role = 'user' AND content IS NOT NULL \
         ORDER BY timestamp ASC",
    ) && let Ok(mut rows) = stmt.query([&session.id])
    {
        while let Ok(Some(row)) = rows.next() {
            if let Ok(raw) = row.get::<_, String>(0) {
                prompts.extend(strip_user_query(&raw));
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
    fn lists_hermes_sessions_loads_cli_prompts_and_leaves_no_trace() {
        let dir = TempDir::new("hermes-src");
        let file = dir.0.join("state.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE sessions (
                id TEXT PRIMARY KEY, title TEXT, source TEXT, started_at REAL, parent_session_id TEXT
             );
             CREATE TABLE messages (session_id TEXT, role TEXT, content TEXT, timestamp REAL);
             INSERT INTO sessions VALUES
                ('20261218_090000_abcdef', NULL, 'cli', 100.0, NULL),
                ('child-1', 'Child', 'cli', 110.0, '20261218_090000_abcdef'),
                ('api-1234', NULL, 'api', 90.0, NULL);
             INSERT INTO messages VALUES
                ('20261218_090000_abcdef', 'user', '<user_query>hello hermes</user_query>', 200.5),
                ('api-1234', 'user', 'webhook payload', 210.0);",
        )
        .unwrap();
        drop(db);
        let before: Vec<_> = super::super::entries(&dir.0).collect();
        let mut found = list(&file, &mut Vec::new());
        let after: Vec<_> = super::super::entries(&dir.0).collect();
        assert_eq!(after, before);
        found.sort_by(|a, b| a.session.id.cmp(&b.session.id));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].session.title, "hello hermes");
        assert!(found[0].session.cwd.as_os_str().is_empty());
        assert_eq!(found[0].session.updated, epoch_secs(200.5));
        assert_eq!(load(&found[0].session).prompts, ["hello hermes"]);
        assert_eq!(found[1].session.title, "api session");
        assert!(load(&found[1].session).prompts.is_empty());

        // The first message is not looked for again until something happens.
        let mut known = found;
        let mut title = |change: &str| {
            let db = Connection::open(&file).unwrap();
            db.execute_batch(change).unwrap();
            drop(db);
            let found = list(&file, &mut known);
            let mut found = found.into_iter().map(|found| found.session);
            found.find(|session| is_cli_id(&session.id)).unwrap().title
        };
        let change = "UPDATE messages SET content = 'another' WHERE role = 'user'";
        assert_eq!(title(change), "hello hermes");
        let answer = "INSERT INTO messages VALUES
            ('20261218_090000_abcdef', 'assistant', 'hello', 201.0)";
        assert_eq!(title(answer), "another");
    }

    #[test]
    fn missing_hermes_db_is_empty() {
        let dir = TempDir::new("hermes-missing");
        assert!(list(&dir.0.join("state.db"), &mut Vec::new()).is_empty());
    }
}
