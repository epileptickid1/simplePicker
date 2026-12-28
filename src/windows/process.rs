//! What other programs are doing.

use std::ffi::c_void;
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind};
use std::net::TcpStream;
use std::os::windows::io::{
    AsRawHandle, AsRawSocket, FromRawHandle, FromRawSocket, OwnedHandle, OwnedSocket, RawHandle,
    RawSocket,
};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Once;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{ptr, thread};

/// A connection to another program on this computer.
pub type Stream = TcpStream;

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, info: *mut u64) -> i32;
    fn WSASocketW(
        family: i32,
        kind: i32,
        protocol: i32,
        info: *const c_void,
        group: u32,
        flags: u32,
    ) -> RawSocket;
    #[link_name = "connect"]
    fn connect_socket(socket: RawSocket, address: *const c_void, len: i32) -> i32;
}

/// Connects to a socket with a path. The standard library cannot do it on Windows yet, but it can
/// work with such a connection as with any other.
pub fn connect(path: &Path) -> io::Result<Stream> {
    let socket = socket()?;
    let address = address(path)?;
    let len = address.len() as i32;
    // SAFETY: the socket is open, the address has this length.
    match unsafe { connect_socket(socket.as_raw_socket(), address.as_ptr().cast(), len) } {
        0 => Ok(socket.into()),
        _ => Err(io::Error::last_os_error()),
    }
}

const AF_UNIX: u8 = 1;

fn socket() -> io::Result<OwnedSocket> {
    const SOCK_STREAM: i32 = 1;
    // If the programs started here got the connection too, it would stay open as long as they run.
    const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 0x80;
    const WSA_FLAG_OVERLAPPED: u32 = 0x01;
    static STARTED: Once = Once::new();
    // SAFETY: WSADATA takes 408 bytes. If this fails, there will be no socket either.
    STARTED.call_once(|| unsafe {
        WSAStartup(0x0202, [0_u64; 51].as_mut_ptr());
    });
    let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
    // SAFETY: the pointer may be null, the new socket belongs to nobody else.
    unsafe {
        let socket = WSASocketW(AF_UNIX.into(), SOCK_STREAM, 0, ptr::null(), 0, flags);
        if socket == RawSocket::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedSocket::from_raw_socket(socket))
    }
}

/// `sockaddr_un`: the family in two bytes, then the path with a zero at the end.
fn address(path: &Path) -> io::Result<[u8; 110]> {
    let mut address = [0; 110];
    let path = path.to_str().ok_or(ErrorKind::InvalidInput)?.as_bytes();
    if path.len() >= address.len() - 2 {
        return Err(ErrorKind::InvalidInput.into());
    }
    address[0] = AF_UNIX;
    address[2..2 + path.len()].copy_from_slice(path);
    Ok(address)
}

/// The sessions with a locked file in this folder. That is how any Codex marks what it has open,
/// also Codex Desktop, which does not use the shared server, and so does agy. Reading a locked file
/// fails, so nothing gets locked here.
pub fn locked(dir: &Path) -> Vec<String> {
    const ERROR_LOCK_VIOLATION: i32 = 33;
    let files = fs::read_dir(dir);
    let paths = files.into_iter().flatten().flatten().map(|f| f.path());
    paths
        .filter(|path| {
            fs::read(path).is_err_and(|e| e.raw_os_error() == Some(ERROR_LOCK_VIOLATION))
        })
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
        .collect()
}

/// Whether some window of Kimi Code is open. Each of them has a pipe. To list the pipes is much
/// quicker than to look into every session.
pub fn runs_kimi() -> bool {
    let is_kimi = |pipe: DirEntry| {
        let name = pipe.file_name();
        name.as_encoded_bytes().starts_with(b"kimi-code-live-")
    };
    fs::read_dir(r"\\.\pipe\").map_or(true, |pipes| pipes.flatten().any(is_kimi))
}

/// When a process was started. An error if it does not run.
pub fn started(process: u32) -> io::Result<SystemTime> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: only numbers are passed, the new handle belongs to nobody else. The pointers point
    // to values of the right size.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        let (mut code, mut times) = (0, [0_u64; 4]);
        let [started, ended, kernel, user] = &mut times;
        if GetExitCodeProcess(handle.as_raw_handle(), &mut code) == 0
            || GetProcessTimes(handle.as_raw_handle(), started, ended, kernel, user) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if code != STILL_ACTIVE {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(time_of_windows(times[0]))
    }
}

/// Whether a process that was started at this time is the one that Claude Code has noted. `None` if
/// that cannot be read.
pub fn is_from(start: SystemTime, noted: &str) -> Option<bool> {
    Some(start == time_of_windows(noted.parse().ok()?))
}

/// Windows counts in units of 100 nanoseconds.
fn time_of_windows(time: u64) -> SystemTime {
    // From 1601 to 1970.
    const UNIX_EPOCH_IN_WINDOWS: u64 = 116_444_736_000_000_000;
    let time = time.saturating_sub(UNIX_EPOCH_IN_WINDOWS);
    UNIX_EPOCH + Duration::from_micros(time / 10)
}

