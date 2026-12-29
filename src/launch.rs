//! Knows how to open a session in its agent and how to start a new chat.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::session::{Agent, Session};
use crate::system;

/// How to start an agent.
#[derive(Debug, PartialEq)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub folder: PathBuf,
}

/// The command that resumes the session in its folder.
/// Nothing runs yet, so the picker can still show an error.
pub fn command(session: &Session) -> Result<Command, String> {
    command_in(session, &search_path())
}

/// The command that starts a new chat in a folder.
pub fn new_chat(program: &Path, folder: &Path) -> Command {
    Command {
        program: program.to_owned(),
        args: Vec::new(),
        folder: folder.to_owned(),
    }
}

/// The command that starts a new chat for `agent` in `folder`.
pub fn new_chat_for(agent: Agent, program: &Path, folder: &Path) -> Command {
    let args = match agent {
        Agent::Goose => vec!["session".into()],
        Agent::Kiro => vec!["chat".into()],
        _ => Vec::new(),
    };
    Command {
        args,
        ..new_chat(program, folder)
    }
}

/// The file of an agent, if it is installed.
pub fn program(agent: Agent) -> Option<PathBuf> {
    system::find(agent.program(), &search_path())
}

fn search_path() -> OsString {
    env::var_os("PATH").unwrap_or_default()
}

