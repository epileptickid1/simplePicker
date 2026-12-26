//! Opens a session in its agent or starts a new chat.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::session::{Agent, Session};

/// File types that can be started directly.
const PROGRAMS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The command that resumes the session in its folder.
/// Nothing runs yet, so the picker can still show an error.
pub fn command(session: &Session) -> Result<Command, String> {
    let (path, pathext) = search_path();
    command_in(session, &path, &pathext)
}

/// The command that starts a new chat in a folder.
pub fn new_chat(program: &Path, folder: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(folder);
    // Windows Terminal shows all colors, but does not say so.
    command.env("COLORTERM", "truecolor");
    command
}

/// The file of an agent, if it is installed.
pub fn program(agent: Agent) -> Option<PathBuf> {
    let (path, pathext) = search_path();
    find(agent.name(), &path, &pathext)
}

/// `PATH` and `PATHEXT`.
fn search_path() -> (OsString, String) {
    let path = env::var_os("PATH").unwrap_or_default();
    let pathext = env::var("PATHEXT").unwrap_or_else(|_| PROGRAMS.join(";"));
    (path, pathext)
}

fn command_in(session: &Session, path: &OsStr, pathext: &str) -> Result<Command, String> {
    let (agent, id) = (session.agent.name(), session.id.as_str());
    // A leading hyphen would turn the ID into an option.
    let safe = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !safe || id.is_empty() || id.starts_with('-') {
        return Err(format!("unexpected session ID: {id:?}"));
    }
    if session.cwd.as_os_str().is_empty() {
        return Err(format!("{agent} did not record the folder of this session"));
    }
    if !session.cwd.is_dir() {
        return Err(format!("folder not found: {}", session.cwd.display()));
    }
    let program = find(agent, path, pathext).ok_or_else(|| format!("{agent} not found in PATH"))?;

    let mut command = new_chat(&program, &session.cwd);
    match session.agent {
        Agent::Claude => command.args(["--resume", id]),
        Agent::Codex => command.args(["resume", id]),
        Agent::Agy => command.args(["--conversation", id]),
        Agent::Kimi | Agent::OpenCode => command.args(["--session", id]),
        // The value is optional, so it has to be in the same argument.
        Agent::Copilot => command.arg(format!("--resume={id}")),
    };
    Ok(command)
}

/// Looks for a program like a terminal does, but never in the current folder.
/// A file without an extension is skipped: npm puts a Unix script next to `codex.cmd`.
fn find(name: &str, path: &OsStr, pathext: &str) -> Option<PathBuf> {
    let extensions: Vec<_> = pathext
        .split(';')
        .map(str::to_ascii_lowercase)
        .filter(|ext| PROGRAMS.contains(&ext.as_str()))
        .collect();
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
        })
        .find(|file| file.is_file())
}

/// Runs the agent in this terminal until it ends. An error is a message for you.
pub fn run(mut command: Command) -> Result<(), String> {
    // An agent that was killed leaves the console in its own modes: without this
    // the picker would get wrong keys afterwards.
    let consoles = [io::stdin().as_raw_handle(), io::stdout().as_raw_handle()];
    let modes = consoles.map(console_mode);
    // Whatever has been pressed until now was not meant for the agent.
    // SAFETY: a wrong handle only gives an error.
    unsafe { FlushConsoleInputBuffer(consoles[0]) };
    let result = command.status();
    for (console, mode) in consoles.into_iter().zip(modes) {
        set_console_mode(console, mode);
    }

    let name = Path::new(command.get_program()).file_stem();
    let name = name.unwrap_or_default().display();
    match result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "{name} ended with {status}. Quit to see what it has printed."
        )),
        Err(e) => Err(format!("cannot start {name}: {e}")),
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
    fn GetConsoleMode(console: RawHandle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: RawHandle, mode: u32) -> i32;
    fn FlushConsoleInputBuffer(console: RawHandle) -> i32;
}

/// `None` if the handle is not a console.
fn console_mode(console: RawHandle) -> Option<u32> {
    let mut mode = 0;
    // SAFETY: `mode` is valid for writing, a wrong handle only gives an error.
    let done = unsafe { GetConsoleMode(console, &mut mode) } != 0;
    done.then_some(mode)
}

fn set_console_mode(console: RawHandle, mode: Option<u32>) {
    if let Some(mode) = mode {
        // SAFETY: only numbers are passed, a wrong handle only gives an error.
        unsafe { SetConsoleMode(console, mode) };
    }
}

