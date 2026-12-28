//! Kimi Code: `sessions/<project>/session_<uuid>/state.json` describes a session,
//! its messages are in `agents/main/wire.jsonl` next to it.

use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

use super::Lines;
use super::memory::{Found, Known};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let states: Vec<_> = dirs(root).map(|dir| dir.join("state.json")).collect();
    // It is written with each message of yours and at the end of each answer. Nothing between them
    // is of interest here.
    known.sessions(&states, slice::from_ref, &[], all, |state| session(state))
}

/// The folders of all sessions.
fn dirs(root: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    super::entries(&root.join("sessions"))
        .flat_map(|project| super::entries(&project))
        .filter(|dir| is_id(super::file_name(dir)))
}

/// The ID of each session and the folder with a file for each window that has it open. The folder
/// stays when they are closed. Older versions do not make it.
pub fn windows(root: &Path) -> impl Iterator<Item = (String, PathBuf)> + use<> {
    dirs(root).map(|dir| (super::file_name(&dir).to_owned(), dir.join("presence")))
}

fn is_id(name: &str) -> bool {
    name.strip_prefix("session_").is_some_and(super::is_uuid)
}

fn session(state: &Path) -> Option<Session> {
    let dir = state.parent()?;
    let about = super::parse(&std::fs::read(state).ok()?)?;
    if about["archived"] == true || about["custom"]["child_session_kind"] == "child" {
        return None;
    }
    let updated = about["updatedAt"].as_u64();
    let updated = updated.map(|ms| UNIX_EPOCH + Duration::from_millis(ms));
    Some(Session {
        agent: Agent::Kimi,
        id: super::file_name(dir).to_owned(),
        // There is none if nothing has been said, and in older versions for `kimi -p`.
        title: super::title(about["title"].as_str()?)?,
        // The folder is written with slashes, the components are joined as Windows does it.
        cwd: Path::new(about["cwd"].as_str()?).components().collect(),
        branch: None,
        updated: updated.unwrap_or_else(|| super::modified(state)),
        logs: vec![Log {
            path: wire(dir, "main"),
            until: None,
        }],
    })
}

/// The log of an agent in the folder of a session. Subagents have their own.
fn wire(dir: &Path, agent: &str) -> PathBuf {
    dir.join("agents").join(agent).join("wire.jsonl")
}

/// The logs of all agents of a session, the main one first.
pub fn wires(root: &Path, id: &str) -> Vec<PathBuf> {
    let projects = super::entries(&root.join("sessions"));
    let Some(dir) = projects.map(|p| p.join(id)).find(|dir| dir.is_dir()) else {
        return Vec::new();
    };
    let agents = super::entries(&dir.join("agents"));
    let others = agents.filter(|agent| super::file_name(agent) != "main");
    let mut wires = vec![wire(&dir, "main")];
    wires.extend(others.map(|agent| agent.join("wire.jsonl")));
    wires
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
    // The second one is typed while the agent is busy.
    let types = ["turn.prompt", "turn.steer"];
    if !types.iter().any(|kind| super::contains(line, kind)) {
        return None;
    }
    let row = super::parse(line)?;
    if !types.contains(&row["type"].as_str()?) {
        return None;
    }
    let origin = &row["origin"];
    match origin["kind"].as_str()? {
        "user" => super::clean(&super::text_of(&row["input"])),
        // The message holds the whole text of the skill.
        "skill_activation" if origin["trigger"] == "user-slash" => {
            let args = origin["skillArgs"].as_str().unwrap_or_default();
            super::clean(&format!("/{} {args}", origin["skillName"].as_str()?))
        }
        _ => None,
    }
}

/// What the end of a log says about the last turn.
#[derive(Debug, Default, PartialEq)]
pub struct Turn {
    pub is_over: bool,
    /// The kinds of the questions to you that have no answer yet.
    pub questions: Vec<String>,
}

