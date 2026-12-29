//! A terminal of its own for an agent. Whatever the agent draws can be read from it, and whatever is
//! written to it is typed for the agent.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use super::{check, process, wait_for};
use crate::terminal::Size;

/// How long an agent has to end after it was told that its window has been closed.
const PATIENCE: Duration = Duration::from_secs(5);
/// What is still drawn after the console was closed is read for so long.
const LAST_LINES: Duration = Duration::from_millis(300);

/// When it is dropped, the programs in it are told that their window has been closed. The agent is
/// ended if it is still there after five seconds.
pub struct Console {
    /// The side of the terminal, not of the programs in it.
    terminal: File,
    /// The picture ends when this one is closed.
    _is_open: PipeWriter,
    agent: OnceLock<OwnedFd>,
}

/// What the programs draw.
pub struct Picture {
    terminal: File,
    closed: PipeReader,
    /// When to stop, if the console is closed.
    end: Option<Instant>,
}

impl Console {
    /// A console, the way to type in it and what is drawn there. There is no other program that
    /// runs it, that is only so on Windows.
    pub fn open(size: Size, _host: Option<&Path>) -> io::Result<(Self, File, Picture)> {
        let terminal = File::options().read(true).write(true).open("/dev/ptmx")?;
        // SAFETY: the file is open, and the number is valid for reading.
        check(unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSPTLCK, &0_i32) })?;
        let (closed, is_open) = io::pipe()?;
        let picture = Picture {
            terminal: terminal.try_clone()?,
            closed,
            end: None,
        };
        let input = terminal.try_clone()?;
        let mut console = Self {
            terminal,
            _is_open: is_open,
            agent: OnceLock::new(),
        };
        console.resize(size)?;
        Ok((console, input, picture))
    }

    pub fn resize(&mut self, (width, height): Size) -> io::Result<()> {
        let size = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the file is open, and the size is valid for reading.
        check(unsafe { libc::ioctl(self.terminal.as_raw_fd(), libc::TIOCSWINSZ, &size) })?;
        Ok(())
    }

    /// The side of the programs.
    fn inside(&self) -> io::Result<File> {
        const FLAGS: i32 = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
        // SAFETY: only numbers are passed, the new file belongs to nobody else. The letters of what
        // is typed may take more than one byte, that is what the flag is for.
        unsafe {
            let inside = libc::ioctl(self.terminal.as_raw_fd(), libc::TIOCGPTPEER, FLAGS);
            let inside = File::from_raw_fd(check(inside)?);
            let mut modes = std::mem::zeroed();
            check(libc::tcgetattr(inside.as_raw_fd(), &mut modes))?;
            modes.c_iflag |= libc::IUTF8;
            check(libc::tcsetattr(inside.as_raw_fd(), libc::TCSANOW, &modes))?;
            Ok(inside)
        }
    }

    /// Starts a program in this console, in the folder and with the variables of this process.
    pub fn start(&self, program: &Path, args: &[OsString]) -> io::Result<Program> {
        let inside = self.inside()?;
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(inside.try_clone()?)
            .stdout(inside.try_clone()?)
            .stderr(inside);
        // SAFETY: the function only makes calls that are allowed there. The standard input is
        // the console already. Reset SIGHUP in case simplePicker was started with it ignored.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY, 0)).map(drop)
            });
        }
        let child = command.spawn()?;
        let id = child.id();
        let process = open_process(id)?;
        let _ = self.agent.set(process.try_clone()?);
        Ok(Program {
            child: RefCell::new(child),
            process,
            id,
        })
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let Some(agent) = self.agent.take().filter(is_running) else {
            return;
        };
        // This is what the system does when the window of a terminal is closed: the agent is told
        // about it, and the program that it has in the foreground.
        // SAFETY: only numbers are passed, a wrong one only gives an error.
        unsafe {
            let front = libc::tcgetpgrp(self.terminal.as_raw_fd());
            for signal in [libc::SIGHUP, libc::SIGCONT] {
                if front > 0 {
                    libc::killpg(front, signal);
                }
                tell(&agent, signal);
            }
        }
        thread::spawn(move || {
            let _ = wait_for([agent.as_raw_fd()], PATIENCE);
            tell(&agent, libc::SIGKILL);
        });
    }
}

impl Read for Picture {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        loop {
            let limit = self.end.map_or(Duration::MAX, |end| {
                end.saturating_duration_since(Instant::now())
            });
            let files = [self.terminal.as_raw_fd(), self.closed.as_raw_fd()];
            let [is_drawn, is_closed] = wait_for(files, limit)?;
            if is_closed {
                let end = *self.end.get_or_insert_with(|| Instant::now() + LAST_LINES);
                // A program in the background may go on drawing.
                if !is_drawn || Instant::now() >= end {
                    return Ok(0);
                }
            }
            if is_drawn {
                return match self.terminal.read(data) {
                    // No program has it open any more.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
                    result => result,
                };
            }
        }
    }
}

/// Types something for the program.
pub fn type_in(mut input: &File, piece: &[u8]) -> io::Result<()> {
    input.write_all(piece)
}

