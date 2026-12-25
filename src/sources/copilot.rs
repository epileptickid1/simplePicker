//! GitHub Copilot CLI: `session-state/<uuid>/events.jsonl`,
//! the title and the folder are in `workspace.yaml` next to it.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let files: Vec<_> = super::entries(&root.join("session-state"))
        .filter(|dir| super::is_uuid(super::file_name(dir)))
        .map(|dir| [events(&dir), dir.join("workspace.yaml")])
        .collect();
    known.sessions(&files, |files| files, &[], all, session)
}

fn events(dir: &Path) -> PathBuf {
    dir.join("events.jsonl")
}

/// The log of a session.
pub fn log(root: &Path, id: &str) -> PathBuf {
    events(&root.join("session-state").join(id))
}

fn session([log, about]: &[PathBuf; 2]) -> Option<Session> {
    let id = super::file_name(log.parent()?);
    // It appears together with your first message.
    let mut lines = Lines::open(log).ok()?;
    let about = fs::read_to_string(about).unwrap_or_default();
    let name = value(&about, "name").and_then(|name| super::title(&name));
    let mut first_prompt = || (0..HEAD_LINES).find_map(|_| prompt(lines.next_line()?));
    Some(Session {
        agent: Agent::Copilot,
        id: id.to_owned(),
        title: name.or_else(|| super::title(&first_prompt()?))?,
        cwd: value(&about, "cwd").map(PathBuf::from).unwrap_or_default(),
        branch: value(&about, "branch"),
        updated: super::modified(log),
        logs: vec![Log {
            path: log.clone(),
            until: None,
        }],
    })
}

