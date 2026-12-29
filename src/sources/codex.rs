//! Codex: `sessions/**/rollout-<time>-<thread>[_<rollout>].jsonl[.zst]` and `session_index.jsonl`.
//!
//! What to show and how to name it follows the list in `codex resume`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::LazyLock;

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::kernels;
use crate::session::{Agent, Details, Log, Session};

/// A log file, as described by its name.
struct Rollout {
    path: PathBuf,
    started: String,
    thread: String,
}

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let mut rollouts = HashMap::new();
    find_rollouts(&root.join("sessions"), &mut rollouts);
    let index = root.join("session_index.jsonl");
    let names = LazyLock::new(|| names(&index));

    // After a revert a session goes on in a new file, so the newest file is the current one.
    let mut current: HashMap<&str, &Rollout> = HashMap::new();
    for rollout in rollouts.values() {
        let newest = current.entry(&rollout.thread).or_insert(rollout);
        if rollout.started > newest.started {
            *newest = rollout;
        }
    }
    let current: Vec<_> = current.into_values().collect();
    let common = [index.clone()];
    let read = |rollout: &&Rollout| session(rollout, &rollouts, &names);
    known.sessions(
        &current,
        |rollout| slice::from_ref(&rollout.path),
        &common,
        all,
        read,
    )
}

/// Collects log files by rollout ID.
fn find_rollouts(dir: &Path, found: &mut HashMap<String, Rollout>) {
    for path in super::entries(dir) {
        let Some((id, rollout)) = rollout(&path) else {
            // If it is not a folder either, there is nothing in it.
            find_rollouts(&path, found);
            continue;
        };
        // Codex unpacks an old log to go on with it, for a moment both files exist.
        let packed = path.extension().is_some_and(|e| e == "zst");
        if !packed || !found.contains_key(&id) {
            found.insert(id, rollout);
        }
    }
}

fn rollout(path: &Path) -> Option<(String, Rollout)> {
    let name = super::file_name(path);
    let name = name
        .strip_suffix(".zst")
        .unwrap_or(name)
        .strip_prefix("rollout-")?
        .strip_suffix(".jsonl")?;
    let (started, ids) = (name.get(..19)?, name.get(20..)?);
    let (thread, id) = ids.split_once('_').unwrap_or((ids, ids));
    (super::is_uuid(thread) && super::is_uuid(id)).then(|| {
        let rollout = Rollout {
            path: path.to_owned(),
            started: started.to_owned(),
            thread: thread.to_owned(),
        };
        (id.to_owned(), rollout)
    })
}

/// Session names. A new name is added to the end of the file, so the last one wins.
fn names(index: &Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let Ok(mut lines) = Lines::open(index) else {
        return names;
    };
    while let Some(line) = lines.next_line() {
        if let Some(row) = super::parse(line)
            && let Some(id) = row["id"].as_str()
            && let Some(name) = row["thread_name"].as_str().and_then(super::title)
        {
            names.insert(id.to_owned(), name);
        }
    }
    names
}

fn session(
    rollout: &Rollout,
    rollouts: &HashMap<String, Rollout>,
    names: &HashMap<String, String>,
) -> Option<Session> {
    let (meta, mut opened) = meta_and_lines(&rollout.path)?;
    if hidden(&meta) {
        return None;
    }
    let id = meta["id"].as_str().filter(|id| super::is_uuid(id))?;
    let logs = history(rollout, &meta, rollouts);
    let title = match names.get(id) {
        Some(name) => name.clone(),
        // No name and no messages: opened and closed again.
        // Reuse the already-open stream (and zstd decoder) when there is no revert chain.
        None if logs.len() == 1 => super::title(&first_prompt_in(&mut opened, logs[0].until)?)?,
        None => super::title(&first_prompt(&logs)?)?,
    };
    drop(opened);

    // The end of a packed log is out of quick reach, `load` corrects both values.
    let mut place = Place {
        cwd: meta["cwd"].as_str().map(folder),
        updated: Some(super::modified(&rollout.path)),
    };
    if rollout.path.extension().is_some_and(|e| e == "jsonl") {
        let tail = super::tail(&rollout.path);
        tail.split(|&b| b == b'\n')
            .for_each(|line| place.see_line(line));
    }
    Some(Session {
        agent: Agent::Codex,
        id: id.to_owned(),
        title,
        cwd: place.cwd.unwrap_or_default(),
        branch: meta["git"]["branch"].as_str().map(str::to_owned),
        updated: place.updated?,
        logs,
    })
}

/// The first record of a log describes the session, returning the open stream for further reading.
fn meta_and_lines(path: &Path) -> Option<(Value, Lines)> {
    let mut lines = Lines::open(path).ok()?;
    let mut row = super::parse(lines.next_line()?)?;
    (row["type"] == "session_meta").then(|| (row["payload"].take(), lines))
}

