//! Waits for keys and background thread wakeups using a non-blocking self-pipe and `poll`.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{mem, ptr};

use ratatui::crossterm::event::{KeyCode, KeyEventKind};

use super::{check, keys, set_cloexec, set_nonblock, wait_for};
use crate::terminal::{Held, Press, Taken};

const AT_ONCE: Duration = Duration::from_millis(50);
const ENTER: u32 = 28;

static RESIZED: AtomicBool = AtomicBool::new(false);
static EVENT_WRITE: AtomicI32 = AtomicI32::new(-1);

pub struct Bell {
    event_read: File,
    event_write: File,
    keys: File,
    waiting: Mutex<Waiting>,
}

#[derive(Clone)]
struct Waiting {
    bytes: Vec<u8>,
    taken: usize,
    last: Instant,
    is_pasted: bool,
    enter: Held,
    last_enter: u32,
}

impl Bell {
    pub fn new() -> io::Result<Self> {
        let keys = File::options().read(true).write(true).open("/dev/tty")?;
        let mut fds = [0_i32; 2];
        // SAFETY: `fds` is a valid 2-element array; returned descriptors belong to us.
        check(unsafe { libc::pipe(fds.as_mut_ptr()) })?;
        // SAFETY: freshly created pipe descriptors owned exclusively by this Bell.
        let (read_fd, write_fd) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
            set_cloexec(fd)?;
            set_nonblock(fd)?;
        }
        EVENT_WRITE.store(write_fd.as_raw_fd(), Ordering::Relaxed);
        // SAFETY: zeroed sigaction is valid; handler only sets an atomic and writes 1 byte.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = resized as extern "C" fn(i32) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            check(libc::sigaction(libc::SIGWINCH, &action, ptr::null_mut()))?;
        }
        Ok(Self {
            event_read: read_fd.into(),
            event_write: write_fd.into(),
            keys,
            waiting: Mutex::new(Waiting::new()),
        })
    }

    pub fn ring(&self) {
        let _ = (&self.event_write).write(&[1_u8]);
    }

    pub fn wait(&self, limit: Duration) -> io::Result<()> {
        let rest = self.lock().rest(Instant::now());
        let limit = rest.map_or(limit, |rest| rest.min(limit));
        wait_for([self.event_read.as_raw_fd(), self.keys.as_raw_fd()], limit)?;
        self.stop_ringing();
        Ok(())
    }

    pub fn wait_for_news(&self, limit: Duration) -> io::Result<()> {
        wait_for([self.event_read.as_raw_fd()], limit)?;
        self.stop_ringing();
        Ok(())
    }

    fn stop_ringing(&self) {
        let mut buf = [0_u8; 64];
        while let Ok(1..) = (&self.event_read).read(&mut buf) {}
    }

    pub fn take(&self) -> io::Result<Taken> {
        let is_size = RESIZED.swap(false, Ordering::Relaxed);
        let mut waiting = self.read()?;
        let bytes = waiting.bytes();
        let len = match waiting.is_late(Instant::now()) {
            true => bytes.len(),
            false => whole(bytes),
        };
        let text = String::from_utf8_lossy(&bytes[..len]).into_owned();
        waiting.take(len);
        Ok(Taken { text, is_size })
    }

    pub fn next(&self) -> io::Result<Option<Press>> {
        RESIZED.store(false, Ordering::Relaxed);
        Ok(self.read()?.next(Instant::now()))
    }

    pub fn is_empty(&self) -> io::Result<bool> {
        let is_ready = self.read()?.is_ready(Instant::now());
        Ok(!is_ready && !RESIZED.load(Ordering::Relaxed))
    }

    pub fn is_pressed(&self) -> io::Result<bool> {
        let mut waiting = self.read()?.clone();
        while let Some(press) = waiting.next(Instant::now()) {
            if press.is_down {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> io::Result<MutexGuard<'_, Waiting>> {
        let mut waiting = self.lock();
        let terminal: [RawFd; 1] = [self.keys.as_raw_fd()];
        let mut new = [0; 4096];
        while wait_for(terminal, Duration::ZERO)? == [true] {
            match (&self.keys).read(&mut new) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(len) => waiting.add(&new[..len], Instant::now()),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(waiting)
    }
}

extern "C" fn resized(_signal: i32) {
    RESIZED.store(true, Ordering::Relaxed);
    let one = 1_u8;
    // SAFETY: valid 1-byte pointer; negative fd simply returns EBADF.
    unsafe {
        libc::write(
            EVENT_WRITE.load(Ordering::Relaxed),
            (&raw const one).cast(),
            1,
        )
    };
}

impl Waiting {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            taken: 0,
            last: Instant::now(),
            is_pasted: false,
            enter: Held::default(),
            last_enter: 0,
        }
    }

    fn add(&mut self, bytes: &[u8], now: Instant) {
        self.bytes.extend(bytes);
        self.last = now;
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes[self.taken..]
    }

    fn take(&mut self, len: usize) {
        self.taken += len;
        if self.taken == self.bytes.len() {
            self.bytes.clear();
            self.taken = 0;
        }
    }

    fn is_late(&self, now: Instant) -> bool {
        now.duration_since(self.last) >= AT_ONCE
    }

    fn part(&self, now: Instant) -> Option<usize> {
        let bytes = self.bytes();
        keys::part(bytes).or_else(|| (self.is_late(now) && !bytes.is_empty()).then_some(1))
    }

    fn is_ready(&self, now: Instant) -> bool {
        self.part(now).is_some()
    }

    fn rest(&self, now: Instant) -> Option<Duration> {
        let is_there = !self.bytes().is_empty();
        is_there.then(|| match self.is_ready(now) {
            true => Duration::ZERO,
            false => AT_ONCE.saturating_sub(now.duration_since(self.last)),
        })
    }

    fn next(&mut self, now: Instant) -> Option<Press> {
        while let Some(len) = self.part(now) {
            let part = String::from_utf8_lossy(&self.bytes()[..len]).into_owned();
            self.take(len);
            match part.as_str() {
                "\x1b[200~" => self.is_pasted = true,
                "\x1b[201~" => self.is_pasted = false,
                part => {
                    let press = match self.is_pasted {
                        true => keys::pasted(part),
                        false => keys::press(part),
                    };
                    if let Some(mut press) = press {
                        self.hold(&mut press, now);
                        return Some(press);
                    }
                }
            }
        }
        None
    }

    fn hold(&mut self, press: &mut Press, now: Instant) {
        let Some(key) = &mut press.key else {
            return;
        };
        if key.code != KeyCode::Enter {
            return;
        }
        let enter = ENTER + (u32::from(key.modifiers.bits()) << 8);
        match key.kind {
            KeyEventKind::Release => self.enter.release(self.last_enter),
            KeyEventKind::Repeat => {}
            KeyEventKind::Press => {
                self.last_enter = enter;
                if !self.enter.press(enter, now) {
                    key.kind = KeyEventKind::Repeat;
                }
            }
        }
    }
}