pub fn turn(end: &[u8]) -> Turn {
    let mut is_over = false;
    let mut questions: Vec<(Value, String)> = Vec::new();
    for line in end.split(|&b| b == b'\n') {
        if !super::contains(line, r#""turn."#)
            && !super::contains(line, r#""agent.turn."#)
            && !super::contains(line, r#""interaction."#)
        {
            continue;
        }
        let Some(mut row) = super::parse(line) else {
            continue;
        };
        match row["type"].as_str() {
            Some("turn.prompt" | "agent.turn.started") => {
                is_over = false;
                questions.clear();
            }
            Some("turn.ended" | "agent.turn.ended") => {
                is_over = true;
                questions.clear();
            }
            Some("interaction.request") => {
                let kind = row["kind"].as_str().unwrap_or_default().to_owned();
                questions.push((row["id"].take(), kind));
            }
            Some("interaction.resolved") => questions.retain(|(id, _)| *id != row["id"]),
            _ => {}
        }
    }
    Turn {
        is_over,
        questions: questions.into_iter().map(|(_, kind)| kind).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::{fixture, list_once, local};

    fn sessions() -> Vec<Session> {
        let mut sessions = list_once(list, &fixture(".kimi-code"));
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }

    #[test]
    fn lists_only_conversations() {
        let sessions = sessions();
        let seen: Vec<_> = sessions
            .iter()
            .map(|s| (s.title.as_str(), s.cwd.to_str().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [
                ("разбери wire.jsonl", &*local("C:/dev/simplePicker")),
                ("Kimi: свой заголовок", &local("C:/dev/shop-api")),
            ]
        );
        assert_eq!(
            sessions[0].id,
            "session_c1b0de00-0000-4000-8000-000000000001"
        );
        let time = super::super::time("2026-12-21T09:01:00Z").unwrap();
        assert_eq!(sessions[0].updated, time);
    }

    #[test]
    fn knows_the_folder_of_a_session() {
        let uuid = "c1b0de00-0000-4000-8000-000000000001";
        assert!(is_id(&format!("session_{uuid}")));
        // Kimi Code puts files with such names next to the folders.
        for other in [uuid.to_owned(), format!("session_{uuid}.0a1b2c3d4e5f6")] {
            assert!(!is_id(&other), "{other}");
        }
    }

    #[test]
    fn loads_only_what_you_typed() {
        let prompts = |session: &Session| load(session).prompts;
        let sessions = sessions();
        assert_eq!(
            prompts(&sessions[0]),
            ["разбери wire.jsonl", "и ещё turn.steer"]
        );
        assert_eq!(
            prompts(&sessions[1]),
            ["/review src/orders", "проверь ещё раз"]
        );
    }

    #[test]
    fn understands_the_last_turn() {
        let turn = |rows: &[&str]| {
            let turn = turn(rows.join("\n").as_bytes());
            (turn.is_over, turn.questions.join(" "))
        };
        let begin = r#"{"type":"turn.prompt","turnId":1}"#;
        let ask = r#"{"type":"interaction.request","id":"a","kind":"approval"}"#;
        let ask_too = r#"{"type":"interaction.request","id":"b","kind":"question"}"#;
        let answer = r#"{"type":"interaction.resolved","id":"a"}"#;
        let end = r#"{"type":"turn.ended","turnId":1}"#;
        let seen = |is_over, questions: &str| (is_over, questions.to_owned());
        // The beginning of a long turn may be too far from the end of the log.
        for rows in [&[][..], &[begin], &["broken", end, begin]] {
            assert_eq!(turn(rows), seen(false, ""));
        }
        assert_eq!(turn(&[begin, ask]), seen(false, "approval"));
        assert_eq!(
            turn(&[begin, ask, ask_too]),
            seen(false, "approval question")
        );
        assert_eq!(
            turn(&[begin, ask, ask_too, answer]),
            seen(false, "question")
        );
        assert_eq!(turn(&[begin, ask, answer, end]), seen(true, ""));
        // It was interrupted before you have answered.
        assert_eq!(turn(&[begin, ask, end]), seen(true, ""));
        assert_eq!(turn(&[begin, ask, begin]), seen(false, ""));
        assert_eq!(turn(&[r#"{"type":"agent.turn.ended"}"#]), seen(true, ""));
    }

    #[test]
    fn finds_the_logs_of_all_agents() {
        let id = "session_c1b0de00-0000-4000-8000-000000000001";
        let wires = wires(&fixture(".kimi-code"), id);
        let agents: Vec<_> = wires
            .iter()
            .map(|wire| super::super::file_name(wire.parent().unwrap()))
            .collect();
        assert_eq!(agents, ["main", "agent-0"]);
        assert!(super::wires(&fixture(".kimi-code"), "session_0").is_empty());
    }
}
