//! Mistral Vibe (`vibe`, 3.x): `<save_dir>/unified/<id>/meta.json`.

use std::fs;
use std::path::{Path, PathBuf};
use std::slice;

use serde_json::Value;

use super::memory::{Found, Known};
use crate::session::{Agent, Details, Log, Session};

const MAX_META_BYTES: u64 = 1024 * 1024;

pub fn list(save_dir: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let mut files = Vec::new();
    for dir in super::entries(&save_dir.join("unified")) {
        let meta = dir.join("meta.json");
        if dir.is_dir() && meta.is_file() {
            files.push(meta);
        }
    }
    known.sessions(&files, slice::from_ref, &[], all, |path| session(path))
}

fn session(path: &Path) -> Option<Session> {
    if fs::metadata(path).ok()?.len() > MAX_META_BYTES {
        return None;
    }
    let meta: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let folder = path.parent()?.file_name()?.to_str()?;
    let id = meta["session_id"].as_str()?.trim();
    if id.is_empty() || id != folder {
        return None;
    }
    if meta["import_provenance"].is_object()
        || meta["parent_session_id"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || !meta["archived_at"].is_null()
    {
        return None;
    }
    let cwd = meta["environment"]["working_directory"]
        .as_str()
        .or_else(|| meta["origin_directory"].as_str())
        .map(str::trim)
        .unwrap_or_default();
    let title = meta["title"]
        .as_str()
        .and_then(super::title)
        .or_else(|| meta["first_prompt_preview"].as_str().and_then(super::title))
        .unwrap_or_else(|| id.to_owned());
    let updated = meta["end_time"]
        .as_str()
        .and_then(super::parse_iso_time)
        .or_else(|| meta["start_time"].as_str().and_then(super::parse_iso_time))
        .unwrap_or_else(|| super::modified(path));
    Some(Session {
        agent: Agent::Vibe,
        id: id.to_owned(),
        title,
        cwd: PathBuf::from(cwd),
        branch: meta["git_branch"]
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

pub fn load(session: &Session) -> Details {
    let mut prompts = Vec::new();
    if let Some(path) = session.logs.first().map(|l| &l.path)
        && let Ok(bytes) = fs::read(path)
        && let Ok(meta) = serde_json::from_slice::<Value>(&bytes)
    {
        prompts.extend(meta["first_prompt_preview"].as_str().and_then(super::clean));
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
    fn lists_unified_sessions_and_skips_subagents_archives_and_imports() {
        let dir = TempDir::new("vibe-src");
        let make = |folder: &str, body: &str| {
            let p = dir.0.join("unified").join(folder);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("meta.json"), body).unwrap();
        };
        make(
            "v1",
            r#"{"session_id":"v1","parent_session_id":null,"start_time":"2026-12-18T09:00:00Z","end_time":"2026-12-18T09:12:44Z","environment":{"working_directory":"/work/v"},"title":"Vibe Fix","first_prompt_preview":"fix flake","git_branch":"main","archived_at":null}"#,
        );
        make(
            "child",
            r#"{"session_id":"child","parent_session_id":"v1","archived_at":null}"#,
        );
        make(
            "arch",
            r#"{"session_id":"arch","archived_at":"2026-12-18T10:00:00Z"}"#,
        );
        make(
            "imp",
            r#"{"session_id":"imp","import_provenance":{"source":{"kind":"claude"}}}"#,
        );
        let sessions = list_once(list, &dir.0);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "Vibe Fix");
        assert_eq!(sessions[0].branch.as_deref(), Some("main"));
        assert_eq!(load(&sessions[0]).prompts, ["fix flake"]);
    }

    #[test]
    fn missing_vibe_dir_is_empty() {
        let dir = TempDir::new("vibe-missing");
        assert!(list_once(list, &dir.0.join("session")).is_empty());
    }
}
