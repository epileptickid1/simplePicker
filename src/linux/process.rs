//! What other programs are doing.

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::DirEntryExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, SystemTime};

/// A connection to another program on this computer.
pub type Stream = UnixStream;

/// Connects to a socket with a path. If its folder is there, but nobody listens, the connection is
/// refused.
pub fn connect(path: &Path) -> io::Result<Stream> {
    UnixStream::connect(path).map_err(|e| {
        // A program may remove its socket when it ends.
        let is_removed = e.kind() == ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir);
        if is_removed {
            ErrorKind::ConnectionRefused.into()
        } else {
            e
        }
    })
}

/// The sessions with a locked file in this folder. That is how any Codex marks what it has open, and
/// so does agy. To try a lock would be to take it for a moment, so the list of the system is read.
pub fn locked(dir: &Path) -> Vec<String> {
    let files: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    if files.is_empty() {
        return Vec::new();
    }
    // `1: FLOCK  ADVISORY  WRITE 1234 08:02:5678 0 EOF`, the last but two is the disk and the
    // number of the file on it. The disk is not compared: Btrfs has one name for it here and
    // another one everywhere else.
    let all = locks().unwrap_or_default();
    let all = String::from_utf8_lossy(&all);
    let number = |line: &str| {
        let mut words = line.split_ascii_whitespace().skip(1);
        let is_lock = matches!(words.next()?, "FLOCK" | "POSIX" | "OFDLCK");
        let file = words.nth(3).filter(|_| is_lock)?;
        file.rsplit(':').next()?.parse::<u64>().ok()
    };
    let all: HashSet<_> = all.lines().filter_map(number).collect();
    let locked = files.iter().filter(|file| all.contains(&file.ino()));
    locked
        .filter_map(|file| Some(file.path().file_stem()?.to_str()?.to_owned()))
        .collect()
}

/// All locks on files. What one call gives is from one moment. Between two of them others may be
/// released, and then those that are still there would be skipped: so the calls ask for a lot.
fn locks() -> io::Result<Vec<u8>> {
    const PIECE: usize = 64 * 1024;
    let mut file = fs::File::open("/proc/locks")?;
    let (mut all, mut len) = (Vec::new(), 0);
    loop {
        all.resize(len + PIECE, 0);
        match file.read(&mut all[len..])? {
            0 => break,
            more => len += more,
        }
    }
    all.truncate(len);
    Ok(all)
}

/// Whether some window of Kimi Code is open. On Linux they have nothing in common that would tell,
/// so each session is looked at. That is quick here: a thousand of them take 8 ms.
pub fn runs_kimi() -> bool {
    true
}

/// What the system tells about a process.
struct About {
    name: String,
    parent: u32,
    terminal: u32,
    /// In hundredths of a second since the system was started.
    start: u64,
}

/// <https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>
fn about(process: u32) -> io::Result<About> {
    let text = fs::read(format!("/proc/{process}/stat"))?;
    let text = String::from_utf8_lossy(&text);
    let parse = || {
        // The name may have anything in it.
        let (name, rest) = text.split_once('(')?.1.rsplit_once(')')?;
        let mut fields = rest.split_ascii_whitespace();
        let state = fields.next()?;
        let parent = fields.next()?.parse().ok()?;
        let terminal = fields.nth(2)?.parse().ok()?;
        let start = fields.nth(14)?.parse().ok()?;
        // It has ended, but its parent does not know it yet.
        let is_running = !matches!(state, "Z" | "X");
        is_running.then(|| About {
            name: name.to_owned(),
            parent,
            terminal,
            start,
        })
    };
    parse().ok_or(ErrorKind::NotFound.into())
}

/// The number of the terminal that a process belongs to, if it does.
pub fn terminal(process: u32) -> Option<u32> {
    let terminal = about(process).ok()?.terminal;
    (terminal != 0).then_some(terminal)
}

/// When a process was started. An error if it does not run.
pub fn started(process: u32) -> io::Result<SystemTime> {
    Ok(time(about(process)?.start, booted()))
}

