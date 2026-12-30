//! Cursor CLI (`cursor-agent`):
//! - Current (Composer 2+): `projects/<slug>/agent-transcripts/<id>/<id>.jsonl` with
//!   `chats/<workspace>/<id>/store.db` (`meta` row `key = '0'` holds hex-encoded JSON).
//! - Legacy: `projects/<slug>/agent-transcripts/<id>.txt`.

use std::collections::HashMap;
use std::iter;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

const MAX_META_BYTES: i64 = 128 * 1024;

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let projects_dir = root.join("projects");
    if !projects_dir.is_dir() {
        return known.sessions(&[] as &[Vec<PathBuf>], |files| files, &[], all, |_| None);
    }
    let stores = stores(&root.join("chats"));
    // The database can appear after the log, and the title is only in it.
    let files_of = |log: PathBuf, id: &str| -> Vec<_> {
        let store = stores.get(id).into_iter();
        let store = store.flat_map(|dir| [dir.join("store.db"), dir.join("store.db-wal")]);
        iter::once(log).chain(store).collect()
    };
    let mut entries = Vec::new();
    for project in super::entries(&projects_dir) {
        let slug = super::file_name(&project).to_owned();
        if slug.starts_with("var-folders") {
            continue;
        }
        let transcripts = project.join("agent-transcripts");
        if !transcripts.is_dir() {
            continue;
        }
        for item in super::entries(&transcripts) {
            if item.is_file() && item.extension().is_some_and(|e| e == "txt") {
                let id = item
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_owned();
                if is_id(&id) {
                    entries.push((files_of(item, &id), slug.clone(), id, false));
                }
            } else if item.is_dir() {
                let id = super::file_name(&item);
                let jsonl = item.join(format!("{id}.jsonl"));
                if is_id(id) && jsonl.is_file() {
                    entries.push((files_of(jsonl, id), slug.clone(), id.to_owned(), true));
                }
            }
        }
    }
    let mut decoded: HashMap<String, Option<PathBuf>> = HashMap::new();
    for (_, slug, _, _) in &entries {
        decoded
            .entry(slug.clone())
            .or_insert_with(|| decode_dash_path(slug));
    }
    let read = |(files, slug, id, is_jsonl): &(Vec<PathBuf>, String, String, bool)| {
        let cwd = decoded.get(slug).and_then(Option::as_ref)?.clone();
        let path = &files[0];
        let store_db = files.get(1).filter(|store| store.is_file());
        if *is_jsonl && store_db.is_none() {
            return None;
        }
        let meta = store_db.and_then(|db| read_store_meta(db));
        let title = meta
            .as_deref()
            .and_then(super::title)
            .or_else(|| {
                is_jsonl
                    .then(|| first_prompt(path))
                    .flatten()
                    .and_then(|p| super::title(&p))
            })
            .or_else(|| (!is_jsonl).then(|| id.clone()))?;
        Some(Session {
            agent: Agent::Cursor,
            id: id.clone(),
            title,
            cwd,
            branch: None,
            updated: super::modified(path),
            logs: vec![Log {
                path: path.clone(),
                until: None,
            }],
        })
    };
    known.sessions(&entries, |(files, ..)| files, &[], all, read)
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    for log in &session.logs {
        if log.path.extension().is_some_and(|e| e == "txt") {
            continue;
        }
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            prompts.extend(prompt(line));
        }
    }
    Details {
        prompts,
        ..Details::default()
    }
}

pub fn files(root: &Path, session: &Session) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for log in &session.logs {
        if log.path.extension().is_some_and(|e| e == "jsonl")
            && let Some(dir) = log.path.parent()
        {
            files.push(dir.to_owned());
        } else {
            files.push(log.path.clone());
        }
    }
    for ws in super::entries(&root.join("chats")) {
        let dir = ws.join(&session.id);
        if dir.is_dir() {
            files.push(dir);
        }
    }
    files
}

