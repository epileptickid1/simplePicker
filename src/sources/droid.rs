//! Factory Droid (`droid`): `<sessions_dir>/<cwd>/<id>.jsonl` or legacy `<sessions_dir>/<id>.jsonl`.

use std::path::{Path, PathBuf};
use std::slice;

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let mut logs = Vec::new();
    for entry in super::entries(root) {
        if entry.is_file() && entry.extension().is_some_and(|e| e == "jsonl") {
            logs.push(entry);
        } else if entry.is_dir() {
            for file in super::entries(&entry) {
                if file.is_file() && file.extension().is_some_and(|e| e == "jsonl") {
                    logs.push(file);
                }
            }
        }
    }
    known.sessions(&logs, slice::from_ref, &[], all, |path| session(path))
}

fn session(path: &Path) -> Option<Session> {
    let mut lines = Lines::open(path).ok()?;
    let mut header = None;
    let mut first_prompt = None;
    let mut newest = None;
    for _ in 0..HEAD_LINES {
        let Some(line) = lines.next_line() else {
            break;
        };
        let Some(row) = super::parse(line) else {
            continue;
        };
        match row["type"].as_str() {
            Some("session_start") if header.is_none() => header = Some(row),
            Some("message") => {
                newest = newest.max(row["timestamp"].as_str().and_then(super::parse_iso_time));
                if first_prompt.is_none() {
                    first_prompt = prompt(&row);
                }
            }
            _ => {}
        }
    }
    let header = header?;
    if header["callingSessionId"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return None;
    }
    let id = header["id"].as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let cwd = header["lastCwd"]
        .as_str()
        .or_else(|| header["cwd"].as_str())
        .map(str::trim)
        .unwrap_or_default();
    let title = header["title"]
        .as_str()
        .and_then(super::title)
        .or_else(|| first_prompt.as_deref().and_then(super::title))
        .unwrap_or_else(|| id.to_owned());
    let mut tail_ts = None;
    for row in super::tail(path)
        .split(|&b| b == b'\n')
        .filter_map(super::parse)
    {
        if row["type"] == "message" {
            tail_ts = tail_ts.max(row["timestamp"].as_str().and_then(super::parse_iso_time));
        }
    }
    let updated = tail_ts.max(newest).unwrap_or_else(|| super::modified(path));
    Some(Session {
        agent: Agent::Droid,
        id: id.to_owned(),
        title,
        cwd: PathBuf::from(cwd),
        branch: None,
        updated,
        logs: vec![Log {
            path: path.to_owned(),
            until: None,
        }],
    })
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    for log in &session.logs {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            if !super::contains(line, r#""user""#) {
                continue;
            }
            if let Some(row) = super::parse(line) {
                prompts.extend(prompt(&row));
            }
        }
    }
    Details {
        prompts,
        ..Details::default()
    }
}

pub fn files(session: &Session) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for log in &session.logs {
        out.push(log.path.clone());
        if let Some(stem) = log.path.file_stem().and_then(|s| s.to_str()) {
            out.push(log.path.with_file_name(format!("{stem}.settings.json")));
        }
    }
    out
}

fn prompt(row: &Value) -> Option<String> {
    if row["type"] != "message" || row["message"]["role"] != "user" {
        return None;
    }
    let text = match &row["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    super::clean(&text)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::sources::{TempDir, list_once};

    #[test]
    fn lists_nested_and_flat_and_hides_subagents() {
        let dir = TempDir::new("droid-src");
        let nested = dir.0.join("-work-app");
        fs::create_dir_all(&nested).unwrap();
        let main = nested.join("d1.jsonl");
        fs::write(
            &main,
            concat!(
                r#"{"type":"session_start","id":"d1","title":"Speed CI","cwd":"/work","lastCwd":"/work/ci"}"#,
                "\n",
                r#"{"type":"message","timestamp":"2026-12-18T09:00:00Z","message":{"role":"user","content":[{"type":"text","text":"make faster"}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(nested.join("d1.settings.json"), "{}").unwrap();
        fs::write(
            dir.0.join("sub.jsonl"),
            r#"{"type":"session_start","id":"sub","cwd":"/work","callingSessionId":"d1"}"#,
        )
        .unwrap();
        let sessions = list_once(list, &dir.0);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Speed CI");
        assert_eq!(sessions[0].cwd, Path::new("/work/ci"));
        assert_eq!(load(&sessions[0]).prompts, ["make faster"]);
        assert_eq!(files(&sessions[0]).len(), 2);
    }

    #[test]
    fn missing_droid_dir_is_empty() {
        let dir = TempDir::new("droid-missing");
        assert!(list_once(list, &dir.0.join("sessions")).is_empty());
    }
}
