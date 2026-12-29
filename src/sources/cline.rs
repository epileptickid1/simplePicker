//! Cline CLI (`cline`, 3.x): `<db_dir>/sessions.db` (default `~/.cline/data/db/sessions.db`).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::Connection;
use serde_json::Value;

use super::memory::Found;
use crate::session::{Agent, Details, Log, Session};

const MAX_METADATA_CHARS: i64 = 64 * 1024;

pub fn list(file: &Path, known: &mut Vec<Found>) -> Vec<Found> {
    if !file.exists() {
        known.clear();
        return Vec::new();
    }
    if let Some(found) = super::database(file).and_then(|db| sessions(&db, file)) {
        *known = found;
    }
    known.clone()
}

fn is_cli_source(source: &str) -> bool {
    matches!(source, "cli") || source.starts_with("cline-cli")
}

fn sessions(db: &Connection, file: &Path) -> Option<Vec<Found>> {
    let columns = super::table_columns(db, "sessions")?;
    if !columns.contains("session_id") || !columns.contains("cwd") {
        return None;
    }
    let col = |name: &'static str, fallback: &'static str| {
        if columns.contains(name) {
            name
        } else {
            fallback
        }
    };
    let query = format!(
        "SELECT CAST(session_id AS TEXT), CAST({source} AS TEXT), CAST(cwd AS TEXT), \
                CAST({workspace} AS TEXT), CAST({started} AS TEXT), CAST({updated} AS TEXT), \
                {interactive}, {subagent}, CAST({parent} AS TEXT), {prompt}, \
                CASE WHEN length({metadata}) <= {MAX_METADATA_CHARS} THEN {metadata} END \
         FROM sessions",
        source = col("source", "'cli'"),
        workspace = col("workspace_root", "NULL"),
        started = col("started_at", "NULL"),
        updated = col("updated_at", "NULL"),
        interactive = col("interactive", "1"),
        subagent = col("is_subagent", "0"),
        parent = col("parent_session_id", "NULL"),
        prompt = col("prompt", "NULL"),
        metadata = col("metadata_json", "NULL"),
    );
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
        let source = row
            .get::<_, Option<String>>(1)
            .ok()
            .flatten()
            .unwrap_or_default();
        if !is_cli_source(&source) {
            continue;
        }
        let interactive = row.get::<_, Option<i64>>(6).ok().flatten().unwrap_or(1) != 0;
        let is_subagent = row.get::<_, Option<i64>>(7).ok().flatten().unwrap_or(0) != 0;
        let has_parent = row
            .get::<_, Option<String>>(8)
            .ok()
            .flatten()
            .is_some_and(|p| !p.is_empty());
        if !interactive || is_subagent || has_parent {
            continue;
        }
        let metadata: Option<Value> = row
            .get::<_, Option<String>>(10)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok());
        if metadata
            .as_ref()
            .and_then(|m| m.get("importedFrom"))
            .is_some_and(Value::is_object)
        {
            continue;
        }
        let cwd = row
            .get::<_, Option<String>>(2)
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
            .or_else(|| row.get::<_, Option<String>>(3).ok().flatten())
            .unwrap_or_default();
        let started = row.get::<_, Option<String>>(4).ok().flatten();
        let updated = row.get::<_, Option<String>>(5).ok().flatten();
        let updated = updated
            .as_deref()
            .and_then(super::parse_iso_time)
            .or_else(|| started.as_deref().and_then(super::parse_iso_time))
            .unwrap_or(UNIX_EPOCH);
        let prompt = row.get::<_, Option<String>>(9).ok().flatten();
        let title = metadata
            .as_ref()
            .and_then(|m| m["title"].as_str())
            .and_then(super::title)
            .or_else(|| prompt.as_deref().and_then(super::title))
            .unwrap_or_else(|| id.clone());
        let branch = metadata
            .as_ref()
            .and_then(|m| m["git"]["branch"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let size = prompt.as_ref().map_or(0, |p| p.len() as u64);
        out.push(Found {
            session: Session {
                agent: Agent::Cline,
                id,
                title,
                cwd: PathBuf::from(cwd),
                branch,
                updated,
                logs: vec![Log {
                    path: file.to_owned(),
                    until: None,
                }],
            },
            stamp: Some((updated, size)),
        });
    }
    Some(out)
}

pub fn load(session: &Session) -> Details {
    let Some(file) = session.logs.first().map(|log| &log.path) else {
        return Details::default();
    };
    let Some(db) = super::database(file) else {
        return Details::default();
    };
    let columns = super::table_columns(&db, "sessions").unwrap_or_default();
    if !columns.contains("prompt") {
        return Details::default();
    }
    let prompt: Option<String> = db
        .query_row(
            "SELECT prompt FROM sessions WHERE session_id = ?1",
            [&session.id],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    Details {
        prompts: prompt
            .as_deref()
            .and_then(super::clean)
            .into_iter()
            .collect(),
        ..Details::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn lists_cli_sessions_filters_others_and_leaves_no_trace() {
        let dir = TempDir::new("cline-src");
        let file = dir.0.join("sessions.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE sessions (
                session_id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at TEXT NOT NULL,
                updated_at TEXT NOT NULL, interactive INTEGER NOT NULL, cwd TEXT NOT NULL,
                workspace_root TEXT, parent_session_id TEXT, is_subagent INTEGER DEFAULT 0,
                prompt TEXT, metadata_json TEXT
             );
             INSERT INTO sessions VALUES
                ('s1', 'cli', '2026-12-18T09:00:00Z', '2026-12-18T09:12:44Z', 1, '/work/c', '/work', NULL, 0, 'fix bug', '{\"title\":\"Cline Fix\",\"git\":{\"branch\":\"main\"}}'),
                ('s2', 'cline-cli-zen', '2026-12-18T09:00:00Z', '2026-12-18T09:01:00Z', 1, '/work/c', '/work', NULL, 0, 'zen prompt', NULL),
                ('s3', 'vscode', '2026-12-18T09:00:00Z', '2026-12-18T09:01:00Z', 1, '/work/c', '/work', NULL, 0, 'ide', NULL),
                ('s4', 'cli', '2026-12-18T09:00:00Z', '2026-12-18T09:01:00Z', 1, '/work/c', '/work', 's1', 1, 'sub', NULL),
                ('s5', 'cli', '2026-12-18T09:00:00Z', '2026-12-18T09:01:00Z', 1, '/work/c', '/work', NULL, 0, 'imp', '{\"importedFrom\":{\"tool\":\"claude\"}}'),
                ('s6', 'cli', '2026-12-18T09:00:00Z', '2026-12-18T09:01:00Z', 0, '/work/c', '/work', NULL, 0, 'headless', NULL);",
        )
        .unwrap();
        drop(db);

        let before: Vec<_> = super::super::entries(&dir.0).collect();
        let mut found = list(&file, &mut Vec::new());
        let after: Vec<_> = super::super::entries(&dir.0).collect();
        assert_eq!(after, before);
        found.sort_by(|a, b| a.session.id.cmp(&b.session.id));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].session.title, "Cline Fix");
        assert_eq!(found[0].session.branch.as_deref(), Some("main"));
        assert_eq!(load(&found[0].session).prompts, ["fix bug"]);
        assert_eq!(found[1].session.id, "s2");
    }

    #[test]
    fn missing_or_unknown_db_returns_empty() {
        let dir = TempDir::new("cline-missing");
        let file = dir.0.join("sessions.db");
        assert!(list(&file, &mut Vec::new()).is_empty());
        Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE other (id TEXT);")
            .unwrap();
        assert!(list(&file, &mut Vec::new()).is_empty());
    }
}
