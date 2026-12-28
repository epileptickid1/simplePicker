//! Everything that Linux does in its own way. `windows` has the same names.

pub mod bell;
pub mod console;
mod keys;
mod memory;
pub mod process;
pub mod stage;
pub mod trash;

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{env, ptr};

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

/// <https://specifications.freedesktop.org/basedir-spec/latest/>
fn folder(variable: &str, default: &str) -> Option<PathBuf> {
    let folder = env::var_os(variable).map(PathBuf::from);
    let folder = match folder.filter(|dir| dir.is_absolute()) {
        Some(dir) => dir,
        None => env::home_dir()?.join(default),
    };
    Some(folder.join("simplePicker"))
}

/// This is always the program that runs, also when another one has taken its place.
const THIS_PROGRAM: &str = "/proc/self/exe";

/// The file of this program.
pub fn this_program() -> Option<PathBuf> {
    let file = fs::read_link(THIS_PROGRAM).ok()?;
    let program = if file.exists() {
        &*file
    } else {
        Path::new(THIS_PROGRAM)
    };
    Some(program.to_owned())
}

/// Where simplePicker is installed. After an update there is another version.
pub fn installed() -> Option<PathBuf> {
    let file = fs::read_link(THIS_PROGRAM).ok()?;
    let gone = file.as_os_str().as_bytes().strip_suffix(b" (deleted)");
    let gone = gone.filter(|_| !file.exists()).map(OsStr::from_bytes);
    Some(gone.map_or(file.clone(), PathBuf::from))
}

/// A program that can download something. Only very small systems have none of them.
pub fn downloader() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    find("curl", &path).or_else(|| find("wget", &path))
}

/// Allows to start a new program, and makes sure that it is on the disk, even if the power goes out.
pub fn prepare(program: &Path) -> io::Result<()> {
    fs::set_permissions(program, PermissionsExt::from_mode(0o755))?;
    File::open(program)?.sync_all()
}

/// Puts a new program in the place of one that may be running. That one goes on without a name.
pub fn replace(installed: &Path, new: &Path, _old: &Path) -> io::Result<()> {
    fs::rename(new, installed)?;
    // The new one is in its place anyway, this is only about a power cut.
    let folder = installed.parent().map(File::open);
    folder.map_or(Ok(()), |folder| folder?.sync_all())
}

/// Prepares a holder to be started: it does not belong to this terminal and stays when that is
/// closed.
pub fn detach(command: &mut Command, folder: &Path) {
    // Some programs believe this more than the system.
    command.env("PWD", folder).arg0("spick");
    // SAFETY: the function only makes one call that is allowed there.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// The standard input and output of a holder, without the buffers that they usually have.
pub fn pipes() -> io::Result<(File, File)> {
    let orders = io::stdin().as_fd().try_clone_to_owned()?;
    let news = io::stdout().as_fd().try_clone_to_owned()?;
    Ok((orders.into(), news.into()))
}

/// Waits until there is something to read or the time is up. Tells which of the files have
/// something, or are closed on the other side. A signal ends the wait too.
fn wait_for<const N: usize>(files: [RawFd; N], limit: Duration) -> io::Result<[bool; N]> {
    let mut files = files.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let limit = libc::timespec {
        tv_sec: limit.as_secs().min(i32::MAX as u64) as _,
        tv_nsec: limit.subsec_nanos().into(),
    };
    // SAFETY: there are as many files as it is told, and the last pointer may be null.
    let result = unsafe { libc::ppoll(files.as_mut_ptr(), N as _, &limit, ptr::null()) };
    match check(result) {
        Err(e) if e.kind() != ErrorKind::Interrupted => Err(e),
        // After a signal nothing is written there.
        Err(_) => Ok([false; N]),
        Ok(_) => Ok(files.map(|file| file.revents != 0)),
    }
}

/// The result of a call. All of them give the same number for an error.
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

    /// Writes a file that can be started. Another program does it: while this one has it open for
    /// writing, another test may start something, and that has it open for a moment too. Then
    /// Linux would refuse to start the file.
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
        // The same folder, but from here.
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
        // The variables of this process belong to all tests, so only what is there is checked.
        let folder = folder("SPICK_NO_SUCH_VARIABLE", ".config").unwrap();
        assert!(folder.is_absolute() && folder.ends_with(".config/simplePicker"));
    }
}
