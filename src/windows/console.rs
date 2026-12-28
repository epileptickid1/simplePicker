//! A console of its own for an agent. Whatever the agent draws comes out of a pipe, and whatever is
//! written to another pipe is typed for it.

use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitStatus, Stdio};
use std::time::Duration;
use std::{env, fs, ptr};

use crate::terminal::Size;

/// When it is dropped, the programs in it are told that their window has been closed. Windows ends
/// those that are still there after five seconds.
pub enum Console {
    /// Its host is the same program that runs the console of the terminal.
    Same(Box<Parts>),
    /// The host is the one that comes with Windows. It leaves out parts of emoji and of what agents
    /// ask the terminal about.
    Windows(isize),
}

/// What Windows keeps for a pseudoconsole. The pointer to it is what `CreateProcessW` takes.
/// <https://github.com/microsoft/terminal/blob/main/src/winconpty/winconpty.h>
#[repr(C)]
pub struct Parts {
    /// Takes the new sizes. The host ends when it is closed, so it is the first one.
    signal: PipeWriter,
    /// With it new programs find the console.
    reference: OwnedHandle,
    host: OwnedHandle,
}

impl Console {
    /// A console, the way to type in it and what is drawn there. `host` is what `host_program` has
    /// found.
    pub fn open(size: Size, host: Option<&Path>) -> io::Result<(Self, File, PipeReader)> {
        let (keys, input) = io::pipe()?;
        let (picture, output) = io::pipe()?;
        let console = Self::new(size, host, copies().as_deref(), &keys, &output)?;
        Ok((console, OwnedHandle::from(input).into(), picture))
    }

