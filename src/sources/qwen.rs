//! Qwen Code (`qwen`): `projects/<id>/chats/<session>.jsonl` and `tmp/<id>/chats/<session>.jsonl`.

use std::path::{Path, PathBuf};
use std::slice;

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let mut logs = Vec::new();
    for sub in ["projects", "tmp"] {
        let base = root.join(sub);
        if !base.is_dir() {
            continue;
        }
        for project in super::entries(&base) {
            let chats = project.join("chats");
            if !chats.is_dir() {
                continue;
            }
            for path in super::entries(&chats) {
                if path.extension().is_some_and(|e| e == "jsonl")
                    && path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(is_session_id)
                {
                    logs.push(path);
                }
            }
        }
    }
    known.sessions(&logs, slice::from_ref, &[], all, |path| session(path))
}

fn is_session_id(id: &str) -> bool {
    (32..=36).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn session(path: &Path) -> Option<Session> {
    let file_id = path.file_stem()?.to_str()?;
    let mut lines = Lines::open(path).ok()?;
    let mut session_id = None;
    let mut cwd = None;
    let mut branch = None;
    let mut first_prompt = None;
    let mut title = None;
    let mut hidden = false;
    for _ in 0..HEAD_LINES {
        let Some(line) = lines.next_line() else {
            break;
        };
        let Some(row) = super::parse(line) else {
            continue;
        };
        if session_id.is_none() {
            session_id = row["sessionId"].as_str().map(str::to_owned);
            cwd = row["cwd"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            branch = row["gitBranch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if row["type"] == "system" {
            match row["subtype"].as_str() {
                Some("session_source") => {
                    if matches!(
                        row["systemPayload"]["sourceType"].as_str(),
                        Some("agent" | "subagent" | "background_agent")
                    ) {
                        hidden = true;
                    }
                }
                Some("custom_title") => {
                    if let Some(t) = row["systemPayload"]["customTitle"]
                        .as_str()
                        .and_then(super::title)
                    {
                        title = Some(t);
                    }
                }
                _ => {}
            }
        }
        if first_prompt.is_none() {
            first_prompt = prompt(&row);
        }
    }
    if hidden || session_id.as_deref() != Some(file_id) {
        return None;
    }
    let cwd = cwd?;
    for row in super::tail(path)
        .split(|&b| b == b'\n')
        .filter_map(super::parse)
    {
        if row["type"] == "system"
            && row["subtype"] == "custom_title"
            && let Some(t) = row["systemPayload"]["customTitle"]
                .as_str()
                .and_then(super::title)
        {
            title = Some(t);
        }
    }
    let title = title.or_else(|| first_prompt.as_deref().and_then(super::title))?;
    Some(Session {
        agent: Agent::Qwen,
        id: file_id.to_owned(),
        title,
        cwd,
        branch,
        updated: super::modified(path),
        logs: vec![Log {
            path: path.to_owned(),
            until: None,
        }],
    })
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    let mut title = None;
    for log in &session.logs {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            if !super::contains(line, r#""user""#) && !super::contains(line, r#""custom_title""#) {
                continue;
            }
            let Some(row) = super::parse(line) else {
                continue;
            };
            if row["type"] == "system"
                && row["subtype"] == "custom_title"
                && let Some(t) = row["systemPayload"]["customTitle"]
                    .as_str()
                    .and_then(super::title)
            {
                title = Some(t);
            }
            prompts.extend(prompt(&row));
        }
    }
    Details {
        prompts,
        title,
        ..Details::default()
    }
}

fn prompt(row: &Value) -> Option<String> {
    if row["type"] != "user" || !row["subtype"].is_null() {
        return None;
    }
    let text = row["systemPayload"]["displayText"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            let parts = row["message"]["parts"].as_array()?;
            parts
                .iter()
                .find_map(|p| p["text"].as_str().map(str::to_owned))
        })?;
    let trimmed = text.trim();
    if trimmed.starts_with("<environment_context>") || trimmed.starts_with("<system-reminder>") {
        return None;
    }
    super::clean(trimmed)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::sources::{TempDir, list_once};

    #[test]
    fn lists_loads_and_hides_subagents() {
        let dir = TempDir::new("qwen-src");
        let chats = dir.0.join("projects/p1/chats");
        fs::create_dir_all(&chats).unwrap();
        let main_id = "019d1234-1234-7234-8234-123456789abc";
        let sub_id = "019d1234-1234-7234-8234-123456789abd";
        fs::write(
            chats.join(format!("{main_id}.jsonl")),
            format!(
                concat!(
                    r#"{{"sessionId":"{id}","type":"user","cwd":"/work/qwen","gitBranch":"feat/q","message":{{"role":"user","parts":[{{"text":"Build scanner"}}]}}}}"#,
                    "\n",
                    r#"{{"sessionId":"{id}","type":"system","subtype":"custom_title","systemPayload":{{"customTitle":"Qwen Custom"}}}}"#,
                    "\n",
                    r#"{{"sessionId":"{id}","type":"user","cwd":"/work/qwen","systemPayload":{{"displayText":"Follow up"}}}}"#,
                    "\n"
                ),
                id = main_id
            ),
        )
        .unwrap();
        fs::write(
            chats.join(format!("{sub_id}.jsonl")),
            format!(
                concat!(
                    r#"{{"sessionId":"{id}","type":"system","subtype":"session_source","cwd":"/work/qwen","systemPayload":{{"sourceType":"subagent"}}}}"#,
                    "\n",
                    r#"{{"sessionId":"{id}","type":"user","cwd":"/work/qwen","message":{{"parts":[{{"text":"child task"}}]}}}}"#,
                    "\n"
                ),
                id = sub_id
            ),
        )
        .unwrap();
        let sessions = list_once(list, &dir.0);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, main_id);
        assert_eq!(sessions[0].title, "Qwen Custom");
        assert_eq!(sessions[0].branch.as_deref(), Some("feat/q"));
        assert_eq!(load(&sessions[0]).prompts, ["Build scanner", "Follow up"]);
    }

    #[test]
    fn missing_qwen_dir_is_empty() {
        let dir = TempDir::new("qwen-missing");
        assert!(list_once(list, &dir.0.join(".qwen")).is_empty());
    }
}