/// Neither Ctrl+C nor Ctrl+Break ends this program: in the picker the first is a key,
/// and while the agent runs they belong to it. A handler is used and not the
/// "ignore Ctrl+C" flag of the process, because the agent would inherit the flag.
pub fn ignore_ctrl_c() {
    unsafe extern "system" fn handler(event: u32) -> i32 {
        // Ctrl+C is 0, Ctrl+Break is 1. Closing the window still ends the picker.
        i32::from(event <= 1)
    }
    // SAFETY: the handler only reads its argument and exists as long as the program does.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use super::*;
    use crate::sources::TempDir;

    const ID: &str = "c1a0de00-0000-4000-8000-000000000001";
    const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.JS";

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
        let folder = dir.0.join("my project (1) & co");
        fs::create_dir(&folder).unwrap();
        // Each fake agent writes down how it was started.
        for agent in ["claude", "codex", "agy", "kimi", "copilot", "opencode"] {
            let script = "@echo off\r\n(echo %*& cd& echo %COLORTERM%)> \"%~dpn0.txt\"\r\n";
            fs::write(dir.0.join(format!("{agent}.cmd")), script).unwrap();
        }
        let kimi = format!("session_{ID}");
        for (agent, id, args) in [
            (Agent::Claude, ID, format!("--resume {ID}")),
            (Agent::Codex, ID, format!("resume {ID}")),
            (Agent::Agy, ID, format!("--conversation {ID}")),
            (Agent::Kimi, &kimi, format!("--session {kimi}")),
            (Agent::Copilot, ID, format!("--resume={ID}")),
            (Agent::OpenCode, "ses_1aB", "--session ses_1aB".to_owned()),
        ] {
            let session = session(agent, id, folder.clone());
            let command = command_in(&session, dir.0.as_os_str(), PATHEXT).unwrap();
            assert_eq!(run(command), Ok(()));
            let seen = fs::read_to_string(dir.0.join(format!("{}.txt", agent.name()))).unwrap();
            // An argument with a sign like `=` is quoted for a batch file.
            let seen = seen.replace('"', "");
            let seen: Vec<_> = seen.lines().map(str::trim_end).collect();
            assert_eq!(seen, [args.as_str(), folder.to_str().unwrap(), "truecolor"]);
        }
        // A new chat has no arguments, `echo` says so.
        let command = new_chat(&dir.0.join("codex.cmd"), &folder);
        assert_eq!(run(command), Ok(()));
        let seen = fs::read_to_string(dir.0.join("codex.txt")).unwrap();
        let seen: Vec<_> = seen.lines().map(str::trim_end).collect();
        assert_eq!(seen[1..], [folder.to_str().unwrap(), "truecolor"]);
        assert!(!seen[0].contains("resume"), "{}", seen[0]);
    }

    #[test]
    fn tells_how_the_agent_ended() {
        let dir = TempDir::new("launch-exit");
        let program = dir.0.join("codex.cmd");
        fs::write(&program, "@exit /b 7\r\n").unwrap();
        assert_eq!(
            run(Command::new(&program)).unwrap_err(),
            "codex ended with exit code: 7. Quit to see what it has printed."
        );
        fs::remove_file(&program).unwrap();
        let error = run(Command::new(dir.0.join("codex.exe"))).unwrap_err();
        assert!(error.starts_with("cannot start codex: "), "{error}");
    }

    #[test]
    fn refuses_what_cannot_be_resumed() {
        let dir = TempDir::new("launch-refuse");
        fs::write(dir.0.join("claude.exe"), "").unwrap();
        let error = |session: &Session| {
            command_in(session, dir.0.as_os_str(), PATHEXT)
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

    #[test]
    fn finds_programs_like_a_terminal() {
        let dir = TempDir::new("launch-find");
        let (first, second) = (dir.0.join("first"), dir.0.join("second"));
        for (folder, files) in [
            (&first, &["codex", "codex.ps1", "agy.js"][..]),
            (&second, &["codex.cmd", "codex", "agy.exe", "agy.cmd"][..]),
        ] {
            fs::create_dir(folder).unwrap();
            for file in files {
                fs::write(folder.join(file), "").unwrap();
            }
        }
        let path =
            env::join_paths([PathBuf::from("tests/fixtures/bin"), first, second.clone()]).unwrap();
        let found = |name| find(name, &path, PATHEXT);
        assert_eq!(found("codex"), Some(second.join("codex.cmd")));
        assert_eq!(found("agy"), Some(second.join("agy.exe")));
        // Only in a folder with a relative path.
        assert_eq!(found("claude"), None);
    }
}
