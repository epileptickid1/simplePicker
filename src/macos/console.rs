//! A PTY of its own for an agent on macOS via `openpty` and `kqueue`.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{mem, ptr, thread};

use super::{check, process, set_cloexec, wait_for};
use crate::terminal::Size;

const PATIENCE: Duration = Duration::from_secs(5);
const LAST_LINES: Duration = Duration::from_millis(300);

pub struct Console {
    terminal: File,
    inside: RefCell<Option<File>>,
    _is_open: PipeWriter,
    agent: OnceLock<(u32, OwnedFd)>,
}

pub struct Picture {
    terminal: File,
    closed: PipeReader,
    end: Option<Instant>,
}

impl Console {
    pub fn open(size: Size, _host: Option<&Path>) -> io::Result<(Self, File, Picture)> {
        let mut winsize = libc::winsize {
            ws_row: size.1,
            ws_col: size.0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut master, mut slave) = (0_i32, 0_i32);
        // SAFETY: valid output pointers and initialized winsize.
        check(unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut winsize,
            )
        })?;
        // SAFETY: openpty returned newly opened descriptors belonging exclusively to us.
        let (terminal, inside) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        set_cloexec(terminal.as_raw_fd())?;
        set_cloexec(inside.as_raw_fd())?;
        // SAFETY: valid tty descriptor; zeroed termios is overwritten by tcgetattr.
        unsafe {
            let mut modes: libc::termios = mem::zeroed();
            check(libc::tcgetattr(inside.as_raw_fd(), &mut modes))?;
            modes.c_iflag |= libc::IUTF8;
            check(libc::tcsetattr(inside.as_raw_fd(), libc::TCSANOW, &modes))?;
        }
        let (closed, is_open) = io::pipe()?;
        let picture = Picture {
            terminal: terminal.try_clone()?,
            closed,
            end: None,
        };
        let input = terminal.try_clone()?;
        Ok((
            Self {
                terminal,
                inside: RefCell::new(Some(inside)),
                _is_open: is_open,
                agent: OnceLock::new(),
            },
            input,
            picture,
        ))
    }

    pub fn resize(&mut self, (width, height): Size) -> io::Result<()> {
        let size = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: valid master fd and initialized winsize.
        check(unsafe { libc::ioctl(self.terminal.as_raw_fd(), libc::TIOCSWINSZ, &size) })?;
        Ok(())
    }

    pub fn start(&self, program: &Path, args: &[OsString]) -> io::Result<Program> {
        let inside = self
            .inside
            .borrow_mut()
            .take()
            .ok_or_else(|| io::Error::from(ErrorKind::AlreadyExists))?;
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(inside.try_clone()?)
            .stdout(inside.try_clone()?)
            .stderr(inside);
        // SAFETY: only async-signal-safe calls inside pre_exec.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::c_ulong::from(libc::TIOCSCTTY), 0)).map(drop)
            });
        }
        let child = command.spawn()?;
        let id = child.id();
        let wait_kq = watch_exit(id)?;
        let drop_kq = watch_exit(id)?;
        if let Some(drop_kq) = drop_kq {
            let _ = self.agent.set((id, drop_kq));
        }
        Ok(Program {
            child: RefCell::new(child),
            kq: RefCell::new(wait_kq),
            id,
        })
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let Some((pid, kq)) = self.agent.take() else {
            return;
        };
        if has_exited(&kq) {
            return;
        }
        // SAFETY: only integer PIDs/signals are passed; errors are ignored.
        unsafe {
            let front = libc::tcgetpgrp(self.terminal.as_raw_fd());
            for signal in [libc::SIGHUP, libc::SIGCONT] {
                if front > 0 {
                    libc::killpg(front, signal);
                }
                libc::kill(pid as libc::pid_t, signal);
            }
        }
        thread::spawn(move || {
            if !wait_exit(&kq, Some(PATIENCE)) {
                // SAFETY: kqueue NOTE_EXIT has not fired yet, so pid is still our child.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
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
                if !is_drawn || Instant::now() >= end {
                    return Ok(0);
                }
            }
            if is_drawn {
                return match self.terminal.read(data) {
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
                    result => result,
                };
            }
        }
    }
}

