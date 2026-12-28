//! agy: `brain/<id>/.system_generated/logs/transcript_full.jsonl`,
//! titles and folders are in `cache/conversation_metadata.json`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::LazyLock;

use rusqlite::{Connection, Result};
use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let cache = root.join("cache").join("conversation_metadata.json");
    let metadata = LazyLock::new(|| -> Value {
        let json = fs::read(&cache).ok();
        json.and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    });
    let log = |dir: PathBuf| {
        let id = super::file_name(&dir).to_owned();
        let logs = dir.join(".system_generated").join("logs");
        super::is_uuid(&id).then(|| (id, logs.join("transcript_full.jsonl")))
    };
    let logs: Vec<_> = super::entries(&root.join("brain"))
        .filter_map(log)
        .collect();
    let common = [cache.clone(), history(root)];
    let read = |(id, path): &(String, PathBuf)| {
        let about = &metadata["conversations"][id.as_str()];
        session(root, id, path, about)
    };
    known.sessions(&logs, |(_, path)| slice::from_ref(path), &common, all, read)
}

fn session(root: &Path, id: &str, path: &Path, about: &Value) -> Option<Session> {
    let summary = &about["summary"];
    if about["is_internal"] == true || summary["Archived"] == true {
        return None;
    }
    // Subagents and empty conversations have no messages from you.
    let first_prompt = first_prompt(path)?;
    let title = ["Title", "Preview"]
        .iter()
        .find_map(|key| super::title(summary[key].as_str()?))
        .or_else(|| super::title(&first_prompt))?;
    let cwd = summary["WorkspaceURIs"][0]
        .as_str()
        .and_then(folder)
        .or_else(|| folder_from_history(root, id));
    Some(Session {
        agent: Agent::Agy,
        id: id.to_owned(),
        title,
        cwd: cwd.unwrap_or_default(),
        branch: None,
        updated: super::modified(path),
        logs: vec![Log {
            path: path.to_owned(),
            until: None,
        }],
    })
}

fn first_prompt(path: &Path) -> Option<String> {
    let mut lines = Lines::open(path).ok()?;
    (0..HEAD_LINES).find_map(|_| prompt(lines.next_line()?))
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    for log in &session.logs {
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

/// Everything that agy keeps about a conversation in files of its own.
pub fn files(root: &Path, id: &str) -> Vec<PathBuf> {
    let conversations = root.join("conversations");
    let mut files = ["db", "db-wal", "db-shm"]
        .map(|kind| conversations.join(format!("{id}.{kind}")))
        .to_vec();
    files.extend([
        root.join("brain").join(id),
        root.join("annotations").join(format!("{id}.pbtxt")),
        root.join("presence").join(format!("{id}.lock")),
    ]);
    files
}

/// Your message from a log line, if it is one.
fn prompt(line: &[u8]) -> Option<String> {
    if !super::contains(line, r#""USER_INPUT""#) {
        return None;
    }
    let row = super::parse(line)?;
    if row["type"] != "USER_INPUT" {
        return None;
    }
    let content = row["content"].as_str()?;
    super::clean(super::between(content, "<USER_REQUEST>", "</USER_REQUEST>").unwrap_or(content))
}

fn history(root: &Path) -> PathBuf {
    root.join("history.jsonl")
}

/// The cache may not know a new conversation yet, but the input history does.
fn folder_from_history(root: &Path, id: &str) -> Option<PathBuf> {
    let mut lines = Lines::open(&history(root)).ok()?;
    while let Some(line) = lines.next_line() {
        if super::contains(line, id)
            && let Some(row) = super::parse(line)
            && row["conversationId"] == id
            && let Some(folder) = row["workspace"].as_str()
        {
            return Some(PathBuf::from(folder));
        }
    }
    None
}

/// `file:///C:/dev/my%20game` → `C:\dev\my game`.
fn folder(uri: &str) -> Option<PathBuf> {
    let path = decode(uri.strip_prefix("file://")?)?;
    if !cfg!(windows) {
        return Some(PathBuf::from(path));
    }
    let path = path.replace('/', "\\");
    // A network folder has the server name right after `file://`.
    Some(match path.strip_prefix('\\') {
        Some(local) => PathBuf::from(local),
        None => PathBuf::from(format!(r"\\{path}")),
    })
}

/// Undoes percent-encoding.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((plain, tail)) = rest.split_once('%') {
        bytes.extend_from_slice(plain.as_bytes());
        bytes.push(u8::from_str_radix(tail.get(..2)?, 16).ok()?);
        rest = &tail[2..];
    }
    bytes.extend_from_slice(rest.as_bytes());
    String::from_utf8(bytes).ok()
}