/// The first record of a log describes the session.
fn meta(path: &Path) -> Option<Value> {
    meta_and_lines(path).map(|(meta, _)| meta)
}

/// Subagents, reviews, side chats, `codex exec` and copies attached to other sessions.
fn hidden(meta: &Value) -> bool {
    let source = &meta["source"];
    meta["thread_source"].as_str().is_some_and(|s| s != "user")
        || meta["attached_thread"] == true
        || source.get("subagent").is_some()
        || source.get("internal").is_some()
        || source == "exec"
        || source == "mcp"
}

/// The log itself and the files it continues, oldest first.
fn history(rollout: &Rollout, meta: &Value, rollouts: &HashMap<String, Rollout>) -> Vec<Log> {
    let mut logs = vec![Log {
        path: rollout.path.clone(),
        until: None,
    }];
    let mut base = meta["history_base"].clone();
    // The field is called thread_id, but it holds a rollout ID.
    while let Some(older) = base["thread_id"].as_str().and_then(|id| rollouts.get(id)) {
        if logs.iter().any(|log| log.path == older.path) {
            break;
        }
        logs.push(Log {
            path: older.path.clone(),
            until: base["end_ordinal_exclusive"].as_u64(),
        });
        base = self::meta(&older.path).map_or(Value::Null, |m| m["history_base"].clone());
    }
    logs.reverse();
    logs
}

fn first_prompt_in(lines: &mut Lines, until: Option<u64>) -> Option<String> {
    (0..HEAD_LINES).find_map(|_| prompt(lines.next_line()?, until))
}

fn first_prompt(logs: &[Log]) -> Option<String> {
    logs.iter().find_map(|log| {
        let mut lines = Lines::open(&log.path).ok()?;
        first_prompt_in(&mut lines, log.until)
    })
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    let mut place = Place::default();
    for log in &session.logs {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            prompts.extend(prompt(line, log.until));
            // Only the current file says where the session is now.
            if log.until.is_none() {
                place.see_line(line);
            }
        }
    }
    Details {
        prompts,
        title: None,
        cwd: place.cwd,
        updated: place.updated,
    }
}

/// Whether a command still runs in the background. The server ends it soon after the window.
pub fn is_waiting(session: &Session) -> bool {
    let number = |line: &[u8], before: &str| {
        let start = kernels::find_substr(line, before.as_bytes())? + before.len();
        let digits = line[start..].iter().take_while(|b| b.is_ascii_digit());
        Some(digits.copied().collect::<Vec<_>>())
    };
    let mut running = Vec::new();
    for log in session.logs.iter().filter(|log| log.until.is_none()) {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            if super::contains(line, r#""function_call_output""#) {
                running.extend(number(line, "Process running with session ID "));
            } else if let Some(ended) = number(line, r#""process_id":""#) {
                running.retain(|command| *command != ended);
            }
        }
    }
    !running.is_empty()
}

/// All logs of a session, also those from before a revert, and then those of its subagents:
/// `codex delete` removes the same. Other sessions can go on from them.
pub fn files(root: &Path, id: &str) -> Vec<PathBuf> {
    let mut rollouts = HashMap::new();
    find_rollouts(&root.join("sessions"), &mut rollouts);
    let rollouts: Vec<_> = rollouts.into_values().collect();
    let parents = super::at_once(&rollouts, |rollout| {
        (rollout.thread.clone(), parent(&rollout.path))
    });
    let mut threads = vec![id];
    let mut n = 0;
    while let Some(&thread) = threads.get(n) {
        // A subagent can have others.
        for (child, parent) in &parents {
            if parent.as_deref() == Some(thread) && !threads.contains(&child.as_str()) {
                threads.push(child);
            }
        }
        n += 1;
    }
    let mut files = Vec::new();
    for thread in threads {
        for Rollout { path, .. } in rollouts.iter().filter(|r| r.thread == thread) {
            // If a packed copy is there too, only the other one has been found.
            let mut packed = path.clone().into_os_string();
            packed.push(".zst");
            files.extend([path.clone(), packed.into()]);
        }
    }
    files
}

/// The session that has started this one as its subagent.
fn parent(path: &Path) -> Option<String> {
    let source = &meta(path)?["source"];
    let parent = &source["subagent"]["thread_spawn"]["parent_thread_id"];
    parent.as_str().map(str::to_owned)
}

/// The current folder and the time of the last record.
#[derive(Default)]
struct Place {
    cwd: Option<PathBuf>,
    updated: Option<std::time::SystemTime>,
}