pub fn type_in(mut input: &File, piece: &[u8]) -> io::Result<()> {
    input.write_all(piece)
}

pub struct Program {
    child: RefCell<Child>,
    /// `None` if the process already exited before or during `EVFILT_PROC` waiting.
    kq: RefCell<Option<OwnedFd>>,
    pub id: u32,
}

impl Program {
    pub fn wait(&self, limit: Option<Duration>) -> Option<ExitStatus> {
        let exited = self
            .kq
            .borrow()
            .as_ref()
            .is_some_and(|kq| wait_exit(kq, limit));
        if exited {
            self.kq.borrow_mut().take();
        }
        self.child.borrow_mut().try_wait().ok()?
    }

    pub fn host(&self) -> Option<u32> {
        host(self.id)
    }
}

pub fn host(process: u32) -> Option<u32> {
    process::terminal(process)
}

pub fn host_program() -> Option<PathBuf> {
    None
}

/// Opens a kqueue watching `pid` for exit. Returns `Ok(None)` if it already exited.
fn watch_exit(pid: u32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: kqueue takes no pointers; fd belongs solely to us.
    let kq = unsafe { OwnedFd::from_raw_fd(check(libc::kqueue())?) };
    set_cloexec(kq.as_raw_fd())?;
    // SAFETY: zeroed packed `kevent` is valid; fields are assigned individually.
    let mut change: libc::kevent = unsafe { mem::zeroed() };
    change.ident = pid as libc::uintptr_t;
    change.filter = libc::EVFILT_PROC;
    change.flags = libc::EV_ADD | libc::EV_ONESHOT;
    change.fflags = libc::NOTE_EXIT;
    // SAFETY: `change` points to 1 initialized `kevent`.
    let rc = unsafe { libc::kevent(kq.as_raw_fd(), &change, 1, ptr::null_mut(), 0, ptr::null()) };
    if rc == -1 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(err);
    }
    Ok(Some(kq))
}

fn has_exited(kq: &OwnedFd) -> bool {
    wait_exit(kq, Some(Duration::ZERO))
}

/// Waits on an exit kqueue. Returns `true` if the process exited (or error other than EINTR).
fn wait_exit(kq: &OwnedFd, limit: Option<Duration>) -> bool {
    let spec = limit.map(|d| libc::timespec {
        tv_sec: d.as_secs().min(i32::MAX as u64) as libc::time_t,
        tv_nsec: d.subsec_nanos() as libc::c_long,
    });
    let timeout = spec.as_ref().map_or(ptr::null(), |s| s as *const _);
    // SAFETY: zeroed `kevent` buffer of length 1.
    let mut event: libc::kevent = unsafe { mem::zeroed() };
    // SAFETY: valid kq fd and 1-element output buffer.
    let rc = unsafe { libc::kevent(kq.as_raw_fd(), ptr::null(), 0, &mut event, 1, timeout) };
    if rc > 0 {
        return true;
    }
    if rc == 0 {
        return false;
    }
    io::Error::last_os_error().kind() != ErrorKind::Interrupted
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
        // Here a program does not end before somebody has read what it has drawn.
        let reading = thread::spawn(move || {
            let mut text = String::new();
            picture.read_to_string(&mut text).map(|_| text)
        });
        type_in(&input, "typed ї\r".as_bytes()).unwrap();
        let status = agent.wait(Some(Duration::from_secs(20))).unwrap();
        assert_eq!(agent.wait(None), Some(status));
        drop(console);
        (reading.join().unwrap().unwrap(), status, host)
    }

    #[test]
    fn runs_a_program_in_a_console_of_its_own() {
        let dir = TempDir::new("console");
        let (text, status, host) = run(
            &dir,
            "read line\necho \"[$line]\" \"$@\" $(stty size)\ntty\nexit 7",
        );
        assert!(
            text.contains("[typed ї] --resume=1 $two \"& 25 80\r\n/dev/ttys"),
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
