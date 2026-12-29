//! pi (`pi`) and Oh My Pi (`omp`): JSONL session logs under `<sessions_dir>/**/*.jsonl`.
//! Oh My Pi stores nested subagent logs below each top-level session, so it limits depth to 2.

use std::path::{Path, PathBuf};
use std::slice;

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(
    root: &Path,
    known: &mut Known,
    all: bool,
    agent: Agent,
    max_depth: Option<usize>,
) -> Vec<Found> {
    let mut logs = Vec::new();
    collect(root, 0, max_depth, &mut logs);
    known.sessions(&logs, slice::from_ref, &[], all, |path| {
        session(path, agent)
    })
}

fn collect(dir: &Path, depth: usize, max_depth: Option<usize>, out: &mut Vec<PathBuf>) {
    if max_depth.is_some_and(|max| depth >= max) {
        return;
    }
    for path in super::entries(dir) {
        if path.is_dir() {
            collect(&path, depth + 1, max_depth, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

fn session(path: &Path, agent: Agent) -> Option<Session> {
    let mut lines = Lines::open(path).ok()?;
    let mut id = None;
    let mut cwd = None;
    let mut header_ts = None;
    let mut title = None;
    let mut first_prompt = None;
    for _ in 0..HEAD_LINES {
        let Some(line) = lines.next_line() else {
            break;
        };
        let Some(row) = super::parse(line) else {
            continue;
        };
        match row["type"].as_str() {
            Some("session") if id.is_none() => {
                id = row["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                cwd = row["cwd"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                header_ts = row["timestamp"].as_str().and_then(super::parse_iso_time);
            }
            Some("title") => {
                if let Some(t) = row["title"].as_str().and_then(super::title) {
                    title = Some(t);
                }
            }
            Some("message") if first_prompt.is_none() => {
                first_prompt = prompt(&row);
            }
            _ => {}
        }
        if id.is_some() && cwd.is_some() && (title.is_some() || first_prompt.is_some()) {
            break;
        }
    }
    let id = id?;
    let cwd = cwd?;
    let title = title
        .or_else(|| first_prompt.as_deref().and_then(super::title))
        .unwrap_or_else(|| id.clone());
    let updated = header_ts.max(Some(super::modified(path)))?;
    Some(Session {
        agent,
        id,
        title,
        cwd,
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
    let mut title = None;
    for log in &session.logs {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            if !super::contains(line, r#""user""#) && !super::contains(line, r#""title""#) {
                continue;
            }
            let Some(row) = super::parse(line) else {
                continue;
            };
            match row["type"].as_str() {
                Some("title") => {
                    if let Some(t) = row["title"].as_str().and_then(super::title) {
                        title = Some(t);
                    }
                }
                Some("message") => prompts.extend(prompt(&row)),
                _ => {}
            }
        }
    }
    Details {
        prompts,
        title,
        ..Details::default()
    }
}

fn prompt(row: &Value) -> Option<String> {
    if row["type"] != "message" || row["message"]["role"] != "user" {
        return None;
    }
    let mut parts = Vec::new();
    collect_text(&row["message"]["content"], &mut parts);
    let text = parts.join("\n");
    let trimmed = text.trim();
    if trimmed.starts_with("<system-reminder>") || trimmed == "[Request interrupted by user]" {
        return None;
    }
    super::clean(trimmed)
}

fn collect_text<'a>(content: &'a Value, out: &mut Vec<&'a str>) {
    match content {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|i| collect_text(i, out)),
        Value::Object(map) => {
            if let Some(Value::String(s)) = map.get("text") {
                out.push(s);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn pi_walks_recursively_and_omp_stops_at_depth_two() {
        let dir = TempDir::new("pi-omp-src");
        let top = dir.0.join("-tmp-proj");
        let nested = top.join("session");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            top.join("s1.jsonl"),
            concat!(
                r#"{"type":"title","title":"Main Title"}"#,
                "\n",
                r#"{"type":"session","id":"s1","timestamp":"2026-07-27T10:00:00Z","cwd":"/tmp/proj"}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"Ask one"}]}}"#,
                "\n",
                r#"{"type":"message","message":{"role":"bashExecution","content":[{"type":"text","text":"ls"}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            nested.join("sub.jsonl"),
            r#"{"type":"session","id":"sub","timestamp":"2026-07-27T10:01:00Z","cwd":"/tmp/proj"}"#,
        )
        .unwrap();

        let pi = list(&dir.0, &mut Known::default(), true, Agent::Pi, None);
        assert_eq!(pi.len(), 2);
        let omp = list(&dir.0, &mut Known::default(), true, Agent::Omp, Some(2));
        assert_eq!(omp.len(), 1);
        assert_eq!(omp[0].session.id, "s1");
        assert_eq!(omp[0].session.title, "Main Title");
        assert_eq!(load(&omp[0].session).prompts, ["Ask one"]);
    }

    #[test]
    fn missing_pi_dir_is_empty() {
        let dir = TempDir::new("pi-missing");
        assert!(
            list(
                &dir.0.join("none"),
                &mut Known::default(),
                true,
                Agent::Pi,
                None
            )
            .is_empty()
        );
    }
}