    /// `copies` is a folder for copies of the host.
    fn new(
        size: Size,
        host: Option<&Path>,
        copies: Option<&Path>,
        keys: &PipeReader,
        picture: &PipeWriter,
    ) -> io::Result<Self> {
        let same = |host: &Path| match Self::same(size, host, keys, picture) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                let copy = copy(host, copies.ok_or(e)?)?;
                Self::same(size, &copy, keys, picture)
            }
            result => result,
        };
        match host.map(same) {
            Some(Ok(console)) => Ok(console),
            _ => Self::windows(size, keys, picture),
        }
    }

    /// Does what `CreatePseudoConsole` does, only with another host.
    fn same(
        (width, height): Size,
        host: &Path,
        keys: &PipeReader,
        picture: &PipeWriter,
    ) -> io::Result<Self> {
        const GENERIC_ALL: u32 = 0x1000_0000;
        const READ_WRITE_SYNCHRONIZE: u32 = 0xc010_0000;
        const SYNCHRONOUS: u32 = 0x20;
        let server = open_driver(r"\Device\ConDrv\Server", None, GENERIC_ALL, 0)?;
        inherit(&server, true)?;
        let reference = open_driver(
            r"\Reference",
            Some(&server),
            READ_WRITE_SYNCHRONIZE,
            SYNCHRONOUS,
        )?;
        let (sizes, signal) = io::pipe()?;
        inherit(&sizes, true)?;
        let host = Command::new(host)
            .raw_arg(format!(
                "--headless --width {width} --height {height} --signal {:#x} --server {:#x}",
                sizes.as_raw_handle() as usize,
                server.as_raw_handle() as usize,
            ))
            .stdin(keys.try_clone()?)
            .stdout(picture.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self::Same(Box::new(Parts {
            signal,
            reference,
            host: host.into(),
        })))
    }

    fn windows(size: Size, keys: &PipeReader, picture: &PipeWriter) -> io::Result<Self> {
        // Without it older versions do not tell apart Shift+Enter and Enter.
        const WIN32_INPUT_MODE: u32 = 4;
        let mut console = 0;
        // SAFETY: the handles are open and `console` is valid for writing.
        let result = unsafe {
            CreatePseudoConsole(
                coordinates(size),
                keys.as_raw_handle(),
                picture.as_raw_handle(),
                WIN32_INPUT_MODE,
                &mut console,
            )
        };
        match result {
            0 => Ok(Self::Windows(console)),
            _ => Err(io::Error::from_raw_os_error(result)),
        }
    }

    pub fn resize(&mut self, size: Size) -> io::Result<()> {
        match self {
            Self::Same(parts) => {
                const RESIZE: u16 = 8;
                let message = [RESIZE, size.0, size.1].map(u16::to_le_bytes);
                parts.signal.write_all(message.as_flattened())
            }
            Self::Windows(console) => {
                // SAFETY: the console is open.
                match unsafe { ResizePseudoConsole(*console, coordinates(size)) } {
                    0 => Ok(()),
                    result => Err(io::Error::from_raw_os_error(result)),
                }
            }
        }
    }

    /// Starts a program in this console, in the folder and with the variables of this process.
    /// The arguments must not have quotes in them.
    pub fn start(&self, program: &Path, args: &[OsString]) -> io::Result<Program> {
        const PSEUDOCONSOLE: usize = 0x20016;
        const STARTF_USESTDHANDLES: u64 = 0x100;
        const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
        let console = match self {
            Self::Same(parts) => ptr::from_ref::<Parts>(parts).cast::<c_void>(),
            Self::Windows(console) => *console as *const c_void,
        };
        let (application, mut line) = command_line(program, args);
        // Until the agent gives the window a title of its own.
        let title = wide(program.file_stem().unwrap_or_default());
        // STARTUPINFOEXW: its size, the title, the flags and the list of attributes. The program
        // gets no other input and output than its console, that is what the flag is for.
        let mut startup = [0_u64; 14];
        startup[0] = size_of_val(&startup) as u64;
        startup[3] = title.as_ptr() as u64;
        startup[7] = STARTF_USESTDHANDLES << 32;
        // PROCESS_INFORMATION: two handles, then the numbers of the process and of its thread.
        let mut started = [0_u64; 3];
        // SAFETY: the list is as long as Windows wants it, and it is deleted after its last use.
        // All pointers are to values that live until the end of the block, the texts end with
        // a zero. The new handles belong to nobody else.
        unsafe {
            let mut len = 0;
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut len);
            let mut list = vec![0_usize; len.div_ceil(size_of::<usize>())];
            let list = list.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(list, 1, 0, &mut len) == 0 {
                return Err(io::Error::last_os_error());
            }
            startup[13] = list as u64;
            let size = size_of::<usize>();
            let none = ptr::null_mut();
            let is_started =
                UpdateProcThreadAttribute(list, 0, PSEUDOCONSOLE, console, size, none, none) != 0
                    && CreateProcessW(
                        application.as_ptr(),
                        line.as_mut_ptr(),
                        ptr::null(),
                        ptr::null(),
                        0,
                        EXTENDED_STARTUPINFO_PRESENT,
                        ptr::null(),
                        ptr::null(),
                        startup.as_ptr().cast(),
                        started.as_mut_ptr().cast(),
                    ) != 0;
            let error = io::Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if !is_started {
                return Err(error);
            }
            drop(OwnedHandle::from_raw_handle(started[1] as RawHandle));
            Ok(Program {
                process: OwnedHandle::from_raw_handle(started[0] as RawHandle),
                id: started[2] as u32,
            })
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Self::Windows(console) = self {
            // SAFETY: it is open and not used any more.
            unsafe { ClosePseudoConsole(*console) };
        }
    }
}

/// Types something. The console reads 4 KB at once. So that it does not get only a part of
/// a sequence, it has to have read everything before there is more.
pub fn type_in(mut input: &File, piece: &[u8]) -> io::Result<()> {
    input.write_all(piece)?;
    input.sync_all()
}

/// A program in a console of its own.
pub struct Program {
    process: OwnedHandle,
    /// The number of the process.
    pub id: u32,
}

