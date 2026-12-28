//! Waits for keys and for the background threads at the same time, so that neither has to wait
//! for a timer. And keeps what the terminal has sent until somebody takes it.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{mem, ptr};

use ratatui::crossterm::event::{KeyCode, KeyEventKind};

use super::{check, keys, wait_for};
use crate::terminal::{Held, Press, Taken};

/// The parts of an escape sequence come together. After this long, what has come is all of it.
const AT_ONCE: Duration = Duration::from_millis(50);
/// Where Enter is on the keyboard.
const ENTER: u32 = 28;

/// The size of the window has changed and nobody knows it yet.
static RESIZED: AtomicBool = AtomicBool::new(false);
/// See `Bell::event`.
static EVENT: AtomicI32 = AtomicI32::new(-1);

/// The background threads ring it when they have news.
pub struct Bell {
    event: File,
    /// This terminal, whatever the standard input is.
    keys: File,
    waiting: Mutex<Waiting>,
}

/// What the terminal has sent and nobody has taken yet.
#[derive(Clone)]
struct Waiting {
    bytes: Vec<u8>,
    /// How many of them are taken already.
    taken: usize,
    /// When the last ones have come.
    last: Instant,
    is_pasted: bool,
    /// Only the time tells whether Enter is held down or pressed again.
    enter: Held,
    /// Which one it was, see `hold`.
    last_enter: u32,
}