/// All programs that are running.
pub fn processes() -> Vec<Process> {
    const TH32CS_SNAPPROCESS: u32 = 2;
    let mut process = Process {
        size: size_of::<Process>() as u32,
        _uses: 0,
        id: 0,
        _heap: 0,
        _module: 0,
        _threads: 0,
        parent: 0,
        _others: [0; 2],
        name: [0; 260],
    };
    let mut found = Vec::new();
    // SAFETY: the new handle belongs to nobody else. `process` has the layout of PROCESSENTRY32W
    // and tells its size.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all as isize == -1 {
            return found;
        }
        let all = OwnedHandle::from_raw_handle(all);
        let mut is_there = Process32FirstW(all.as_raw_handle(), &mut process) != 0;
        while is_there {
            found.push(process);
            is_there = Process32NextW(all.as_raw_handle(), &mut process) != 0;
        }
    }
    found
}

/// `PROCESSENTRY32W`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Process {
    size: u32,
    _uses: u32,
    pub id: u32,
    _heap: usize,
    _module: u32,
    _threads: u32,
    pub parent: u32,
    _others: [u32; 2],
    name: [u16; 260],
}

impl Process {
    /// Whether the name of its file begins like this.
    pub fn is_named(&self, start: &str) -> bool {
        let is_same =
            |(&a, b): (&u16, u8)| u8::try_from(a).is_ok_and(|a| a.eq_ignore_ascii_case(&b));
        self.name.iter().zip(start.bytes()).all(is_same)
    }

    /// `None` if it has just ended.
    pub fn started(&self) -> Option<SystemTime> {
        started(self.id).ok()
    }
}

/// Starts a program that is not seen and cannot touch this console: it gets one of its own.
/// It ends together with everything it has started when the time is up or the second value dropped.
pub fn start(command: &mut Command, patience: Duration) -> io::Result<(Child, Sender<()>)> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
    let group = group(&child)?;
    let (limit, dropped) = mpsc::channel();
    thread::spawn(move || {
        let _: Result<(), _> = dropped.recv_timeout(patience);
        drop(group);
    });
    Ok((child, limit))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(job: RawHandle, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> RawHandle;
    fn CreateToolhelp32Snapshot(what: u32, process: u32) -> RawHandle;
    fn Process32FirstW(all: RawHandle, process: *mut Process) -> i32;
    fn Process32NextW(all: RawHandle, process: *mut Process) -> i32;
    fn GetExitCodeProcess(process: RawHandle, code: *mut u32) -> i32;
    fn GetProcessTimes(
        process: RawHandle,
        started: *mut u64,
        ended: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
}

/// The program and everything it starts. All of them end when the handle is closed,
/// even if this program has crashed.
fn group(child: &Child) -> io::Result<OwnedHandle> {
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION. Only the flags are set, they are the third field.
    const LIMITS: i32 = 9;
    const KILL_ON_JOB_CLOSE: u64 = 0x2000;
    let mut limits = [0_u64; 18];
    limits[2] = KILL_ON_JOB_CLOSE;
    let len = size_of_val(&limits) as u32;
    // SAFETY: the pointers are null where that is allowed or point to `limits` of this length,
    // the handles are open.
    unsafe {
        let job = CreateJobObjectW(ptr::null(), ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let limits = limits.as_ptr().cast();
        if SetInformationJobObject(job.as_raw_handle(), LIMITS, limits, len) == 0 {
            return Err(io::Error::last_os_error());
        }
        // This fails only if the program has already ended.
        AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle());
        Ok(job)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// What Claude Code notes about the start of a process.
    pub fn noted(process: u32) -> String {
        let start = started(process).unwrap();
        let start = start.duration_since(UNIX_EPOCH).unwrap();
        // From 1601, in units of 100 nanoseconds.
        ((start.as_micros() + 11_644_473_600_000_000) * 10).to_string()
    }

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn bind(socket: RawSocket, address: *const c_void, len: i32) -> i32;
        fn listen(socket: RawSocket, waiting: i32) -> i32;
        fn accept(socket: RawSocket, address: *mut c_void, len: *mut i32) -> RawSocket;
    }

    /// Listens on a socket with this path. Its folder must exist.
    pub struct Listener(OwnedSocket);

    impl Listener {
        pub fn new(path: &Path) -> Self {
            let socket = socket().unwrap();
            let address = address(path).unwrap();
            let len = address.len() as i32;
            // SAFETY: the socket is open, the address has this length.
            unsafe {
                let address = address.as_ptr().cast();
                assert_eq!(bind(socket.as_raw_socket(), address, len), 0);
                assert_eq!(listen(socket.as_raw_socket(), 5), 0);
            }
            Self(socket)
        }

        pub fn accept(&self) -> Stream {
            // SAFETY: the pointers may be null, the new socket belongs to nobody else.
            unsafe {
                let stream = accept(self.0.as_raw_socket(), ptr::null_mut(), ptr::null_mut());
                TcpStream::from_raw_socket(stream)
            }
        }
    }
}