impl Program {
    /// How it has ended. `None` if it still runs after this time.
    pub fn wait(&self, limit: Option<Duration>) -> Option<ExitStatus> {
        const INFINITE: u32 = u32::MAX;
        let limit = limit.map_or(INFINITE, |limit| limit.as_millis() as u32);
        let mut code = 0;
        // SAFETY: the handle is open and `code` is valid for writing.
        let has_ended = unsafe {
            let process = self.process.as_raw_handle();
            WaitForSingleObject(process, limit) == 0 && GetExitCodeProcess(process, &mut code) != 0
        };
        has_ended.then(|| ExitStatus::from_raw(code))
    }

    /// See `host`. `None` until the program has connected to its console, that takes a moment.
    pub fn host(&self) -> Option<u32> {
        // Before that Windows names the program that has started it.
        host_of(self.process.as_raw_handle()).filter(|host| *host != process::id())
    }
}

/// The number of the process that runs the console of another one. All programs that an agent
/// starts in its console have the same.
pub fn host(process: u32) -> Option<u32> {
    host_of(open_process(process)?.as_raw_handle())
}

fn host_of(process: RawHandle) -> Option<u32> {
    const CONSOLE_HOST_PROCESS: i32 = 49;
    let mut host = 0_usize;
    let len = size_of_val(&host) as u32;
    // SAFETY: `host` is as long as it is told, a wrong handle only gives an error.
    let result = unsafe {
        let host = (&raw mut host).cast();
        NtQueryInformationProcess(process, CONSOLE_HOST_PROCESS, host, len, ptr::null_mut())
    };
    // The two lowest bits are flags.
    let host = (host & !3) as u32;
    (result == 0 && host != 0).then_some(host)
}

/// The program that runs the console of this process, if it is not the one of Windows. Agents
/// look the same in a console of the same kind.
pub fn host_program() -> Option<PathBuf> {
    const NAME: &str = "OpenConsole.exe";
    // SAFETY: it only gives a number that means this process.
    let host = host_of(unsafe { GetCurrentProcess() })?;
    let program = program_of(open_process(host)?.as_raw_handle())?;
    if program.file_name()?.eq_ignore_ascii_case(NAME) {
        return Some(program);
    }
    // A program that is started from the Explorer gets the console of Windows, and that one hands
    // the window over to the terminal.
    let terminal = program_of(open_process(terminal()?)?.as_raw_handle())?;
    Some(terminal.with_file_name(NAME)).filter(|host| host.is_file())
}

/// Agents look at it to know that they are in Windows Terminal. Without it Claude Code does not
/// tell apart Shift+Enter and Enter.
pub const SESSION: &str = "WT_SESSION";

/// What `SESSION` should be, if the terminal has not told it: it does so only for programs that it
/// has started itself.
pub fn session() -> Option<String> {
    if env::var_os(SESSION).is_some() {
        return None;
    }
    let terminal = terminal()?;
    let this = process::id();
    Some(format!("{terminal:08x}-0000-4000-8000-0000{this:08x}"))
}

/// The process of Windows Terminal, if the window of this console belongs to it.
fn terminal() -> Option<u32> {
    const ROOT_OWNER: u32 = 3;
    let mut class = [0; 64];
    let mut process = 0;
    // SAFETY: the pointers are valid for writing, and `class` is as long as it is told. A window
    // that is not there only gives zeros.
    let len = unsafe {
        let window = GetAncestor(GetConsoleWindow(), ROOT_OWNER);
        GetWindowThreadProcessId(window, &mut process);
        GetClassNameW(window, class.as_mut_ptr(), class.len() as i32)
    };
    // <https://github.com/microsoft/terminal/blob/main/src/cascadia/WindowsTerminal/IslandWindow.h>
    let is_terminal = class[..len as usize]
        == "CASCADIA_HOSTING_WINDOW_CLASS"
            .encode_utf16()
            .collect::<Vec<_>>();
    (is_terminal && process != 0).then_some(process)
}