fn command_in(session: &Session, path: &OsStr) -> Result<Command, String> {
    let (agent, id) = (session.agent.name(), session.id.as_str());
    // A leading hyphen would turn the ID into an option.
    let safe = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !safe || id.is_empty() || id.starts_with('-') {
        return Err(format!("unexpected session ID: {id:?}"));
    }
    let folder = if session.cwd.as_os_str().is_empty() {
        if session.agent == Agent::Hermes {
            env::current_dir().map_err(|e| format!("cannot read current folder: {e}"))?
        } else {
            return Err(format!("{agent} did not record the folder of this session"));
        }
    } else if !session.cwd.is_dir() {
        return Err(format!("folder not found: {}", session.cwd.display()));
    } else {
        session.cwd.clone()
    };
    let program = system::find(session.agent.program(), path)
        .ok_or_else(|| format!("{agent} not found in PATH"))?;

    let args = match session.agent {
        Agent::Claude
        | Agent::Cursor
        | Agent::Qwen
        | Agent::Omp
        | Agent::Grok
        | Agent::Droid
        | Agent::Vibe
        | Agent::Hermes => vec!["--resume".into(), id.into()],
        Agent::Codex => vec!["resume".into(), id.into()],
        Agent::Agy => vec!["--conversation".into(), id.into()],
        Agent::Kimi | Agent::OpenCode | Agent::Pi => vec!["--session".into(), id.into()],
        // The value is optional, so it has to be in the same argument.
        Agent::Copilot => vec![format!("--resume={id}").into()],
        Agent::Cline => vec!["--id".into(), id.into()],
        Agent::Goose => vec![
            "session".into(),
            "--resume".into(),
            "--session-id".into(),
            id.into(),
        ],
        Agent::Kilo | Agent::Crush => vec!["-s".into(), id.into()],
        Agent::Kiro => vec!["chat".into(), "--resume-id".into(), id.into()],
    };
    Ok(Command {
        args,
        ..new_chat(&program, &folder)
    })
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::sources::{TempDir, script};

    const ID: &str = "c1a0de00-0000-4000-8000-000000000001";

    fn session(agent: Agent, id: &str, cwd: PathBuf) -> Session {
        Session {
            agent,
            id: id.to_owned(),
            title: "test".to_owned(),
            cwd,
            branch: None,
            updated: SystemTime::now(),
            logs: Vec::new(),
        }
    }

    #[test]
    fn resumes_each_agent_in_the_session_folder() {
        let dir = TempDir::new("launch");
        let kimi = format!("session_{ID}");
        for (agent, id, args, new_args) in [
            (Agent::Claude, ID, format!("--resume {ID}"), ""),
            (Agent::Codex, ID, format!("resume {ID}"), ""),
            (Agent::Agy, ID, format!("--conversation {ID}"), ""),
            (Agent::Kimi, &kimi, format!("--session {kimi}"), ""),
            (Agent::Copilot, ID, format!("--resume={ID}"), ""),
            (
                Agent::OpenCode,
                "ses_1aB",
                "--session ses_1aB".to_owned(),
                "",
            ),
            (Agent::Cursor, ID, format!("--resume {ID}"), ""),
            (Agent::Qwen, ID, format!("--resume {ID}"), ""),
            (Agent::Cline, "1797_abc", "--id 1797_abc".to_owned(), ""),
            (
                Agent::Goose,
                "20261218_1",
                "session --resume --session-id 20261218_1".to_owned(),
                "session",
            ),
            (Agent::Kilo, "ses_k1", "-s ses_k1".to_owned(), ""),
            (Agent::Crush, "crush_1", "-s crush_1".to_owned(), ""),
            (
                Agent::Kiro,
                "kiro_1",
                "chat --resume-id kiro_1".to_owned(),
                "chat",
            ),
            (Agent::Pi, "pi_1", "--session pi_1".to_owned(), ""),
            (Agent::Omp, "omp_1", "--resume omp_1".to_owned(), ""),
            (Agent::Grok, "grok_1", "--resume grok_1".to_owned(), ""),
            (Agent::Droid, "droid_1", "--resume droid_1".to_owned(), ""),
            (Agent::Vibe, "vibe_1", "--resume vibe_1".to_owned(), ""),
            (
                Agent::Hermes,
                "20261218_120000_ab",
                "--resume 20261218_120000_ab".to_owned(),
                "",
            ),
        ] {
            let program = script(&dir, agent.program(), "");
            let session = session(agent, id, dir.0.clone());
            let expected = Command {
                program: program.clone(),
                args: args.split(' ').map(OsString::from).collect(),
                folder: dir.0.clone(),
            };
            let command = command_in(&session, dir.0.as_os_str());
            assert_eq!(command, Ok(expected));
            let expected_new: Vec<OsString> = if new_args.is_empty() {
                Vec::new()
            } else {
                new_args.split(' ').map(OsString::from).collect()
            };
            assert_eq!(new_chat_for(agent, &program, &dir.0).args, expected_new);
        }
        // Hermes is cwd-independent and falls back to the current directory when cwd is empty.
        let hermes_prog = script(&dir, "hermes", "");
        let hermes_session = session(Agent::Hermes, "20261218_120000_ab", PathBuf::new());
        let cmd = command_in(&hermes_session, dir.0.as_os_str()).unwrap();
        assert_eq!(cmd.program, hermes_prog);
        assert_eq!(cmd.folder, env::current_dir().unwrap());
        assert_eq!(cmd.args, ["--resume", "20261218_120000_ab"]);
    }

    #[test]
    fn refuses_what_cannot_be_resumed() {
        let dir = TempDir::new("launch-refuse");
        script(&dir, "claude", "");
        let error = |session: &Session| {
            command_in(session, dir.0.as_os_str())
                .unwrap_err()
                .split(':')
                .next()
                .unwrap()
                .to_owned()
        };
        for id in ["", "-c", "--help", "a b", "a&calc", "a\"b", "..\\x", "ід"] {
            let session = session(Agent::Claude, id, dir.0.clone());
            assert_eq!(error(&session), "unexpected session ID", "{id}");
        }
        let gone = session(Agent::Claude, ID, dir.0.join("gone"));
        assert_eq!(error(&gone), "folder not found");
        let unknown = session(Agent::Claude, ID, PathBuf::new());
        assert_eq!(
            error(&unknown),
            "claude did not record the folder of this session"
        );
        let missing = session(Agent::Codex, ID, dir.0.clone());
        assert_eq!(error(&missing), "codex not found in PATH");
    }
}