/// What a conversation is doing. After a crash it stays as it was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State {
    pub is_working: bool,
    /// It or its subagent waits for your answer or permission.
    pub needs_you: bool,
}

/// The states of all conversations.
pub fn states(root: &Path) -> Option<HashMap<String, State>> {
    let db = super::database(&root.join("conversation_summaries.db"))?;
    read_states(&db).ok()
}

fn read_states(db: &Connection) -> Result<HashMap<String, State>> {
    // This is how agy itself chooses what to show as active.
    let mut rows = db.prepare(
        "SELECT conversation_id, parent_conversation_id, has_waiting_steps != 0,
            killed = 0 AND (not_fully_idle != 0 OR status IN ('CASCADE_RUN_STATUS_RUNNING',
                'CASCADE_RUN_STATUS_BUSY', 'CASCADE_RUN_STATUS_CANCELING'))
        FROM conversation_summaries",
    )?;
    let mut states = HashMap::new();
    let mut parents = HashMap::new();
    let mut rows = rows.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let state = State {
            needs_you: row.get(2)?,
            is_working: row.get(3)?,
        };
        states.insert(id.clone(), state);
        parents.insert(id, row.get::<_, String>(1)?);
    }
    let asking = states.iter().filter(|(_, state)| state.needs_you);
    let asking: Vec<_> = asking.map(|(id, _)| id.clone()).collect();
    for mut id in &asking {
        // A conversation is not idle while its subagents are busy. If it is, the question is old.
        while let Some(parent) = parents.get(id)
            && let Some(state) = states.get_mut(parent)
            && state.is_working
            && !state.needs_you
        {
            state.needs_you = true;
            id = parent;
        }
    }
    Ok(states)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::fixture;

    fn sessions() -> Vec<Session> {
        let mut sessions = super::super::list_once(list, &fixture(".gemini/antigravity-cli"));
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }

    /// What a link to this folder means on this system.
    fn local(folder: &str) -> String {
        match cfg!(windows) {
            true => folder.to_owned(),
            false => format!("/{}", folder.replace('\\', "/")),
        }
    }

    #[test]
    fn lists_only_conversations() {
        // Hidden: a subagent and a conversation without messages.
        let sessions = sessions();
        let shown: Vec<_> = sessions
            .iter()
            .map(|s| (s.title.as_str(), s.cwd.to_str().unwrap()))
            .collect();
        assert_eq!(
            shown,
            [
                ("TUI layout: две панели", &*local(r"C:\dev\simplePicker")),
                (
                    "лабораторна: комп’ютерні мережі",
                    &local(r"C:\dev\my labs\мережі")
                ),
                ("new conversation, not in the cache yet", r"C:\dev\fresh"),
            ]
        );
    }

    #[test]
    fn loads_only_your_requests() {
        assert_eq!(
            load(&sessions()[0]).prompts,
            ["сделай две панели", "превью справа,\nсписок слева"]
        );
    }

    #[test]
    fn reads_the_states() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../../tests/fixtures/agy.sql"))
            .unwrap();
        let states = read_states(&db).unwrap();
        for (id, is_working, needs_you) in [
            ("idle", false, false),
            ("works", true, false),
            ("stops", true, false),
            ("killed", false, false),
            ("asks", true, true),
            ("has a subagent", true, true),
            ("is over", false, false),
            ("loop 2", true, true),
        ] {
            let state = State {
                is_working,
                needs_you,
            };
            assert_eq!(states[id], state, "{id}");
        }
        // An older version has no such column.
        db.execute_batch("ALTER TABLE conversation_summaries DROP COLUMN has_waiting_steps")
            .unwrap();
        assert!(read_states(&db).is_err());
        assert_eq!(super::states(&fixture(".gemini/antigravity-cli")), None);
    }

    #[test]
    fn reads_folder_links() {
        let folder = |uri| folder(uri).map(|p| p.to_str().unwrap().to_owned());
        assert_eq!(
            folder("file:///C:/dev/my%20game").as_deref(),
            Some(&*local(r"C:\dev\my game"))
        );
        let (link, expected) = match cfg!(windows) {
            true => ("file://server/share/x", r"\\server\share\x"),
            false => ("file:///home/me/my%20game", "/home/me/my game"),
        };
        assert_eq!(folder(link).as_deref(), Some(expected));
        for bad in ["C:/dev", "file:///C:/50%", "file:///%zz", "file:///%FF"] {
            assert_eq!(folder(bad), None, "{bad}");
        }
    }
}