/// Where the copies of host programs are.
fn copies() -> Option<PathBuf> {
    Some(super::cache()?.join("consoles"))
}

/// Nobody but Windows Terminal itself may start the host that is installed with it. But everybody
/// may read it, so this makes a copy. There is a new one after each update of the terminal.
fn copy(host: &Path, copies: &Path) -> io::Result<PathBuf> {
    // The name of its folder has the version in it.
    let version = host.parent().and_then(Path::file_name);
    let folder = copies.join(version.ok_or(ErrorKind::NotFound)?);
    let copy = folder.join(host.file_name().ok_or(ErrorKind::NotFound)?);
    let len = fs::metadata(host)?.len();
    let is_there = || fs::metadata(&copy).is_ok_and(|copy| copy.len() == len);
    if is_there() {
        return Ok(copy);
    }
    // The copies of old versions, except for those that are still running.
    let all = fs::read_dir(copies).into_iter().flatten().flatten();
    for old in all.map(|old| old.path()).filter(|old| *old != folder) {
        for file in fs::read_dir(&old).into_iter().flatten().flatten() {
            let _ = fs::remove_file(file.path());
        }
        let _ = fs::remove_dir(old);
    }
    fs::create_dir_all(&folder)?;
    // Another window may be making the same copy at this moment.
    let new = folder.join(format!("{}.new", process::id()));
    fs::copy(host, &new)?;
    match fs::rename(&new, &copy) {
        Err(e) if !is_there() => Err(e),
        _ => Ok(copy),
    }
}

/// The file of this program, also after it has got another name.
pub fn this_program() -> Option<PathBuf> {
    // SAFETY: it only gives a number that means this process.
    program_of(unsafe { GetCurrentProcess() })
}

fn program_of(process: RawHandle) -> Option<PathBuf> {
    let mut path = [0_u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: `path` has as many places as it is told, a wrong handle only gives an error.
    let is_known =
        unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) } != 0;
    is_known.then(|| OsString::from_wide(&path[..len as usize]).into())
}

/// Whether the programs that this one starts get the handle too.
pub fn inherit(handle: &impl AsRawHandle, yes: bool) -> io::Result<()> {
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // SAFETY: only numbers are passed, the handle is open.
    let result = unsafe {
        SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, u32::from(yes))
    };
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn open_process(process: u32) -> Option<OwnedHandle> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // SAFETY: only numbers are passed, the new handle belongs to nobody else.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        (!process.is_null()).then(|| OwnedHandle::from_raw_handle(process))
    }
}

/// Opens a part of the driver that connects programs with their consoles.
fn open_driver(
    name: &str,
    parent: Option<&OwnedHandle>,
    access: u32,
    options: u32,
) -> io::Result<OwnedHandle> {
    const CASE_INSENSITIVE: u32 = 0x40;
    const SHARE_ALL: u32 = 7;
    let mut text: Vec<u16> = name.encode_utf16().collect();
    let len = size_of_val(text.as_slice()) as u16;
    let name = UnicodeString {
        len,
        capacity: len,
        text: text.as_mut_ptr(),
    };
    let about = ObjectAttributes {
        size: size_of::<ObjectAttributes>() as u32,
        parent: parent.map_or(ptr::null_mut(), OwnedHandle::as_raw_handle),
        name: &name,
        flags: CASE_INSENSITIVE,
        _security: [0; 2],
    };
    let (mut handle, mut status) = (ptr::null_mut(), [0_usize; 2]);
    // SAFETY: the structures have the layout of UNICODE_STRING, OBJECT_ATTRIBUTES and
    // IO_STATUS_BLOCK, and what they point to is still there. The new handle belongs to nobody else.
    unsafe {
        let status = &raw mut status;
        match NtOpenFile(&mut handle, access, &about, status, SHARE_ALL, options) {
            0 => Ok(OwnedHandle::from_raw_handle(handle)),
            result => Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(result).cast_signed(),
            )),
        }
    }
}

