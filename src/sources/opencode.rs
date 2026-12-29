//! OpenCode: all sessions are in one database, `opencode.db`. A session has messages and a message
//! has parts, both are described in JSON.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Result};
use serde_json::Value;

use super::memory::Found;
use crate::session::{Agent, Details, Log, Session};

/// The title of a session until the model has made one, with a date after it.
const NO_TITLE: &str = "New session - ";

/// All sessions, `known` are those from the last time. They stay if the database cannot be read
/// at this moment.
pub fn list(file: &Path, known: &mut Vec<Found>) -> Vec<Found> {
    list_for(file, known, Agent::OpenCode)
}

pub fn list_for(file: &Path, known: &mut Vec<Found>, agent: Agent) -> Vec<Found> {
    if file.as_os_str().is_empty() || !file.exists() {
        known.clear();
        return Vec::new();
    }
    if let Some(found) = super::database(file).and_then(|db| sessions(&db, file, agent).ok()) {
        *known = found;
    }
    known.clone()
}

fn sessions(db: &Connection, file: &Path, agent: Agent) -> Result<Vec<Found>> {
    let columns = super::table_columns(db, "session").unwrap_or_default();
    let has_meta = agent == Agent::Kilo && columns.contains("metadata");
    let has_perm = columns.contains("permission");
    let has_arch = columns.contains("time_archived");
    let updated_col = if columns.contains("time_updated") {
        "time_updated"
    } else {
        "time_created"
    };
    let perm_col = if has_perm { "permission" } else { "NULL" };
    let meta_col = if has_meta { "metadata" } else { "NULL" };
    let arch_filter = if has_arch {
        " AND time_archived IS NULL"
    } else {
        ""
    };
    let parent_filter = if columns.contains("parent_id") {
        "parent_id IS NULL"
    } else {
        "1"
    };
    let sql = format!(
        "SELECT id, title, directory, {updated_col}, {perm_col},
            (SELECT max(time_created) FROM message WHERE session_id = session.id), {meta_col}
        FROM session WHERE {parent_filter}{arch_filter}"
    );
    let mut sessions = db.prepare(&sql)?;
    let sessions = sessions.query_map([], |row| {
        let (id, title): (String, String) = (row.get(0)?, row.get(1)?);
        let folder: String = row.get(2)?;
        let updated = time(row.get(3)?);
        let rules: Option<String> = row.get(4)?;
        let last_message: Option<i64> = row.get(5)?;
        let meta: Option<String> = row.get(6)?;
        let is_migrated = meta
            .as_deref()
            .and_then(|m| super::parse(m.as_bytes()))
            .is_some_and(|m| m["migrate"].is_object());
        let Some(last_message) =
            last_message.filter(|_| !is_migrated && !is_headless(rules.as_deref()))
        else {
            return Ok(None);
        };
        let session = Session {
            agent,
            title: super::title(&title).unwrap_or_else(|| id.clone()),
            id,
            // The folder is written with slashes, the components are joined as Windows does it.
            cwd: Path::new(&folder).components().collect(),
            branch: None,
            updated,
            logs: vec![Log {
                path: file.to_owned(),
                until: None,
            }],
        };
        let stamp = Some((updated, last_message.cast_unsigned()));
        Ok(Some(Found { session, stamp }))
    })?;
    sessions.filter_map(Result::transpose).collect()
}

/// Milliseconds since 1970.
fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.try_into().unwrap_or_default())
}

/// `opencode run` has nobody to ask, so it forbids questions in its sessions.
fn is_headless(rules: Option<&str>) -> bool {
    let rules = rules.and_then(|rules| super::parse(rules.as_bytes()));
    let rules = rules.as_ref().and_then(Value::as_array);
    let mut rules = rules.into_iter().flatten();
    rules.any(|rule| rule["permission"] == "question" && rule["action"] == "deny")
}