impl Place {
    fn see(&mut self, row: &Value) {
        if let Some(time) = row["timestamp"].as_str().and_then(super::time) {
            self.updated = Some(time);
        }
        let payload = &row["payload"];
        let cwd = match row["type"].as_str() {
            Some("turn_context") => &payload["cwd"],
            _ => &payload["thread_settings"]["cwd"],
        };
        if let Some(cwd) = cwd.as_str() {
            self.cwd = Some(folder(cwd));
        }
    }

    /// The same without parsing every line: the type and the time are at its start.
    fn see_line(&mut self, line: &[u8]) {
        let head = &line[..line.len().min(256)];
        if super::contains(head, r#""turn_context""#)
            || super::contains(head, r#""thread_settings_applied""#)
        {
            if let Some(row) = super::parse(line) {
                self.see(&row);
            }
        } else if let Ok(head) = str::from_utf8(&head[..head.len().min(64)])
            && let Some(time) = super::between(head, r#""timestamp":""#, r#"""#)
            && let Some(time) = super::time(time)
        {
            self.updated = Some(time);
        }
    }
}

/// Codex sometimes writes Windows paths in the long form, `\\?\C:\dev`.
fn folder(cwd: &str) -> PathBuf {
    PathBuf::from(cwd.strip_prefix(r"\\?\").unwrap_or(cwd))
}

/// Your message from a log line, if it is one and the session still has it.
fn prompt(line: &[u8], until: Option<u64>) -> Option<String> {
    if !super::contains(line, r#""UserMessage""#) {
        return None;
    }
    let row = super::parse(line)?;
    let item = &row["payload"]["item"];
    let reverted = until.is_some_and(|until| row["ordinal"].as_u64().is_none_or(|n| n >= until));
    if item["type"] != "UserMessage" || reverted {
        return None;
    }
    let content = &item["content"];
    typed(super::text_of(content).trim()).or_else(|| {
        let has_more = content
            .as_array()?
            .iter()
            .any(|block| block["type"] != "text");
        has_more.then(|| "[Image]".to_owned())
    })
}

fn typed(text: &str) -> Option<String> {
    // Answers to the agent's questions.
    let reply = "send_user_message_question_reply>";
    if let Some(json) = super::between(text, &format!("<{reply}"), &format!("</{reply}")) {
        let answers: Value = serde_json::from_str(json).ok()?;
        let answers: Vec<_> = answers
            .as_array()?
            .iter()
            .filter_map(|a| a["answer"].as_str())
            .collect();
        return super::clean(&answers.join("\n"));
    }
    // Attached files and quotes go first, then your text under this heading.
    if text.starts_with("# ")
        && let Some((_, rest)) = text.split_once("\n## My request")
    {
        return super::clean(rest.split_once('\n')?.1);
    }
    super::clean(text)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use serde_json::json;

    use super::*;
    use crate::sources::{TempDir, fixture};

    fn sessions(root: &Path) -> Vec<Session> {
        let mut sessions = super::super::list_once(list, root);
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }

    /// Copies the made-up logs, packed the way Codex does it.
    fn pack(from: &Path, to: &Path, keep_plain: bool) {
        fs::create_dir_all(to).unwrap();
        for path in crate::sources::entries(from) {
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                pack(&path, &to.join(name), keep_plain);
                continue;
            }
            if name.starts_with("rollout-") {
                let packed = zstd::encode_all(fs::File::open(&path).unwrap(), 3).unwrap();
                fs::write(to.join(format!("{name}.zst")), packed).unwrap();
            }
            if keep_plain || !name.starts_with("rollout-") {
                fs::copy(&path, to.join(name)).unwrap();
            }
        }
    }

    #[test]
    fn knows_whether_a_command_still_runs() {
        let dir = TempDir::new("codex-waiting");
        let log = dir.0.join("rollout-1.jsonl");
        let session = Session {
            agent: Agent::Codex,
            id: "1".to_owned(),
            title: String::new(),
            cwd: PathBuf::new(),
            branch: None,
            updated: std::time::SystemTime::now(),
            logs: vec![Log {
                path: log.clone(),
                until: None,
            }],
        };
        let running = |id: &str| {
            let output =
                format!("Wall time: 1 seconds\nProcess running with session ID {id}\nOutput:");
            json!({"payload": {"type": "function_call_output", "output": output}}).to_string()
        };
        let ended = |id: &str| {
            let item = json!({"type": "CommandExecution", "process_id": id});
            json!({"payload": {"type": "item_completed", "item": item}}).to_string()
        };
        let said = json!({"payload": {"text": "Process running with session ID 7"}}).to_string();
        let is_waiting = |lines: &[String]| {
            fs::write(&log, lines.join("\n")).unwrap();
            super::is_waiting(&session)
        };
        assert!(!is_waiting(&[]) && !is_waiting(&[said]));
        assert!(is_waiting(&[running("14")]));
        assert!(!is_waiting(&[running("14"), running("14"), ended("14")]));
        assert!(is_waiting(&[running("14"), running("145"), ended("14")]));
    }

    #[test]
    fn lists_what_codex_lists() {
        // Hidden: an empty session, subagents, reviews, attached copies, side chats, `codex exec`.
        let sessions = sessions(&fixture(".codex"));
        let shown: Vec<_> = sessions
            .iter()
            .map(|s| {
                (
                    s.title.as_str(),
                    s.cwd.to_str().unwrap(),
                    s.branch.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("Sprite batching", r"C:\dev\game-engine", Some("sprites")),
                ("разбери заметки по темам", r"C:\dev\notes", None),
            ]
        );
        assert_eq!(
            sessions[0].updated,
            crate::sources::time("2026-12-12T09:10:00Z").unwrap()
        );
    }

    #[test]
    fn joins_the_files_of_a_reverted_session() {
        let session = &sessions(&fixture(".codex"))[0];
        assert_eq!(session.logs.len(), 2);
        assert_eq!(
            load(session).prompts,
            [
                "собери спрайты в один батч",
                "лучше через атлас текстур",
                "2048\nBC7",
            ]
        );
    }

    #[test]
    fn unwraps_attached_files() {
        let session = &sessions(&fixture(".codex"))[1];
        assert_eq!(
            load(session).prompts,
            ["разбери заметки\nпо темам", "[Image]"]
        );
    }

    #[test]
    fn reads_packed_logs() {
        let dir = TempDir::new("codex-packed");
        pack(&fixture(".codex"), &dir.0, false);
        let plain = sessions(&fixture(".codex"));
        let packed = sessions(&dir.0);
        assert_eq!(packed.len(), plain.len());
        for (mut packed, plain) in packed.into_iter().zip(plain) {
            let details = load(&packed);
            assert_eq!(details.prompts, load(&plain).prompts);
            packed.refine(&details);
            assert_eq!(
                (packed.id, packed.title, packed.cwd, packed.updated),
                (plain.id, plain.title, plain.cwd, plain.updated)
            );
        }
    }

    #[test]
    fn subagents_belong_to_the_session() {
        let dir = TempDir::new("codex-subagents");
        let sessions = dir.0.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let id = |n: u32| format!("01a20000-0000-7000-8000-0000000000{n}");
        let name = |n: u32| format!("rollout-2026-12-27T00-00-{n}-{}.jsonl", id(n));
        let spawned_by = |n| json!({"subagent": {"thread_spawn": {"parent_thread_id": id(n)}}});
        for (n, source, parent) in [
            (20, json!("cli"), None),
            (21, spawned_by(20), Some(20)),
            (22, spawned_by(21), Some(21)),
            // These two have started each other, which cannot be.
            (23, spawned_by(24), Some(24)),
            (24, spawned_by(23), Some(23)),
            // Codex does not count a review and an attached copy as subagents.
            (25, json!({"subagent": {"other": "guardian"}}), Some(20)),
            (26, json!("vscode"), Some(20)),
            (30, json!("cli"), None),
            (31, spawned_by(30), Some(30)),
        ] {
            let payload =
                json!({"id": id(n), "source": source, "parent_thread_id": parent.map(id)});
            let row = json!({"type": "session_meta", "payload": payload});
            fs::write(sessions.join(name(n)), row.to_string()).unwrap();
        }
        let of = |n| -> Vec<_> {
            let files = files(&dir.0, &id(n)).into_iter();
            files.filter(|file| file.exists()).collect()
        };
        let named =
            |all: &[u32]| -> Vec<_> { all.iter().map(|&n| sessions.join(name(n))).collect() };
        assert_eq!(of(20), named(&[20, 21, 22]));
        assert_eq!(of(30), named(&[30, 31]));
        assert_eq!(of(23), named(&[23, 24]));
        assert_eq!(of(99), named(&[]));
    }

    #[test]
    fn prefers_the_unpacked_copy() {
        let dir = TempDir::new("codex-both");
        pack(&fixture(".codex"), &dir.0, true);
        let session = &sessions(&dir.0)[1];
        let more = r#"{"ordinal":9,"type":"event_msg","payload":{"item":{"type":"UserMessage","content":[{"type":"text","text":"и ещё"}]}}}"#;
        let log = fs::OpenOptions::new()
            .append(true)
            .open(&session.logs[0].path);
        writeln!(log.unwrap(), "{more}").unwrap();

        let sessions = sessions(&dir.0);
        assert_eq!(sessions.len(), 2);
        assert_eq!(
            load(&sessions[1]).prompts,
            ["разбери заметки\nпо темам", "[Image]", "и ещё"]
        );
    }
}