/// The program to start and its command line. Batch files are run by the command prompt.
fn command_line(program: &Path, args: &[OsString]) -> (Vec<u16>, Vec<u16>) {
    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\"");
    for arg in args {
        line.push(" \"");
        line.push(arg);
        line.push("\"");
    }
    let extension = program.extension().unwrap_or_default();
    let is_script = ["cmd", "bat"]
        .iter()
        .any(|script| extension.eq_ignore_ascii_case(script));
    if !is_script {
        return (wide(program), wide(line));
    }
    let system = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let prompt = Path::new(&system).join(r"System32\cmd.exe");
    // Otherwise a name between two signs of percent would become the value of a variable.
    let percent: Vec<u16> = "%%cd:~,%".encode_utf16().collect();
    let mut script: Vec<u16> = "cmd.exe /e:ON /v:OFF /d /c \"".encode_utf16().collect();
    for unit in line.encode_wide() {
        match unit {
            0x25 => script.extend(&percent),
            unit => script.push(unit),
        }
    }
    script.extend(wide("\""));
    (wide(prompt), script)
}

/// UTF-16 with a zero at the end.
fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// `COORD`.
#[repr(C)]
struct Coordinates(i16, i16);

fn coordinates((width, height): Size) -> Coordinates {
    Coordinates(width.cast_signed(), height.cast_signed())
}