impl Bell {
    pub fn new() -> io::Result<Self> {
        let keys = File::options().read(true).write(true).open("/dev/tty")?;
        // SAFETY: only numbers are passed, the new file belongs to nobody else.
        let event = unsafe {
            let event = check(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK))?;
            OwnedFd::from_raw_fd(event)
        };
        EVENT.store(event.as_raw_fd(), Ordering::Relaxed);
        // SAFETY: all zeros are a valid action without flags. The handler does only what is allowed
        // in one.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = resized as extern "C" fn(i32) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            check(libc::sigaction(libc::SIGWINCH, &action, ptr::null_mut()))?;
        }
        Ok(Self {
            event: event.into(),
            keys,
            waiting: Mutex::new(Waiting::new()),
        })
    }

    /// If nobody waits now, the next wait ends at once.
    pub fn ring(&self) {
        // This cannot fail: the number in it is far from the largest one.
        let _ = (&self.event).write(&1_u64.to_ne_bytes());
    }

    /// Waits until it rings, something is pressed or the time is up.
    pub fn wait(&self, limit: Duration) -> io::Result<()> {
        let rest = self.lock().rest(Instant::now());
        let limit = rest.map_or(limit, |rest| rest.min(limit));
        wait_for([self.event.as_raw_fd(), self.keys.as_raw_fd()], limit)?;
        self.stop_ringing();
        Ok(())
    }

    /// Waits until it rings or the time is up.
    pub fn wait_for_news(&self, limit: Duration) -> io::Result<()> {
        wait_for([self.event.as_raw_fd()], limit)?;
        self.stop_ringing();
        Ok(())
    }

    fn stop_ringing(&self) {
        // This fails if it has not rung.
        let _ = (&self.event).read(&mut [0; 8]);
    }

    /// Takes what has come for a chat.
    pub fn take(&self) -> io::Result<Taken> {
        let is_size = RESIZED.swap(false, Ordering::Relaxed);
        let mut waiting = self.read()?;
        let bytes = waiting.bytes();
        // The rest of a letter may be still to come.
        let len = match waiting.is_late(Instant::now()) {
            true => bytes.len(),
            false => whole(bytes),
        };
        let text = String::from_utf8_lossy(&bytes[..len]).into_owned();
        waiting.take(len);
        Ok(Taken { text, is_size })
    }

    /// The next key for the list. Whatever else has come before it is left out.
    pub fn next(&self) -> io::Result<Option<Press>> {
        RESIZED.store(false, Ordering::Relaxed);
        Ok(self.read()?.next(Instant::now()))
    }

    /// Whether nothing waits to be taken.
    pub fn is_empty(&self) -> io::Result<bool> {
        let is_ready = self.read()?.is_ready(Instant::now());
        Ok(!is_ready && !RESIZED.load(Ordering::Relaxed))
    }

    /// Whether a key has been pressed. Everything stays there.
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

    /// Reads what the terminal has sent.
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
    let one = 1_u64;
    // SAFETY: there are as many bytes as it is told, a wrong number only gives an error.
    unsafe { libc::write(EVENT.load(Ordering::Relaxed), (&raw const one).cast(), 8) };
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

    /// Nothing more belongs to what has come last.
    fn is_late(&self, now: Instant) -> bool {
        now.duration_since(self.last) >= AT_ONCE
    }

    /// The length of the next part, a letter or a whole sequence. `None` if there is nothing or if
    /// the end of it is still to come.
    fn part(&self, now: Instant) -> Option<usize> {
        let bytes = self.bytes();
        keys::part(bytes).or_else(|| (self.is_late(now) && !bytes.is_empty()).then_some(1))
    }

    fn is_ready(&self, now: Instant) -> bool {
        self.part(now).is_some()
    }

    /// How long it may take until something that is there can be taken.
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

    /// Finds out whether Enter is held down: few terminals tell it.
    fn hold(&mut self, press: &mut Press, now: Instant) {
        let Some(key) = &mut press.key else {
            return;
        };
        if key.code != KeyCode::Enter {
            return;
        }
        // The one that starts a new chat comes right after the one that prepares it.
        let enter = ENTER + (u32::from(key.modifiers.bits()) << 8);
        match key.kind {
            // The other keys may be let go of before it.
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

/// How many of the bytes are whole letters: the last one may be cut.
fn whole(bytes: &[u8]) -> usize {
    for (n, byte) in bytes.iter().rev().take(3).enumerate() {
        let len = match byte {
            // Not the first byte of a letter.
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
    use super::*;

    #[test]
    fn a_letter_may_be_cut() {
        let text = "a\x1b[1;1Rпривіт 🎉".as_bytes();
        for cut in 0..=text.len() {
            let len = whole(&text[..cut]);
            assert!(cut - len < 4);
            assert!(str::from_utf8(&text[..len]).is_ok(), "{cut}");
            let next = text.len().min(len + 1);
            assert!(len == cut || str::from_utf8(&text[..next]).is_err());
        }
        // Not a letter at all.
        assert_eq!(whole(b"\x80\x80\x80\x80"), 4);
        assert_eq!(whole(b""), 0);
    }

    /// The keys that have come by now, a repeated one with a plus.
    fn keys(waiting: &mut Waiting, now: Instant) -> String {
        let mut all = String::new();
        while let Some(press) = waiting.next(now) {
            let key = press.key.unwrap();
            all += &key.code.to_string();
            all += match key.kind {
                KeyEventKind::Press => " ",
                KeyEventKind::Repeat => "+ ",
                KeyEventKind::Release => "- ",
            };
        }
        all
    }

    #[test]
    fn waits_for_the_end_of_a_sequence() {
        let mut waiting = Waiting::new();
        let start = waiting.last;
        assert_eq!(waiting.rest(start), None);
        waiting.add(b"a\x1b", start);
        assert!(waiting.is_ready(start));
        assert_eq!(keys(&mut waiting, start), "a ");
        assert!(!waiting.is_ready(start));
        assert_eq!(waiting.rest(start), Some(AT_ONCE));
        // It was an arrow.
        waiting.add(b"[A", start);
        assert_eq!(keys(&mut waiting, start), "Up ");
        // It is only the key Esc.
        waiting.add(b"\x1b", start);
        let later = start + AT_ONCE;
        assert!(!waiting.is_ready(start) && waiting.is_ready(later));
        assert_eq!(waiting.rest(later), Some(Duration::ZERO));
        assert_eq!(keys(&mut waiting, later), "Esc ");
        // Konsole sends only this byte too, but it tells when the key is let go of.
        waiting.add(b"\x1b\x1b[27;1:3u\x1b\x1b[24~", later);
        assert_eq!(keys(&mut waiting, later), "Esc Esc- Esc F12 ");
        // A letter that is cut.
        waiting.add(&"ё".as_bytes()[..1], later);
        assert_eq!(keys(&mut waiting, later), "");
        waiting.add(&"ё".as_bytes()[1..], later);
        assert_eq!(keys(&mut waiting, later), "ё ");
        assert!(waiting.bytes.is_empty());
    }

    #[test]
    fn leaves_out_what_is_not_a_key() {
        let mut waiting = Waiting::new();
        let start = waiting.last;
        // Answers to an agent that has just left the screen.
        waiting.add(
            b"\x1b[12;40R\x1b[?61;22c\x1b]11;rgb:0/0/0\x07x\x1b[I",
            start,
        );
        assert_eq!(keys(&mut waiting, start), "x ");
        // An Enter in a text that is pasted opens nothing.
        waiting.add(b"\x1b[200~a\r\x1b[201~\r", start);
        assert_eq!(keys(&mut waiting, start), "a Space Enter ");
        // A long text does not take long.
        waiting.add(&b"word ".repeat(100_000), start);
        let mut count = 0;
        while waiting.next(start).is_some() {
            count += 1;
        }
        assert_eq!(count, 500_000);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_held_enter_is_one() {
        let mut waiting = Waiting::new();
        let start = waiting.last;
        let mut enter = |sent: &[u8], ms| {
            let now = start + Duration::from_millis(ms);
            waiting.add(sent, now);
            keys(&mut waiting, now)
        };
        assert_eq!(enter(b"\r", 0), "Enter ");
        for ms in [600, 640, 680] {
            assert_eq!(enter(b"\r", ms), "Enter+ ");
        }
        // Konsole tells when it is let go of, and by then Shift may be up.
        assert_eq!(enter(b"\x1b[13;2u", 1000), "Enter ");
        assert_eq!(enter(b"\x1b[13;1:3u", 1080), "Enter- ");
        assert_eq!(enter(b"\x1b[13;2u", 1200), "Enter ");
        // Another one, however soon: Alt+Enter and then Enter.
        assert_eq!(enter(b"\x1b\r", 2000), "Enter ");
        assert_eq!(enter(b"\r", 2200), "Enter ");
        assert_eq!(enter(b"\r", 4000), "Enter ");
    }
}
