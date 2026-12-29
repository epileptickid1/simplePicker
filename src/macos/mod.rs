//! Everything that macOS does in its own way. `linux` and `windows` have the same names.

pub mod bell;
pub mod console;
#[path = "../linux/keys.rs"]
mod keys;
mod memory;
pub mod process;
#[path = "../linux/stage.rs"]
pub mod stage;
pub mod trash;

use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, RawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{mem, ptr};

pub use std::os::fd::OwnedFd as Handle;

/// Looks for a program like a terminal does, but never in the current folder.
pub fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
    let is_program = |file: &PathBuf| {
        let about = file.metadata();
        about.is_ok_and(|about| about.is_file() && about.mode() & 0o111 != 0)
    };
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(is_program)
}

/// Where simplePicker keeps what you have chosen.
pub fn settings() -> Option<PathBuf> {
    folder("XDG_CONFIG_HOME", ".config")
}

/// Where simplePicker keeps what it can make again.
pub fn cache() -> Option<PathBuf> {
    folder("XDG_CACHE_HOME", ".cache")
}

fn folder(variable: &str, default: &str) -> Option<PathBuf> {
    let folder = env::var_os(variable).map(PathBuf::from);
    let folder = match folder.filter(|dir| dir.is_absolute()) {
        Some(dir) => dir,
        None => env::home_dir()?.join(default),
    };
    Some(folder.join("simplePicker"))
}

/// The file of this program.
pub fn this_program() -> Option<PathBuf> {
    env::current_exe().ok()
}

/// Where simplePicker is installed.
pub fn installed() -> Option<PathBuf> {
    env::current_exe().ok()
}

/// A program that can download something.
pub fn downloader() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    find("curl", &path).or_else(|| find("wget", &path))
}

/// Allows starting a new program and ensures it is flushed to disk.
pub fn prepare(program: &Path) -> io::Result<()> {
    fs::set_permissions(program, PermissionsExt::from_mode(0o755))?;
    File::open(program)?.sync_all()
}

/// Atomically replaces a possibly running binary.
pub fn replace(installed: &Path, new: &Path, _old: &Path) -> io::Result<()> {
    fs::rename(new, installed)?;
    let folder = installed.parent().map(File::open);
    folder.map_or(Ok(()), |folder| folder?.sync_all())
}

/// Prepares a holder to be started detached from the terminal session.
pub fn detach(command: &mut Command, folder: &Path) {
    command.env("PWD", folder).arg0("spick");
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// Unbuffered standard input and output handles of a holder.
pub fn pipes() -> io::Result<(File, File)> {
    let orders = io::stdin().as_fd().try_clone_to_owned()?;
    let news = io::stdout().as_fd().try_clone_to_owned()?;
    Ok((orders.into(), news.into()))
}

/// Sets `FD_CLOEXEC` on a file descriptor.
pub(crate) fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: valid fd, fcntl only reads/sets descriptor flags.
    unsafe {
        let flags = check(libc::fcntl(fd, libc::F_GETFD))?;
        check(libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC)).map(drop)
    }
}

/// Sets `O_NONBLOCK` on a file descriptor.
pub(crate) fn set_nonblock(fd: RawFd) -> io::Result<()> {
    // SAFETY: valid fd, fcntl only reads/sets status flags.
    unsafe {
        let flags = check(libc::fcntl(fd, libc::F_GETFL))?;
        check(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)).map(drop)
    }
}

/// Waits until any descriptor is readable/closed or `limit` elapses. `poll` cannot do it: on macOS
/// it does not support `/dev/tty` and returns at once, as if a key was pressed.
fn wait_for<const N: usize>(files: [RawFd; N], limit: Duration) -> io::Result<[bool; N]> {
    /// More seconds than that are an error for `select`.
    const LONGEST: u64 = 100_000_000;
    let mut last = 0;
    // SAFETY: a set of zeros is an empty one.
    let mut ready: libc::fd_set = unsafe { mem::zeroed() };
    for fd in files {
        if !(0..libc::FD_SETSIZE as RawFd).contains(&fd) {
            return Err(ErrorKind::InvalidInput.into());
        }
        // SAFETY: the number fits into the set.
        unsafe { libc::FD_SET(fd, &mut ready) };
        last = last.max(fd);
    }
    let mut rest = libc::timeval {
        tv_sec: limit.as_secs().min(LONGEST) as libc::time_t,
        tv_usec: limit.subsec_micros() as libc::suseconds_t,
    };
    let rest = match limit {
        Duration::MAX => ptr::null_mut(),
        _ => &raw mut rest,
    };
    let none = ptr::null_mut();
    // SAFETY: the set and the time are valid, and the other sets may be null.
    let result = unsafe { libc::select(last + 1, &mut ready, none, none, rest) };
    match check(result) {
        Err(e) if e.kind() != ErrorKind::Interrupted => Err(e),
        Err(_) => Ok([false; N]),
        // SAFETY: all numbers were put into the set above.
        Ok(_) => Ok(files.map(|fd| unsafe { libc::FD_ISSET(fd, &ready) })),
    }
}

fn check(result: i32) -> io::Result<i32> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        result => Ok(result),
    }
}

#[cfg(test)]
pub mod tests {
    use std::io::Write;
    use std::process::Stdio;

    use super::*;
    use crate::sources::{TempDir, script};

    pub fn put_program(file: &Path, content: &[u8]) {
        let mut tee = Command::new("tee");
        let tee = tee.arg(file).stdin(Stdio::piped()).stdout(Stdio::null());
        let mut tee = tee.spawn().unwrap();
        tee.stdin.take().unwrap().write_all(content).unwrap();
        assert!(tee.wait().unwrap().success());
        fs::set_permissions(file, PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn waits_as_long_as_it_is_told() {
        use std::os::fd::AsRawFd;
        use std::time::Instant;

        let (from_here, mut pipe) = io::pipe().unwrap();
        let files = [from_here.as_raw_fd()];
        let start = Instant::now();
        assert_eq!(wait_for(files, Duration::ZERO).unwrap(), [false]);
        let limit = Duration::from_millis(20);
        assert_eq!(wait_for(files, limit).unwrap(), [false]);
        assert!(start.elapsed() >= limit);
        pipe.write_all(b"x").unwrap();
        assert_eq!(wait_for(files, Duration::MAX).unwrap(), [true]);
        drop(pipe);
        assert_eq!(wait_for(files, Duration::MAX).unwrap(), [true]);
    }

    #[test]
    fn finds_programs_like_a_terminal() {
        let dir = TempDir::new("find");
        let codex = script(&dir, "codex", "");
        let other = dir.0.join("other");
        fs::create_dir_all(other.join("agy")).unwrap();
        fs::write(other.join("codex"), "not a program").unwrap();
        let depth = env::current_dir().unwrap().components().count() - 1;
        let relative = PathBuf::from("../".repeat(depth)).join(dir.0.strip_prefix("/").unwrap());
        assert!(relative.join("codex").is_file());
        let found = |name, dirs: &[&Path]| find(name, &env::join_paths(dirs).unwrap());
        assert_eq!(found("codex", &[&relative, &other, &dir.0]), Some(codex));
        assert_eq!(found("codex", &[&relative, &other]), None);
        assert_eq!(found("agy", &[&other]), None);
    }

    #[test]
    fn folders_can_be_moved() {
        let folder = folder("SPICK_NO_SUCH_VARIABLE", ".config").unwrap();
        assert!(folder.is_absolute() && folder.ends_with(".config/simplePicker"));
    }
}
