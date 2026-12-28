//! Everything that Windows does in its own way. `linux` has the same names.

pub mod bell;
pub mod console;
pub mod process;
pub mod stage;
pub mod trash;

use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::windows::io::AsHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use std::os::windows::io::OwnedHandle as Handle;

use crate::update::{self, Version};

/// File types that can be started directly.
const PROGRAMS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// Looks for a program like a terminal does, but never in the current folder.
pub fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
    let extensions = env::var("PATHEXT").unwrap_or_else(|_| PROGRAMS.join(";"));
    find_as(name, path, &extensions)
}

/// A file without an extension is skipped: npm puts a Unix script next to `codex.cmd`.
fn find_as(name: &str, path: &OsStr, extensions: &str) -> Option<PathBuf> {
    let extensions: Vec<_> = extensions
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

/// Where simplePicker keeps what you have chosen.
pub fn settings() -> Option<PathBuf> {
    folder("APPDATA", "Roaming")
}

/// Where simplePicker keeps what it can make again.
pub fn cache() -> Option<PathBuf> {
    folder("LOCALAPPDATA", "Local")
}

fn folder(variable: &str, default: &str) -> Option<PathBuf> {
    let folder = match env::var_os(variable) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => env::home_dir()?.join("AppData").join(default),
    };
    Some(folder.join("simplePicker"))
}

/// Prepares a holder to be started: it has no window and stays when this one is closed.
pub fn detach(command: &mut Command, _folder: &Path) {
    const DETACHED_PROCESS: u32 = 8;
    if let Some(session) = console::session() {
        command.env(console::SESSION, session);
    }
    // Windows Terminal shows all colors, but does not say so.
    command
        .env("COLORTERM", "truecolor")
        .creation_flags(DETACHED_PROCESS);
}

/// The standard input and output of a holder, without the buffers that they usually have.
pub fn pipes() -> io::Result<(File, File)> {
    let (orders, news) = (io::stdin(), io::stdout());
    // Otherwise the console would get them too and keep them open after the holder has ended.
    console::inherit(&orders, false)?;
    console::inherit(&news, false)?;
    let orders = orders.as_handle().try_clone_to_owned()?;
    let news = news.as_handle().try_clone_to_owned()?;
    Ok((orders.into(), news.into()))
}

/// The file of this program. It may have got another name since it was started, for example after an
/// update.
pub fn this_program() -> Option<PathBuf> {
    let program = console::this_program()?;
    let old = update::beside(&program, &update::old_name(Version::own()));
    Some(if old.exists() { old } else { program })
}

/// Where simplePicker is installed. After an update there is another version.
pub fn installed() -> Option<PathBuf> {
    env::current_exe().ok()
}

/// A program that can download something. It is a part of Windows.
pub fn downloader() -> Option<PathBuf> {
    let windows = env::var_os("SystemRoot").map(PathBuf::from)?;
    Some(windows.join("System32").join("curl.exe"))
}

/// Makes sure that a new program is on the disk, even if the power goes out.
pub fn prepare(program: &Path) -> io::Result<()> {
    File::options().write(true).open(program)?.sync_all()
}

/// Puts a new program in the place of one that may be running. That one gets the name `old`.
pub fn replace(installed: &Path, new: &Path, old: &Path) -> io::Result<()> {
    let _ = fs::remove_file(old);
    // Windows does not remove a program that runs, but it may lose one of two names. So there is
    // always one that works, whenever the power goes out.
    if fs::hard_link(installed, old).is_ok() {
        if fs::rename(new, installed).is_ok() {
            return Ok(());
        }
        fs::remove_file(old)?;
    }
    // This disk has no second names, for example a USB stick.
    fs::rename(installed, old)?;
    fs::rename(new, installed).inspect_err(|_| drop(fs::rename(old, installed)))
}

/// Neither Ctrl+C nor Ctrl+Break ends this program: in the picker the first is a key, and in
/// a chat it belongs to the agent. A handler is used and not the "ignore Ctrl+C" flag of the
/// process, because the agent would inherit the flag.
pub fn ignore_ctrl_c() {
    unsafe extern "system" fn handler(event: u32) -> i32 {
        // Ctrl+C is 0, Ctrl+Break is 1. Closing the window still ends the picker.
        i32::from(event <= 1)
    }
    // SAFETY: the handler only reads its argument and exists as long as the program does.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::sources::TempDir;

    /// Writes a file that can be started.
    pub fn put_program(file: &Path, content: &[u8]) {
        fs::write(file, content).unwrap();
    }

    #[test]
    fn finds_programs_like_a_terminal() {
        let dir = TempDir::new("find");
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
        let found = |name| find_as(name, &path, ".COM;.EXE;.BAT;.CMD;.VBS;.JS");
        assert_eq!(found("codex"), Some(second.join("codex.cmd")));
        assert_eq!(found("agy"), Some(second.join("agy.exe")));
        // Only in a folder with a relative path.
        assert_eq!(found("claude"), None);
    }
}