/// A program in a console of its own.
pub struct Program {
    child: RefCell<Child>,
    process: OwnedFd,
    /// The number of the process.
    pub id: u32,
}

impl Program {
    /// How it has ended. `None` if it still runs after this time.
    pub fn wait(&self, limit: Option<Duration>) -> Option<ExitStatus> {
        let _ = wait_for([self.process.as_raw_fd()], limit.unwrap_or(Duration::MAX));
        self.child.borrow_mut().try_wait().ok()?
    }

    /// See `host`.
    pub fn host(&self) -> Option<u32> {
        host(self.id)
    }
}

/// The number of the terminal that a process belongs to. All programs that an agent starts in its
/// console have the same.
pub fn host(process: u32) -> Option<u32> {
    process::terminal(process)
}

/// There is no such program here, see `Console::open`.
pub fn host_program() -> Option<PathBuf> {
    None
}

/// Opens a process. Its number may be given to another one, but this cannot mean another one.
fn open_process(process: u32) -> io::Result<OwnedFd> {
    // SAFETY: only numbers are passed, the new file belongs to nobody else.
    unsafe {
        let file = libc::syscall(libc::SYS_pidfd_open, process, 0);
        Ok(OwnedFd::from_raw_fd(check(file as RawFd)?))
    }
}

fn is_running(process: &OwnedFd) -> bool {
    wait_for([process.as_raw_fd()], Duration::ZERO).is_ok_and(|[has_ended]| !has_ended)
}

/// Sends a signal. This fails only if the process has ended.
fn tell(process: &OwnedFd, signal: i32) {
    let no_details = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: the file is open, and the pointer may be null.
    unsafe {
        let process = process.as_raw_fd();
        libc::syscall(libc::SYS_pidfd_send_signal, process, signal, no_details, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::{TempDir, script};

    /// Runs a script in a console and gives what it has drawn, how it has ended and the terminal that
    /// it had, if it was still there.
    fn run(dir: &TempDir, lines: &str) -> (String, ExitStatus, Option<u32>) {
        let program = script(dir, "agent with a space", lines);
        let (console, input, mut picture) = Console::open((80, 25), None).unwrap();
        let args = ["--resume=1".into(), "$two \"&".into()];
        let agent = console.start(&program, &args).unwrap();
        let host = agent.host();
        type_in(&input, "typed ї\r".as_bytes()).unwrap();
        let status = agent.wait(Some(Duration::from_secs(20))).unwrap();
        assert_eq!(agent.wait(None), Some(status));
        drop(console);
        let mut text = String::new();
        picture.read_to_string(&mut text).unwrap();
        (text, status, host)
    }

    #[test]
    fn runs_a_program_in_a_console_of_its_own() {
        let dir = TempDir::new("console");
        let (text, status, host) = run(
            &dir,
            "read line\necho \"[$line]\" \"$@\" $(stty size)\ntty\nexit 7",
        );
        assert!(
            text.contains("[typed ї] --resume=1 $two \"& 25 80\r\n/dev/pts/"),
            "{text:?}"
        );
        assert_eq!(status.code(), Some(7));
        assert!(host.is_some_and(|host| host != 0));
    }

    #[test]
    fn something_that_goes_on_in_the_background_is_not_waited_for() {
        let dir = TempDir::new("console-background");
        let start = Instant::now();
        // It has the console open and does not care that the agent has ended.
        let lines = "(trap '' HUP; while echo more; do sleep 0.01; done) &\necho last";
        let (text, status, _) = run(&dir, lines);
        assert!(text.contains("last") && status.success(), "{text:?}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_closed_window_ends_the_agent() {
        let dir = TempDir::new("console-close");
        // The second one does not want to end. What it has started in the foreground is told too.
        for (lines, signal) in [
            ("echo ready\nsleep 60", libc::SIGHUP),
            (
                "trap '' HUP\necho ready\nwhile :; do sleep 1; done",
                libc::SIGKILL,
            ),
        ] {
            let program = script(&dir, "agent", lines);
            let (console, _input, mut picture) = Console::open((80, 25), None).unwrap();
            let agent = console.start(&program, &[]).unwrap();
            assert_eq!(agent.wait(Some(Duration::from_millis(1))), None);
            let mut text = [0; 100];
            assert!(picture.read(&mut text).unwrap() > 0);
            let start = Instant::now();
            drop(console);
            let status = agent.wait(Some(PATIENCE * 2)).unwrap();
            let expected = std::os::unix::process::ExitStatusExt::from_raw(signal);
            assert_eq!(status, expected);
            let is_killed = start.elapsed() >= PATIENCE;
            assert_eq!(is_killed, signal == libc::SIGKILL);
        }
    }

    #[test]
    fn a_program_that_cannot_be_started_is_an_error() {
        let (console, ..) = Console::open((80, 25), None).unwrap();
        let error = console.start(Path::new("/nowhere/claude"), &[]);
        assert_eq!(error.err().unwrap().kind(), io::ErrorKind::NotFound);
    }
}