/// A text from the top level of a YAML file, as Copilot writes it. Line breaks may be lost.
fn value(yaml: &str, key: &str) -> Option<String> {
    let mut lines = yaml.lines();
    let first = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
    let first = first.trim();
    // A long text goes on in the lines below, moved to the right.
    let more = lines.take_while(|line| line.is_empty() || line.starts_with(' '));
    let more: Vec<_> = more.map(str::trim).collect();
    if first.starts_with(['|', '>']) {
        return Some(more.join("\n"));
    }
    let text = [&[first], &more[..]].concat().join(" ");
    let text = text.trim_end();
    match text.chars().next()? {
        '"' => serde_json::from_str(text).ok(),
        '\'' => {
            let text = text.strip_prefix('\'')?.strip_suffix('\'')?;
            Some(text.replace("''", "'"))
        }
        _ => (!matches!(text, "null" | "~")).then(|| text.to_owned()),
    }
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

/// Your message from a log line, if it is one.
fn prompt(line: &[u8]) -> Option<String> {
    if !super::contains(line, r#""user.message""#) {
        return None;
    }
    let row = super::parse(line)?;
    let data = &row["data"];
    // Subagents, skills and the autopilot get messages too, but not from you.
    let from_others = row["agentId"].is_string()
        || data["source"].as_str().is_some_and(|s| s != "user")
        || data["isAutopilotContinuation"] == true;
    if row["type"] != "user.message" || from_others {
        return None;
    }
    super::clean(data["content"].as_str()?)
}

/// Tools that do nothing but ask you.
const ASKING_TOOLS: [&str; 2] = ["ask_user", "exit_plan_mode"];

/// The kinds of the questions to you at the end of a log that have no answer yet:
/// `permission` and others, also the names of the tools that ask.
pub fn questions(end: &[u8]) -> Vec<String> {
    let mut questions: Vec<(Value, String)> = Vec::new();
    for line in end.split(|&b| b == b'\n') {
        let wanted = [
            r#".requested""#,
            r#".completed""#,
            r#""tool.execution_"#,
            r#""user.message""#,
        ];
        if !wanted.iter().any(|kind| super::contains(line, kind)) {
            continue;
        }
        let Some(mut row) = super::parse(line) else {
            continue;
        };
        let kind = row["type"].as_str().unwrap_or_default().to_owned();
        let data = &mut row["data"];
        match kind.as_str() {
            // Whatever was asked before is over.
            "user.message" => questions.clear(),
            "tool.execution_start" => {
                let tool = data["toolName"].as_str().unwrap_or_default().to_owned();
                if ASKING_TOOLS.contains(&tool.as_str()) {
                    questions.push((data["toolCallId"].take(), tool));
                }
            }
            "tool.execution_complete" => questions.retain(|(id, _)| *id != data["toolCallId"]),
            kind => {
                if let Some(kind) = kind.strip_suffix(".requested") {
                    questions.push((data["requestId"].take(), kind.to_owned()));
                } else if kind.ends_with(".completed") {
                    questions.retain(|(id, _)| *id != data["requestId"]);
                }
            }
        }
    }
    questions.into_iter().map(|(_, kind)| kind).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::{TempDir, fixture, list_once};

    fn sessions() -> Vec<Session> {
        let mut sessions = list_once(list, &fixture(".copilot"));
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }

    #[test]
    fn lists_only_conversations() {
        let sessions = sessions();
        let seen: Vec<_> = sessions
            .iter()
            .map(|s| (s.title.as_str(), s.branch.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                (r#"fix: the "orders" index # it's slow"#, Some("fix/orders")),
                ("сравни два индекса", None),
            ]
        );
        assert_eq!(sessions[0].id, "c0b0de00-0000-4000-8000-000000000001");
        assert_eq!(sessions[0].cwd, Path::new(r"C:\dev\shop-api"));
    }

    #[test]
    fn loads_only_what_you_typed() {
        assert_eq!(
            load(&sessions()[0]).prompts,
            [
                r#"fix: the "orders" index # it's slow"#,
                "теперь тест\nна откат миграции"
            ]
        );
    }

    #[test]
    fn reads_the_texts_of_the_description() {
        // The first ones are as Copilot has written them.
        let yaml = r#"id: 1
name: |-
  first line
  second: line

  fourth
quoted: 'fix: the "quoted" thing # not a comment'
plain: it's 'single' \ back
escaped: "tab\tand \"quotes\""
folded: a long text
  goes on here
nothing: null
empty:
last: 'it''s'
"#;
        let value = |key| value(yaml, key);
        let text = |text: &str| Some(text.to_owned());
        assert_eq!(value("name"), text("first line\nsecond: line\n\nfourth"));
        assert_eq!(
            value("quoted"),
            text("fix: the \"quoted\" thing # not a comment")
        );
        assert_eq!(value("plain"), text(r"it's 'single' \ back"));
        assert_eq!(value("escaped"), text("tab\tand \"quotes\""));
        assert_eq!(value("folded"), text("a long text goes on here"));
        assert_eq!(value("last"), text("it's"));
        // The second one is inside of another text, the last one is the beginning of a key.
        for key in ["nothing", "empty", "missing", "second", "quote"] {
            assert_eq!(value(key), None, "{key}");
        }
    }

    #[test]
    fn a_new_name_is_seen_although_the_log_is_the_same() {
        let dir = TempDir::new("copilot-name");
        let id = "c0b0de00-0000-4000-8000-000000000001";
        let session = dir.0.join("session-state").join(id);
        fs::create_dir_all(&session).unwrap();
        let from = fixture(".copilot").join("session-state").join(id);
        fs::copy(from.join("events.jsonl"), session.join("events.jsonl")).unwrap();
        let mut known = Known::default();
        for name in ["one", "another"] {
            fs::write(session.join("workspace.yaml"), format!("name: {name}\n")).unwrap();
            let found = list(&dir.0, &mut known, false);
            assert_eq!(found[0].session.title, name);
        }
    }

    #[test]
    fn knows_which_questions_are_open() {
        let row = |kind: &str, id: &str| {
            format!(r#"{{"type":"{kind}","data":{{"requestId":"{id}"}}}}"#) + "\n"
        };
        let asked = row("permission.requested", "1") + &row("user_input.requested", "2");
        let open = |log: &str| questions(log.as_bytes()).join(" ");
        assert_eq!(open(&asked), "permission user_input");
        let answered = asked.clone() + &row("permission.completed", "1");
        assert_eq!(open(&answered), "user_input");
        assert_eq!(open(&(answered + &row("user_input.completed", "2"))), "");
        // Copilot was closed without an answer, and the session goes on.
        assert_eq!(open(&(asked + r#"{"type":"user.message","data":{}}"#)), "");
        assert_eq!(open("broken .requested\"\n"), "");

        let tool = |kind: &str, name: &str| {
            let data = format!(r#"{{"toolCallId":"{name}","toolName":"{name}"}}"#);
            format!(r#"{{"type":"tool.execution_{kind}","data":{data}}}"#) + "\n"
        };
        // The second one works, it does not ask.
        let asked = tool("start", "ask_user") + &tool("start", "powershell");
        assert_eq!(open(&asked), "ask_user");
        assert_eq!(open(&(asked + &tool("complete", "ask_user"))), "");
    }
}