fn whole(bytes: &[u8]) -> usize {
    for (n, byte) in bytes.iter().rev().take(3).enumerate() {
        let len = match byte {
            0x80..=0xbf => continue,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xff => 4,
            _ => 1,
        };
        return bytes.len() - if len > n + 1 { n + 1 } else { 0 };
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::sync::mpsc;
    use std::{env, thread};

    use super::*;
    use crate::system::console::{Console, type_in};

    const PATIENCE: Duration = Duration::from_secs(20);

    /// `reads_the_keys_of_its_terminal` starts it in a console.
    #[test]
    #[ignore = "it needs a terminal of its own"]
    fn in_a_terminal() {
        const PAUSE: Duration = Duration::from_millis(50);
        let bell = Bell::new().unwrap();
        assert!(bell.is_empty().unwrap());
        let start = Instant::now();
        bell.wait(PAUSE).unwrap();
        assert!(start.elapsed() >= PAUSE);
        println!("ready");
        bell.wait(PATIENCE).unwrap();
        assert!(bell.take().unwrap().text.starts_with('x'));
    }

    #[test]
    fn reads_the_keys_of_its_terminal() {
        let (console, input, mut picture) = Console::open((80, 25), None).unwrap();
        let test = "system::bell::tests::in_a_terminal";
        let args = ["--exact", test, "--ignored", "--nocapture"].map(OsString::from);
        let agent = console.start(&env::current_exe().unwrap(), &args).unwrap();
        let (drawn, news) = mpsc::channel();
        thread::spawn(move || {
            let mut part = [0; 1000];
            while let Ok(len @ 1..) = picture.read(&mut part) {
                let _ = drawn.send(String::from_utf8_lossy(&part[..len]).into_owned());
            }
        });
        let mut text = String::new();
        while !text.contains("ready") {
            match news.recv_timeout(PATIENCE) {
                Ok(part) => text += &part,
                Err(e) => panic!("{e}: {text:?}"),
            }
        }
        type_in(&input, b"x\r").unwrap();
        let status = agent.wait(Some(PATIENCE));
        drop(console);
        text.extend(news.iter());
        assert!(status.is_some_and(|status| status.success()), "{text:?}");
    }
}
