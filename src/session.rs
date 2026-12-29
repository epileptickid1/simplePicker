//! One session model for all agents.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Agent {
    Claude,
    Codex,
    Agy,
    Kimi,
    Copilot,
    OpenCode,
    Cursor,
    Qwen,
    Cline,
    Goose,
    Kilo,
    Crush,
    Kiro,
    Pi,
    Omp,
    Grok,
    Droid,
    Vibe,
    Hermes,
}

impl Agent {
    pub const ALL: [Self; 19] = [
        Agent::Claude,
        Agent::Codex,
        Agent::Agy,
        Agent::Kimi,
        Agent::Copilot,
        Agent::OpenCode,
        Agent::Cursor,
        Agent::Qwen,
        Agent::Cline,
        Agent::Goose,
        Agent::Kilo,
        Agent::Crush,
        Agent::Kiro,
        Agent::Pi,
        Agent::Omp,
        Agent::Grok,
        Agent::Droid,
        Agent::Vibe,
        Agent::Hermes,
    ];

    /// Short display name (at most 8 chars so list column alignment holds).
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
            Agent::Kimi => "kimi",
            Agent::Copilot => "copilot",
            Agent::OpenCode => "opencode",
            Agent::Cursor => "cursor",
            Agent::Qwen => "qwen",
            Agent::Cline => "cline",
            Agent::Goose => "goose",
            Agent::Kilo => "kilo",
            Agent::Crush => "crush",
            Agent::Kiro => "kiro",
            Agent::Pi => "pi",
            Agent::Omp => "omp",
            Agent::Grok => "grok",
            Agent::Droid => "droid",
            Agent::Vibe => "vibe",
            Agent::Hermes => "hermes",
        }
    }

    /// Executable name searched in `PATH`.
    pub fn program(self) -> &'static str {
        match self {
            Agent::Cursor => "cursor-agent",
            Agent::Kiro => "kiro-cli",
            _ => self.name(),
        }
    }
}

/// What the agent says about a session, the most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    NeedsYou,
    Working,
    Ready,
    Inactive,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::NeedsYou => "needs you",
            Status::Working => "working",
            Status::Ready => "ready",
            Status::Inactive => "inactive",
        }
    }
}

/// What the list shows. Built without reading whole logs.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub agent: Agent,
    pub id: String,
    pub title: String,
    /// Empty when the agent did not record a folder.
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub updated: SystemTime,
    /// Files with the history, oldest first. OpenCode has one database for all sessions.
    pub logs: Vec<Log>,
}

impl Session {
    /// Corrects what the quick list could not see.
    pub fn refine(&mut self, details: &Details) {
        if let Some(title) = &details.title {
            self.title.clone_from(title);
        }
        if let Some(cwd) = &details.cwd {
            self.cwd.clone_from(cwd);
        }
        if let Some(updated) = details.updated {
            self.updated = updated;
        }
    }
}

/// A log file or its beginning: a reverted Codex session continues an older file from the middle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    pub path: PathBuf,
    /// First record that no longer belongs to the session.
    pub until: Option<u64>,
}

/// What only a full read of the logs gives.
#[derive(Debug, Default)]
pub struct Details {
    /// Your messages, oldest first.
    pub prompts: Vec<String>,
    // Set only if the log says so. The quick list misses a title far from both ends of a log
    // and the last records of a packed one.
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub updated: Option<SystemTime>,
}

/// A folder in a form that can be compared: Windows does not distinguish letter case and slashes
/// in paths.
pub fn comparable(folder: &Path) -> String {
    let folder = folder.to_string_lossy();
    match cfg!(windows) {
        true => folder
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase(),
        false => match folder.trim_end_matches('/') {
            // The one above all others, not the one that is unknown.
            "" if !folder.is_empty() => "/".to_owned(),
            folder => folder.to_owned(),
        },
    }
}