#[repr(C)]
struct UnicodeString {
    len: u16,
    capacity: u16,
    text: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    size: u32,
    parent: RawHandle,
    name: *const UnicodeString,
    flags: u32,
    _security: [usize; 2],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAncestor(window: RawHandle, which: u32) -> RawHandle;
    fn GetWindowThreadProcessId(window: RawHandle, process: *mut u32) -> u32;
    fn GetClassNameW(window: RawHandle, name: *mut u16, len: i32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePseudoConsole(
        size: Coordinates,
        input: RawHandle,
        output: RawHandle,
        flags: u32,
        console: *mut isize,
    ) -> i32;
    fn ResizePseudoConsole(console: isize, size: Coordinates) -> i32;
    fn ClosePseudoConsole(console: isize);
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        len: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *const c_void,
        size: usize,
        previous: *mut c_void,
        returned: *mut c_void,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        variables: *const c_void,
        folder: *const u16,
        startup: *const c_void,
        started: *mut c_void,
    ) -> i32;
    fn GetCurrentProcess() -> RawHandle;
    fn GetConsoleWindow() -> RawHandle;
    fn GetExitCodeProcess(process: RawHandle, code: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> RawHandle;
    fn QueryFullProcessImageNameW(
        process: RawHandle,
        flags: u32,
        path: *mut u16,
        len: *mut u32,
    ) -> i32;
    fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(
        handle: *mut RawHandle,
        access: u32,
        about: *const ObjectAttributes,
        status: *mut [usize; 2],
        share: u32,
        options: u32,
    ) -> i32;
    fn NtQueryInformationProcess(
        process: RawHandle,
        class: i32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::thread;

    use super::*;
    use crate::sources::TempDir;

    /// The console host of Windows takes the same command line as the one of a terminal.
    const HOST: &str = r"C:\Windows\System32\conhost.exe";

    /// Runs a script in a console and gives what it has drawn and how it has ended.
    fn run(console: impl Fn(&PipeReader, &PipeWriter) -> Console, script: &str) -> (String, i32) {
        let dir = TempDir::new("console");
        let folder = dir.0.join("100% (sure) & more");
        fs::create_dir(&folder).unwrap();
        let program = folder.join("agent.cmd");
        fs::write(&program, script).unwrap();

        let (keys, mut typed) = io::pipe().unwrap();
        let (mut drawn, picture) = io::pipe().unwrap();
        let console = console(&keys, &picture);
        drop((keys, picture));
        typed.write_all(b"typed\r").unwrap();
        let agent = console
            .start(&program, &["--resume=1".into(), "two".into()])
            .unwrap();
        let host = loop {
            match agent.host() {
                Some(host) => break host,
                None => thread::sleep(Duration::from_millis(1)),
            }
        };
        let status = agent.wait(Some(Duration::from_secs(20))).unwrap();
        assert_eq!(agent.host(), Some(host));
        drop(console);
        let mut text = String::new();
        drawn.read_to_string(&mut text).unwrap();
        (text, status.code().unwrap())
    }

    #[test]
    fn runs_a_program_in_a_console_of_its_own() {
        let script = "@echo off\r\nset /p line=\r\necho [%line%] %*\r\nexit /b 7\r\n";
        let size = (80, 25);
        let same = |keys: &PipeReader, picture: &PipeWriter| {
            Console::same(size, Path::new(HOST), keys, picture).unwrap()
        };
        let windows = |keys: &PipeReader, picture: &PipeWriter| {
            Console::windows(size, keys, picture).unwrap()
        };
        for (text, code) in [run(same, script), run(windows, script)] {
            assert!(text.contains(r#"[typed] "--resume=1" "two""#), "{text:?}");
            assert_eq!(code, 7);
        }
    }

    #[test]
    fn takes_the_console_of_windows_if_there_is_no_other() {
        let (keys, _typed) = io::pipe().unwrap();
        let (_drawn, picture) = io::pipe().unwrap();
        for host in [None, Some(Path::new(r"C:\nowhere\OpenConsole.exe"))] {
            let console = Console::new((80, 25), host, None, &keys, &picture).unwrap();
            assert!(matches!(console, Console::Windows(_)));
        }
    }

    #[test]
    fn copies_a_host_that_nobody_else_may_start() {
        let dir = TempDir::new("console-copy");
        let host = |version: &str| {
            let folder = dir.0.join(version);
            fs::create_dir(&folder).unwrap();
            let host = folder.join("OpenConsole.exe");
            fs::copy(HOST, &host).unwrap();
            let mut icacls = Command::new("icacls");
            let denied = icacls.arg(&host).args(["/deny", "*S-1-1-0:(X)"]).output();
            assert!(denied.unwrap().status.success());
            host
        };
        let copies = dir.0.join("copies");
        let (keys, _typed) = io::pipe().unwrap();
        let (_drawn, picture) = io::pipe().unwrap();
        let new = |host: &Path, copies| {
            let console = Console::new((80, 25), Some(host), copies, &keys, &picture);
            matches!(console.unwrap(), Console::Same(_))
        };
        let first = host("Terminal_1.0");
        assert!(!new(&first, None));
        assert!(new(&first, Some(&copies)));
        let copy = copies.join("Terminal_1.0").join("OpenConsole.exe");
        let made = fs::metadata(&copy).unwrap().created().unwrap();
        assert!(new(&first, Some(&copies)));
        assert_eq!(fs::metadata(&copy).unwrap().created().unwrap(), made);
        // The terminal has got an update. The last copy may still run for a moment.
        let second = host("Terminal_2.0");
        assert!(new(&second, Some(&copies)));
        assert!(copies.join("Terminal_2.0").join("OpenConsole.exe").exists());
        for version in 3..500 {
            super::copy(&host(&format!("Terminal_{version}.0")), &copies).unwrap();
            if !copy.exists() {
                return;
            }
        }
        panic!("the first copy is still there");
    }

    #[test]
    fn a_program_that_cannot_be_started_is_an_error() {
        let (keys, _typed) = io::pipe().unwrap();
        let (_drawn, picture) = io::pipe().unwrap();
        let console = Console::new((80, 25), None, None, &keys, &picture).unwrap();
        let error = console.start(Path::new(r"C:\nowhere\claude.exe"), &[]);
        assert_eq!(error.err().unwrap().kind(), io::ErrorKind::NotFound);
    }
}