pub fn load(session: &Session) -> Details {
    let db = session
        .logs
        .first()
        .and_then(|log| super::database(&log.path));
    let prompts = db.and_then(|db| prompts(&db, &session.id).ok());
    let prompts = prompts.unwrap_or_default();
    let first = prompts.first().and_then(|prompt| super::title(prompt));
    Details {
        title: first.filter(|_| session.title.starts_with(NO_TITLE)),
        prompts,
        ..Details::default()
    }
}

fn prompts(db: &Connection, id: &str) -> Result<Vec<String>> {
    // What was undone stays here until the next message.
    let undone: Option<String> =
        db.query_row("SELECT revert FROM session WHERE id = ?1", [id], |row| {
            row.get(0)
        })?;
    let undone = undone.and_then(|undone| super::parse(undone.as_bytes()));
    let undone = undone.as_ref().and_then(|from| from["messageID"].as_str());

    let mut messages =
        db.prepare("SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created, id")?;
    let mut parts = db.prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY id")?;
    let mut messages = messages.query([id])?;
    let mut prompts = Vec::new();
    while let Some(message) = messages.next()? {
        let id = message.get_ref(0)?.as_str()?;
        if Some(id) == undone {
            break;
        }
        let about = message.get_ref(1)?.as_bytes()?;
        if !super::contains(about, r#""user""#)
            || super::parse(about).is_none_or(|about| about["role"] != "user")
        {
            continue;
        }
        let mut parts = parts.query([id])?;
        let mut texts = Vec::new();
        while let Some(part) = parts.next()? {
            texts.extend(text(part.get_ref(0)?.as_bytes()?));
        }
        prompts.extend(super::clean(&texts.join("\n")));
    }
    Ok(prompts)
}

/// Your text from a part of your message. The others are files and what OpenCode has added.
fn text(part: &[u8]) -> Option<String> {
    if !super::contains(part, r#""text""#) {
        return None;
    }
    let mut part = super::parse(part)?;
    if part["type"] != "text" || part["synthetic"] == true || part["ignored"] == true {
        return None;
    }
    match part["text"].take() {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// An answer that is not finished.
#[derive(Debug, PartialEq)]
pub struct Turn {
    pub session: String,
    /// The kinds of the questions to you that have no answer yet.
    pub questions: Vec<String>,
}

/// The turns that have begun after this time and are not over. One that was killed looks
/// the same. Subagents count as their session.
pub fn turns(file: &Path, since: SystemTime) -> Option<Vec<Turn>> {
    let db = super::database(file)?;
    unfinished(&db, since, SystemTime::now()).ok()
}

fn unfinished(db: &Connection, since: SystemTime, now: SystemTime) -> Result<Vec<Turn>> {
    let since = since.duration_since(UNIX_EPOCH).unwrap_or_default();
    let since = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
    // The time of a session changes with each message of yours.
    let mut last = db.prepare(
        "SELECT session.id, message.id, message.data FROM session JOIN message ON message.id =
            (SELECT id FROM message WHERE session_id = session.id
            ORDER BY time_created DESC, id DESC LIMIT 1)
        WHERE session.time_updated >= ?1 AND message.time_created >= ?1",
    )?;
    let mut parts = db.prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY id")?;
    let mut last = last.query([since])?;
    let mut turns = Vec::new();
    while let Some(row) = last.next()? {
        let about = super::parse(row.get_ref(2)?.as_bytes()?).unwrap_or_default();
        if about["role"] != "assistant" || !about["time"]["completed"].is_null() {
            continue;
        }
        let mut parts = parts.query([row.get_ref(1)?.as_str()?])?;
        let mut questions = Vec::new();
        while let Some(part) = parts.next()? {
            questions.extend(question(part.get_ref(0)?.as_bytes()?, now).map(str::to_owned));
        }
        turns.push(Turn {
            session: root(db, row.get(0)?)?,
            questions,
        });
    }
    Ok(turns)
}

/// The session that has started this one, maybe through others.
fn root(db: &Connection, mut id: String) -> Result<String> {
    let mut parent = db.prepare("SELECT parent_id FROM session WHERE id = ?1")?;
    // A damaged database could lead in circles.
    for _ in 0..100 {
        let next: Option<Option<String>> = parent.query_row([&id], |row| row.get(0)).optional()?;
        match next.flatten() {
            Some(next) => id = next,
            None => break,
        }
    }
    Ok(id)
}

/// Tools that end at once or, when they start their work, tell about it in `metadata`.
const QUICK_TOOLS: [&str; 10] = [
    "bash",
    "read",
    "glob",
    "grep",
    "edit",
    "write",
    "apply_patch",
    "skill",
    "todowrite",
    "task",
];
/// How long such a tool may take until then.
const QUICK: Duration = Duration::from_secs(2);

/// What a tool asks you about, if it does. OpenCode does not write down that it needs a permission,
/// but such a tool does not begin its work.
fn question(part: &[u8], now: SystemTime) -> Option<&'static str> {
    if !super::contains(part, r#""running""#) {
        return None;
    }
    let part = super::parse(part)?;
    let (tool, state) = (part["tool"].as_str()?, &part["state"]);
    if state["status"] != "running" {
        return None;
    }
    let started = || state["time"]["start"].as_i64().map(time);
    let is_late = || {
        let passed = now.duration_since(started()?).ok()?;
        Some(passed >= QUICK)
    };
    match tool {
        "question" => Some("question"),
        "plan_exit" => Some("approval"),
        tool if QUICK_TOOLS.contains(&tool)
            && state["metadata"].is_null()
            && is_late() == Some(true) =>
        {
            Some("approval")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice;

    use super::*;
    use crate::sources::{TempDir, local};

    /// The time of the first message in the made-up database.
    const START: i64 = 1_798_000_000_000;

    /// A made-up database, the tables are like those of OpenCode 1.19.6.
    fn database(name: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new(name);
        let file = dir.0.join("opencode.db");
        change(&file, include_str!("../../tests/fixtures/opencode.sql"));
        (dir, file)
    }

    fn change(file: &Path, sql: &str) {
        Connection::open(file).unwrap().execute_batch(sql).unwrap();
    }

    fn listed(file: &Path) -> Vec<Session> {
        let mut found = list(file, &mut Vec::new());
        found.sort_by(|a, b| a.session.id.cmp(&b.session.id));
        found.into_iter().map(|found| found.session).collect()
    }

    #[test]
    fn lists_only_conversations() {
        // Hidden: a subagent, an archived session, one without messages and `opencode run`.
        let (_dir, file) = database("opencode-list");
        let sessions = listed(&file);
        let seen: Vec<_> = sessions
            .iter()
            .map(|s| (s.id.as_str(), s.title.as_str(), s.cwd.to_str().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "ses_1",
                    "Разбор opencode.db",
                    &*local("C:/dev/simplePicker")
                ),
                (
                    "ses_2",
                    "New session - 2026-12-23T04:26:40.000Z",
                    &local("C:/dev/shop-api")
                ),
            ]
        );
        assert_eq!(sessions[0].updated, time(START + 60_000));
    }

    #[test]
    fn loads_only_what_you_typed() {
        let (_dir, file) = database("opencode-load");
        let sessions = listed(&file);
        let details = load(&sessions[0]);
        assert_eq!(
            details.prompts,
            ["разбери opencode.db", "посмотри @src/main.rs\nи тесты"]
        );
        assert_eq!(details.title, None);
        // The model has not made a title. The last message is undone.
        let details = load(&sessions[1]);
        assert_eq!(details.prompts, ["почему падает\nзаказ?"]);
        assert_eq!(details.title.as_deref(), Some("почему падает заказ?"));
    }

    #[test]
    fn sees_what_has_changed() {
        let (_dir, file) = database("opencode-changes");
        let mut known = Vec::new();
        let before = list(&file, &mut known);
        assert_eq!(list(&file, &mut known), before);
        change(
            &file,
            "INSERT INTO message VALUES ('msg_new', 'ses_1', 1798000090000, 1798000090000, '{}')",
        );
        let now = list(&file, &mut known);
        assert_eq!(now.len(), before.len());
        assert_ne!(now, before);

        // What cannot be read for a moment is not forgotten, but what is gone is.
        let whole = fs::read(&file).unwrap();
        fs::write(&file, vec![0; whole.len()]).unwrap();
        assert_eq!(list(&file, &mut known), now);
        assert!(listed(&file).is_empty());
        fs::remove_file(&file).unwrap();
        assert!(list(&file, &mut known).is_empty());
    }

    #[test]
    fn leaves_no_trace() {
        let (dir, file) = database("opencode-trace");
        let files = || {
            let mut files: Vec<_> = super::super::entries(&dir.0).collect();
            files.sort();
            files
        };
        let bytes = fs::read(&file).unwrap();
        let look = || {
            for session in listed(&file) {
                load(&session);
            }
            turns(&file, UNIX_EPOCH).unwrap();
        };
        // SQLite would put two files next to a database like this one even to read it.
        assert_eq!(&bytes[18..20], [2, 2], "it has a log of changes");
        assert_eq!(files(), slice::from_ref(&file));
        look();
        assert_eq!(files(), slice::from_ref(&file));

        // OpenCode has it open. What it has written is only in the log of changes yet.
        let open = Connection::open(&file).unwrap();
        open.execute_batch("UPDATE session SET title = 'new' WHERE id = 'ses_1'")
            .unwrap();
        let with_changes = files();
        assert_eq!(with_changes.len(), 3);
        assert_eq!(listed(&file)[0].title, "new");
        look();
        assert_eq!(files(), with_changes);
        assert_eq!(fs::read(&file).unwrap(), bytes);
        // And it can still write and close the database as usual.
        open.execute_batch("UPDATE session SET title = 'newer' WHERE id = 'ses_1'")
            .unwrap();
        drop(open);
        assert_eq!(files(), slice::from_ref(&file));
        assert_eq!(listed(&file)[0].title, "newer");
    }

    #[test]
    fn finds_unfinished_turns() {
        let (_dir, file) = database("opencode-turns");
        let db = Connection::open(&file).unwrap();
        let turns = |since| {
            let turns = unfinished(&db, time(since), time(START + 100_000)).unwrap();
            let mut turns: Vec<_> = turns
                .into_iter()
                .map(|turn| (turn.session, turn.questions.join(" ")))
                .collect();
            turns.sort();
            turns
        };
        let seen = |session: &str, questions: &str| (session.to_owned(), questions.to_owned());
        assert_eq!(turns(0), []);

        // A subagent of the first session begins, then the second one.
        db.execute_batch(
            r#"INSERT INTO message VALUES ('msg_s2', 'ses_1sub', 1798000070000, 0, '{"role":"assistant","time":{"created":1}}');
            UPDATE session SET time_updated = 1798000070000 WHERE id = 'ses_1sub';
            INSERT INTO message VALUES ('msg_29', 'ses_2', 1798000080000, 0, '{"role":"assistant","time":{"created":1}}');
            UPDATE session SET time_updated = 1798000080000 WHERE id = 'ses_2';"#,
        )
        .unwrap();
        assert_eq!(turns(0), [seen("ses_1", ""), seen("ses_2", "")]);
        // Whatever has worked on the first one does not run any more.
        assert_eq!(turns(START + 75_000), [seen("ses_2", "")]);

        let ask = r#"{"type":"tool","tool":"question","state":{"status":"running"}}"#;
        db.execute(
            "INSERT INTO part VALUES ('prt_9', 'msg_s2', 'ses_1sub', 0, 0, ?1)",
            [ask],
        )
        .unwrap();
        assert_eq!(turns(0), [seen("ses_1", "question"), seen("ses_2", "")]);

        // A loop of parents does not hang.
        db.execute_batch("UPDATE session SET parent_id = 'ses_1sub' WHERE id = 'ses_1'")
            .unwrap();
        assert_eq!(turns(0).len(), 2);
    }

    #[test]
    fn knows_which_tools_wait_for_you() {
        let question = |tool: &str, state: &str, passed: i64| {
            let start = format!(r#""time":{{"start":{START}}}"#);
            let part = format!(r#"{{"type":"tool","tool":"{tool}","state":{{{state},{start}}}}}"#);
            super::question(part.as_bytes(), time(START + passed))
        };
        let running = r#""status":"running","input":{}"#;
        let works = r#""status":"running","input":{},"metadata":{"output":""}"#;
        let done = r#""status":"completed","input":{},"output":"\"running\"""#;
        assert_eq!(question("question", running, 0), Some("question"));
        assert_eq!(question("plan_exit", running, 0), Some("approval"));
        for tool in ["bash", "read", "edit", "task"] {
            assert_eq!(question(tool, running, 500), None);
            assert_eq!(question(tool, running, 5000), Some("approval"));
            assert_eq!(question(tool, works, 5000), None);
            assert_eq!(question(tool, done, 5000), None);
            // The clock was moved back.
            assert_eq!(question(tool, running, -5000), None);
        }
        // These may take long and do not tell when they begin.
        for tool in ["webfetch", "my-server_search"] {
            assert_eq!(question(tool, running, 5000), None);
        }
        assert_eq!(super::question(b"\"running\"", UNIX_EPOCH), None);
    }

    #[test]
    fn survives_an_unknown_database() {
        let dir = TempDir::new("opencode-unknown");
        let file = dir.0.join("opencode.db");
        assert!(listed(&file).is_empty());
        assert_eq!(turns(&file, UNIX_EPOCH), None);
        // Nothing is created.
        assert!(!file.exists());

        change(&file, "CREATE TABLE session (id TEXT, name TEXT)");
        assert!(listed(&file).is_empty());
        assert_eq!(turns(&file, UNIX_EPOCH), None);

        let (_dir, file) = database("opencode-broken");
        change(
            &file,
            "UPDATE message SET data = 'cut' WHERE id = 'msg_11'; UPDATE part SET data = '[]' WHERE id = 'prt_21';
            UPDATE session SET revert = '7', permission = '{';",
        );
        let sessions = listed(&file);
        assert_eq!(sessions.len(), 3, "the rules of `opencode run` are lost");
        assert_eq!(
            load(&sessions[0]).prompts,
            ["посмотри @src/main.rs\nи тесты"]
        );
    }

    #[test]
    fn kilo_skips_migrated_sessions_and_leaves_no_trace() {
        let dir = TempDir::new("kilo-src");
        let file = dir.0.join("kilo.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE session (
                id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT,
                time_created INTEGER, time_updated INTEGER, time_archived INTEGER,
                permission TEXT, metadata TEXT
             );
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, data TEXT);
             INSERT INTO session VALUES
                ('k1', NULL, '/work/k', 'Kilo Chat', 1798000000000, 1798000010000, NULL, NULL, NULL),
                ('k2', NULL, '/work/k', 'Imported', 1798000000000, 1798000010000, NULL, NULL, '{\"migrate\":{\"from\":\"claude\"}}');
             INSERT INTO message VALUES ('m1', 'k1', 1798000005000, '{\"role\":\"user\"}');
             INSERT INTO message VALUES ('m2', 'k2', 1798000005000, '{\"role\":\"user\"}');",
        )
        .unwrap();
        drop(db);
        let before: Vec<_> = super::super::entries(&dir.0).collect();
        let found = list_for(&file, &mut Vec::new(), Agent::Kilo);
        let after: Vec<_> = super::super::entries(&dir.0).collect();
        assert_eq!(after, before);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session.agent, Agent::Kilo);
        assert_eq!(found[0].session.id, "k1");
    }
}