fn is_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The folders with the databases of the sessions by their IDs.
fn stores(chats_dir: &Path) -> HashMap<String, PathBuf> {
    let workspaces = super::entries(chats_dir);
    let sessions = workspaces.flat_map(|workspace| super::entries(&workspace));
    sessions
        .map(|dir| (super::file_name(&dir).to_owned(), dir))
        .collect()
}

fn read_store_meta(store_path: &Path) -> Option<String> {
    let db = super::database(store_path)?;
    let hex: String = db
        .query_row(
            "SELECT value FROM meta WHERE key = '0' AND length(CAST(value AS BLOB)) <= ?1",
            [MAX_META_BYTES],
            |row| row.get(0),
        )
        .ok()?;
    let bytes = hex_decode(&hex)?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    parsed["name"].as_str().map(str::to_owned)
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.is_ascii() {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

fn first_prompt(path: &Path) -> Option<String> {
    let mut lines = Lines::open(path).ok()?;
    (0..HEAD_LINES).find_map(|_| prompt(lines.next_line()?))
}

fn prompt(line: &[u8]) -> Option<String> {
    if !super::contains(line, r#""user""#) {
        return None;
    }
    let row = super::parse(line)?;
    if row["role"] != "user" {
        return None;
    }
    let parts = row["message"]["content"].as_array()?;
    for part in parts {
        if part["type"] != "text" {
            continue;
        }
        let Some(text) = part["text"].as_str() else {
            continue;
        };
        if text.trim_start().starts_with("<user_info>") {
            continue;
        }
        let body = match text.find("<user_query>") {
            Some(start) => {
                let after = start + "<user_query>".len();
                match text[after..].find("</user_query>") {
                    Some(rel) => &text[after..after + rel],
                    None => text,
                }
            }
            None => text,
        };
        if let Some(cleaned) = super::clean(body) {
            return Some(cleaned);
        }
    }
    None
}

fn decode_dash_path(encoded: &str) -> Option<PathBuf> {
    if encoded.is_empty()
        || encoded.len() > 4096
        || encoded.starts_with('-')
        || encoded.contains(['/', '\\', ':'])
        || encoded.chars().any(char::is_control)
    {
        return None;
    }
    let parts: Vec<&str> = encoded.split('-').collect();
    if parts.len() > 128 || parts.iter().any(|p| matches!(*p, "." | "..")) {
        return None;
    }
    let (root, idx) = if parts[0].len() == 1 && parts[0].as_bytes()[0].is_ascii_alphabetic() {
        if !cfg!(windows) || parts.get(1).is_some_and(|p| p.is_empty()) {
            return None;
        }
        (
            PathBuf::from(format!("{}:\\", parts[0].to_ascii_uppercase())),
            1,
        )
    } else if !cfg!(windows) {
        (PathBuf::from("/"), 0)
    } else {
        return None;
    };
    solve(&parts, idx, &root, &mut 512)
}

fn solve(parts: &[&str], idx: usize, current: &Path, budget: &mut usize) -> Option<PathBuf> {
    if idx >= parts.len() {
        return current.is_dir().then(|| current.to_path_buf());
    }
    for end in (idx + 1..=parts.len()).rev() {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let segment = parts[idx..end].join("-");
        let candidate = current.join(segment);
        if end == parts.len() {
            if candidate.is_dir() {
                return Some(candidate);
            }
        } else if candidate.is_dir()
            && let Some(found) = solve(parts, end, &candidate, budget)
        {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;

    use super::*;
    use crate::sources::memory::Memory;
    use crate::sources::{TempDir, list_once, roots};

    #[cfg(unix)]
    #[test]
    fn lists_loads_and_filters_cursor_sessions() {
        let dir = TempDir::new("cursor-src");
        let root = dir.0.join(".cursor");
        let project = dir.0.join("my-proj");
        fs::create_dir_all(&project).unwrap();
        let slug = project
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .trim_start_matches('/')
            .replace('/', "-");
        let transcripts = root.join("projects").join(&slug).join("agent-transcripts");
        let live_id = "c0a0de00-0000-4000-8000-000000000001";
        let orphan_id = "c0a0de00-0000-4000-8000-000000000002";
        let legacy_id = "legacy_cursor_1";

        let live_dir = transcripts.join(live_id);
        fs::create_dir_all(&live_dir).unwrap();
        fs::write(
            live_dir.join(format!("{live_id}.jsonl")),
            concat!(
                r#"{"role":"user","message":{"content":[{"type":"text","text":"<user_info>env</user_info>"},{"type":"text","text":"</user_query><user_query>fix index</user_query>"}]}}"#,
                "\n",
                r#"{"role":"user","message":{"content":[{"type":"text","text":"add test"}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        let orphan_dir = transcripts.join(orphan_id);
        fs::create_dir_all(&orphan_dir).unwrap();
        fs::write(orphan_dir.join(format!("{orphan_id}.jsonl")), "{}\n").unwrap();
        fs::write(transcripts.join(format!("{legacy_id}.txt")), "old").unwrap();

        let store_dir = root.join("chats/ws").join(live_id);
        fs::create_dir_all(&store_dir).unwrap();
        let db = Connection::open(store_dir.join("store.db")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        let hex: String = br#"{"name":"Cursor Title","createdAt":1790000000000}"#
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        db.execute("INSERT INTO meta VALUES ('0', ?1)", [hex])
            .unwrap();
        drop(db);

        let before = {
            let mut e: Vec<_> = super::super::entries(&store_dir).collect();
            e.sort();
            e
        };
        let mut sessions = list_once(list, &root);
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        let after = {
            let mut e: Vec<_> = super::super::entries(&store_dir).collect();
            e.sort();
            e
        };
        assert_eq!(after, before, "store.db read left -wal/-shm");
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, live_id);
        assert_eq!(sessions[0].title, "Cursor Title");
        assert_eq!(load(&sessions[0]).prompts, ["fix index", "add test"]);
        assert_eq!(files(&root, &sessions[0]).len(), 2);
        assert_eq!(sessions[1].id, legacy_id);
    }

    #[test]
    fn sees_a_database_that_comes_after_the_log() {
        let dir = TempDir::new("cursor-later");
        let project = dir.0.join("proj");
        fs::create_dir_all(&project).unwrap();
        let slug = project.to_str().unwrap().trim_start_matches('/');
        let slug = slug.replace(':', "").replace(['\\', '/'], "-");
        let roots = roots(&dir.0);
        let log = roots.cursor.join("projects").join(slug);
        let log = log.join("agent-transcripts/chat1");
        fs::create_dir_all(&log).unwrap();
        let prompt =
            r#"{"role":"user","message":{"content":[{"type":"text","text":"chat hello"}]}}"#;
        fs::write(log.join("chat1.jsonl"), prompt).unwrap();
        let mut memory = Memory::default();
        let mut titles = || -> Vec<_> {
            let found = memory.list(&roots, true).into_iter();
            found.map(|found| found.session.title).collect()
        };
        assert!(titles().is_empty());

        let store = roots.cursor.join("chats/ws/chat1");
        fs::create_dir_all(&store).unwrap();
        assert!(titles().is_empty());
        let change = |sql: &str| {
            let db = Connection::open(store.join("store.db")).unwrap();
            db.execute_batch(sql).unwrap();
        };
        change("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)");
        assert_eq!(titles(), ["chat hello"]);
        // The time of a file is not exact, but the size changes too.
        let name = |name: &str| {
            let filler = "x".repeat(9000);
            let sql = "INSERT OR REPLACE INTO meta VALUES";
            change(&format!(
                r#"{sql} ('0', hex('{{"name":"{name}"}}')), ('{name}', '{filler}')"#
            ));
        };
        for title in ["first", "second"] {
            name(title);
            assert_eq!(titles(), [title]);
        }
    }

    #[test]
    fn missing_cursor_dir_is_empty() {
        let dir = TempDir::new("cursor-missing");
        assert!(list_once(list, &dir.0.join(".cursor")).is_empty());
        assert_eq!(decode_dash_path("../bad"), None);
        assert_eq!(hex_decode("zz"), None);
    }
}
