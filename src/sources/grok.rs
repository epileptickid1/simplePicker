//! Grok Build (`grok`): `sessions/<cwd>/<id>/summary.json`.

use std::fs;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::memory::{Found, Known};
use crate::session::{Agent, Details, Log, Session};

const MAX_SUMMARY_BYTES: u64 = 2 * 1024 * 1024;

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let mut files = Vec::new();
    for cwd_dir in super::entries(&root.join("sessions")) {
        if !cwd_dir.is_dir() {
            continue;
        }
        for session_dir in super::entries(&cwd_dir) {
            let summary = session_dir.join("summary.json");
            if summary.is_file() {
                files.push(summary);
            }
        }
    }
    known.sessions(&files, slice::from_ref, &[], all, |path| session(path))
}

fn session(path: &Path) -> Option<Session> {
    if fs::metadata(path).ok()?.len() > MAX_SUMMARY_BYTES {
        return None;
    }
    let summary: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let dir_id = path.parent()?.file_name()?.to_str()?.trim();
    let stored_id = summary["info"]["id"].as_str()?.trim();
    if dir_id.is_empty() || stored_id != dir_id {
        return None;
    }
    if summary["hidden"] == true
        || matches!(
            summary["session_kind"].as_str(),
            Some("subagent" | "subagent_fork")
        )
    {
        return None;
    }
    let cwd = summary["info"]["cwd"].as_str()?.trim();
    if cwd.is_empty() {
        return None;
    }
    let title = [
        summary["generated_title"].as_str(),
        summary["session_summary"].as_str(),
        summary["last_turn_summary"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find_map(super::title)
    .unwrap_or_else(|| dir_id.to_owned());
    let updated = [
        &summary["last_active_at"],
        &summary["updated_at"],
        &summary["created_at"],
    ]
    .into_iter()
    .find_map(parse_ts)
    .unwrap_or_else(|| super::modified(path));
    Some(Session {
        agent: Agent::Grok,
        id: dir_id.to_owned(),
        title,
        cwd: PathBuf::from(cwd),
        branch: summary["head_branch"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        updated,
        logs: vec![Log {
            path: path.to_owned(),
            until: None,
        }],
    })
}

fn parse_ts(value: &Value) -> Option<SystemTime> {
    match value {
        Value::String(s) => super::parse_iso_time(s),
        Value::Number(n) => {
            let raw = n.as_i64().filter(|&v| v > 0)?;
            Some(if raw < 10_000_000_000 {
                UNIX_EPOCH + Duration::from_secs(raw as u64)
            } else {
                UNIX_EPOCH + Duration::from_millis(raw as u64)
            })
        }
        _ => None,
    }
}

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    if let Some(path) = session.logs.first().map(|l| &l.path)
        && let Ok(bytes) = fs::read(path)
        && let Ok(summary) = serde_json::from_slice::<Value>(&bytes)
    {
        for key in ["last_turn_summary", "last_recap"] {
            prompts.extend(summary[key].as_str().and_then(super::clean));
        }
    }
    Details {
        prompts,
        ..Details::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::{TempDir, list_once};

    #[test]
    fn lists_grok_sessions_and_filters_hidden_and_mismatched() {
        let dir = TempDir::new("grok-src");
        let make = |id: &str, body: &str| {
            let p = dir.0.join("sessions/cwd").join(id);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("summary.json"), body).unwrap();
        };
        make(
            "g1",
            r#"{"info":{"id":"g1","cwd":"/work/grok"},"generated_title":"Fix cache","session_summary":"Old","last_active_at":"2026-08-03T04:05:06Z","head_branch":"fix/c","last_turn_summary":"Added test"}"#,
        );
        make(
            "g2",
            r#"{"info":{"id":"g2","cwd":"/work/grok"},"session_kind":"subagent"}"#,
        );
        make("g3", r#"{"info":{"id":"other","cwd":"/work/grok"}}"#);
        let sessions = list_once(list, &dir.0);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Fix cache");
        assert_eq!(sessions[0].branch.as_deref(), Some("fix/c"));
        assert_eq!(load(&sessions[0]).prompts, ["Added test"]);
    }

    #[test]
    fn missing_grok_dir_is_empty() {
        let dir = TempDir::new("grok-missing");
        assert!(list_once(list, &dir.0.join(".grok")).is_empty());
    }
}