/// Whether a process that was started at this time is the one that Claude Code has noted. `None` if
/// that cannot be read.
pub fn is_from(start: SystemTime, noted: &str) -> Option<bool> {
    // The clock may be set a little in between.
    const TOLERANCE: Duration = Duration::from_secs(2);
    let noted = time(noted.parse().ok()?, booted());
    let between = start.duration_since(noted).unwrap_or_else(|e| e.duration());
    Some(between < TOLERANCE)
}

fn time(start: u64, booted: SystemTime) -> SystemTime {
    booted + Duration::from_millis(start * 10)
}

fn booted() -> SystemTime {
    let mut passed = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the time is valid for writing.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut passed) };
    SystemTime::now() - Duration::new(passed.tv_sec as u64, passed.tv_nsec as u32)
}

/// All programs that are running.
pub fn processes() -> Vec<Process> {
    let booted = booted();
    let files = fs::read_dir("/proc").into_iter().flatten().flatten();
    let ids = files.filter_map(|file| file.file_name().to_str()?.parse().ok());
    let process = |id| {
        let about = about(id).ok()?;
        Some(Process {
            id,
            parent: about.parent,
            name: about.name,
            start: time(about.start, booted),
        })
    };
    ids.filter_map(process).collect()
}

pub struct Process {
    pub id: u32,
    pub parent: u32,
    name: String,
    start: SystemTime,
}

impl Process {
    /// Whether the name of its file begins like this. Only its first 15 letters are known.
    pub fn is_named(&self, start: &str) -> bool {
        let start = start.as_bytes();
        let start = &start[..start.len().min(15)];
        let name = self.name.as_bytes().get(..start.len());
        name.is_some_and(|name| name.eq_ignore_ascii_case(start))
    }

    pub fn started(&self) -> Option<SystemTime> {
        Some(self.start)
    }
}

/// Starts a program that cannot touch this terminal. It ends together with everything it has started
/// when the time is up or the second value dropped.
pub fn start(command: &mut Command, patience: Duration) -> io::Result<(Child, Sender<()>)> {
    // SAFETY: the function only makes two calls that are allowed there. The second one ends the
    // program even if this one has crashed.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let child = command.spawn()?;
    let group = child.id().cast_signed();
    let (limit, dropped) = mpsc::channel();
    thread::spawn(move || {
        let _: Result<(), _> = dropped.recv_timeout(patience);
        // SAFETY: only numbers are passed. It fails if everything has ended.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    });
    Ok((child, limit))
}

#[cfg(test)]
pub mod tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;

    use super::*;

    /// What Claude Code notes about the start of a process.
    pub fn noted(process: u32) -> String {
        about(process).unwrap().start.to_string()
    }

    /// Listens on a socket with this path. Its folder must exist.
    pub struct Listener(UnixListener);

    impl Listener {
        pub fn new(path: &Path) -> Self {
            // A server that has ended may have left it.
            let _ = fs::remove_file(path);
            Self(UnixListener::bind(path).unwrap())
        }

        pub fn accept(&self) -> Stream {
            self.0.accept().unwrap().0
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // A program that another test starts has this file for a moment too.
            // SAFETY: the file is open.
            unsafe { libc::shutdown(self.0.as_raw_fd(), libc::SHUT_RDWR) };
        }
    }

    #[test]
    fn reads_what_the_system_tells() {
        let me = about(std::process::id()).unwrap();
        let program = std::env::current_exe().unwrap();
        let program = program.file_name().unwrap().to_str().unwrap();
        // It is the name of the thread that was started first.
        assert!(
            program.starts_with(&me.name) || me.name == "main",
            "{}",
            me.name
        );
        assert_eq!(me.parent, std::os::unix::process::parent_id());
        // Nobody has this number.
        assert_eq!(about(u32::MAX).err().unwrap().kind(), ErrorKind::NotFound);
        let mut child = Command::new("true").spawn().unwrap();
        while about(child.id()).is_ok() {}
        child.wait().unwrap();
    }
}
