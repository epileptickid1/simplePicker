//! Process inspection, Unix socket connections, and lock probing on macOS via `libproc`.

use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::mem::{self, size_of};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{ptr, thread};

pub type Stream = UnixStream;

pub fn connect(path: &Path) -> io::Result<Stream> {
    UnixStream::connect(path).map_err(|e| {
        let is_removed = e.kind() == ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir);
        if is_removed {
            ErrorKind::ConnectionRefused.into()
        } else {
            e
        }
    })
}

/// Checks which files in `dir` hold an active `flock` without disturbing unlocked files long.
pub fn locked(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(file) = File::open(&path) else {
            continue;
        };
        if file.metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        // SAFETY: valid open file descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            // SAFETY: we just acquired this lock on `file`.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        } else if io::Error::last_os_error().kind() == ErrorKind::WouldBlock
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            found.push(stem.to_owned());
        }
    }
    found
}

pub fn runs_kimi() -> bool {
    true
}

struct About {
    name: String,
    parent: u32,
    terminal: u32,
    start: SystemTime,
}

fn cstr_array(bytes: &[libc::c_char]) -> String {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let mut buf = Vec::with_capacity(len + 1);
    buf.extend(bytes[..len].iter().map(|&b| b as u8));
    buf.push(0);
    CStr::from_bytes_with_nul(&buf)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn about(process: u32) -> io::Result<About> {
    // SAFETY: zeroed POD struct filled by proc_pidinfo.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: valid buffer pointer and exact byte size for PROC_PIDTBSDINFO.
    let rc = unsafe {
        libc::proc_pidinfo(
            process as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if rc <= 0 {
        let err = io::Error::last_os_error();
        return Err(if err.raw_os_error() == Some(libc::EPERM) {
            ErrorKind::PermissionDenied.into()
        } else {
            ErrorKind::NotFound.into()
        });
    }
    if info.pbi_status == libc::SZOMB {
        return Err(ErrorKind::NotFound.into());
    }
    let name = {
        let full = cstr_array(&info.pbi_name);
        if full.is_empty() {
            cstr_array(&info.pbi_comm)
        } else {
            full
        }
    };
    let terminal = if info.e_tdev == 0 || info.e_tdev == u32::MAX {
        0
    } else {
        info.e_tdev
    };
    let start = UNIX_EPOCH
        + Duration::new(
            info.pbi_start_tvsec,
            (info.pbi_start_tvusec as u32).saturating_mul(1000),
        );
    Ok(About {
        name,
        parent: info.pbi_ppid,
        terminal,
        start,
    })
}

pub fn terminal(process: u32) -> Option<u32> {
    let terminal = about(process).ok()?.terminal;
    (terminal != 0).then_some(terminal)
}

pub fn started(process: u32) -> io::Result<SystemTime> {
    Ok(about(process)?.start)
}

pub fn is_from(start: SystemTime, noted: &str) -> Option<bool> {
    const TOLERANCE: Duration = Duration::from_secs(2);
    let raw: u64 = noted.parse().ok()?;
    let noted = if raw >= 1_000_000_000_000_000 {
        UNIX_EPOCH + Duration::from_micros(raw)
    } else if raw >= 1_000_000_000_000 {
        UNIX_EPOCH + Duration::from_millis(raw)
    } else if raw >= 1_000_000_000 {
        UNIX_EPOCH + Duration::from_secs(raw)
    } else {
        return None;
    };
    let between = start.duration_since(noted).unwrap_or_else(|e| e.duration());
    Some(between < TOLERANCE)
}

pub fn processes() -> Vec<Process> {
    // SAFETY: null buffer queries the required PID count.
    let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0_i32; count as usize + 64];
    let bytes = (pids.len() * size_of::<i32>()) as libc::c_int;
    // SAFETY: buffer pointer and byte size match `pids`.
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if got <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for pid in pids.into_iter().take(got as usize) {
        if pid <= 0 {
            continue;
        }
        let id = pid as u32;
        if let Ok(about) = about(id) {
            out.push(Process {
                id,
                parent: about.parent,
                name: about.name,
                start: about.start,
            });
        }
    }
    out
}

pub struct Process {
    pub id: u32,
    pub parent: u32,
    name: String,
    start: SystemTime,
}

impl Process {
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

pub fn start(command: &mut Command, patience: Duration) -> io::Result<(Child, Sender<()>)> {
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = command.spawn()?;
    let group = child.id().cast_signed();
    let (limit, dropped) = mpsc::channel();
    thread::spawn(move || {
        let _: Result<(), _> = dropped.recv_timeout(patience);
        // SAFETY: only integer pgid and signal are passed.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    });
    Ok((child, limit))
}

#[cfg(test)]
pub mod tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;

    use super::*;

    pub fn noted(process: u32) -> String {
        about(process)
            .unwrap()
            .start
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros()
            .to_string()
    }

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn new(path: &Path) -> Self {
            let _ = fs::remove_file(path);
            Self(UnixListener::bind(path).unwrap())
        }

        pub fn accept(&self) -> Stream {
            self.0.accept().unwrap().0
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // SAFETY: valid listening socket descriptor.
            unsafe { libc::shutdown(self.0.as_raw_fd(), libc::SHUT_RDWR) };
        }
    }
}
