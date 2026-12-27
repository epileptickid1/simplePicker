//! A chat that is open here. Its agent runs in a holder, and while the chat is on the screen
//! everything goes from the terminal to the agent and back as it is.

use std::fs::{self, File};
use std::io::{self, PipeReader, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{iter, mem, thread};

use crate::bell::{Bell, Record};
use crate::console::Size;
use crate::hold::{self, Message};
use crate::launch;
use crate::session::{Agent, Session, comparable};
use crate::terminal::{self, DRAWN, Draft, Input, RESET};

/// How much goes to an agent at once: its console reads 4 KB.
const PIECE: usize = 4000;
/// Hiding a chat takes a few milliseconds. One that does not answer is not waited for.
const PATIENCE: Duration = Duration::from_secs(1);
/// The log of a new session may be created a little after you have left the chat.
const A_LITTLE: Duration = Duration::from_secs(5);

/// A chat to open.
pub struct New {
    pub agent: Agent,
    /// The session, `None` for a new one.
    pub id: Option<String>,
    pub command: launch::Command,
    /// No other window has this session open.
    pub is_only_here: bool,
}

pub struct Chat {
    /// Distinguishes it from the others that were open here.
    pub key: usize,
    /// `Alt` and this digit show it, for the tenth it is `Alt+0`. Later ones have none.
    pub number: Option<u8>,
    pub agent: Agent,
    /// The ID of the session. A new chat has none yet, and this is a name that no session has.
    pub id: String,
    pub is_new: bool,
    pub folder: PathBuf,
    pub opened: SystemTime,
    pub is_only_here: bool,
    /// The process of its console, see `console::host`.
    pub host: Option<u32>,
    pub visits: Visits,
    /// See `Draft`.
    pub draft: Draft,
    orders: File,
    screen: Arc<Screen>,
}

/// What the thread that listens to a holder knows.
struct Screen {
    is_shown: AtomicBool,
    /// Whether the agent has drawn on the alternate screen when its chat was hidden.
    is_alternate: AtomicBool,
}

/// Where and when you could have started sessions in a chat.
pub struct Visits {
    agent: Agent,
    folder: String,
    /// When it came to the screen and when it left it.
    times: Vec<(SystemTime, Option<SystemTime>)>,
}

impl Visits {
    pub fn start(&mut self) {
        self.times.push((SystemTime::now(), None));
    }

    /// The chat is not on the screen any more.
    pub fn end(&mut self) {
        if let Some((_, end @ None)) = self.times.last_mut() {
            *end = Some(SystemTime::now());
        }
    }

    /// If this session, which has just appeared, may have been started here, this is when the chat
    /// came to the screen before that.
    pub fn start_of(&self, session: &Session) -> Option<SystemTime> {
        if session.agent != self.agent || comparable(&session.cwd) != self.folder {
            return None;
        }
        let created = session.logs.last().and_then(|log| {
            let about = fs::metadata(&log.path).ok()?;
            about.created().ok()
        });
        // OpenCode has one file for all sessions.
        let started = match session.agent {
            Agent::OpenCode => session.updated,
            _ => created.unwrap_or(session.updated),
        };
        let is_in = |(start, end): &&(SystemTime, Option<SystemTime>)| {
            *start <= started && end.is_none_or(|end| started < end + A_LITTLE)
        };
        self.times.iter().rfind(is_in).map(|(start, _)| *start)
    }
}

/// What happens to a chat without you.
pub enum Event {
    /// See `Chat::host`.
    Started(u32),
    Hidden,
    /// If something went wrong, with a message for you.
    Ended(String),
}

impl Chat {
    /// Starts the agent. The chat has the screen from the beginning.
    pub fn open(
        key: usize,
        new: New,
        size: Size,
        tell: impl Fn(Event) + Send + 'static,
    ) -> io::Result<Self> {
        let holder = hold::start(new.agent, new.id.as_deref(), &new.command, size)?;
        let (orders, news) = holder
            .stdin
            .zip(holder.stdout)
            .ok_or(io::ErrorKind::BrokenPipe)?;
        let chat = Self::new(key, new, OwnedHandle::from(orders).into());
        let screen = chat.screen.clone();
        thread::spawn(move || listen(OwnedHandle::from(news).into(), &screen, tell));
        Ok(chat)
    }

    /// The chat of an agent that takes its orders from there.
    pub fn new(key: usize, new: New, orders: File) -> Self {
        let mut visits = Visits {
            agent: new.agent,
            folder: comparable(&new.command.folder),
            times: Vec::new(),
        };
        visits.start();
        Self {
            key,
            number: None,
            agent: new.agent,
            is_new: new.id.is_none(),
            id: new.id.unwrap_or_else(|| format!("new chat {key}")),
            folder: new.command.folder,
            opened: SystemTime::now(),
            is_only_here: new.is_only_here,
            host: None,
            visits,
            draft: Draft::default(),
            orders,
            screen: Arc::new(Screen {
                is_shown: AtomicBool::new(true),
                is_alternate: AtomicBool::new(false),
            }),
        }
    }

    pub fn is_shown(&self) -> bool {
        self.screen.is_shown.load(Ordering::Acquire)
    }

    pub fn is_alternate(&self) -> bool {
        self.screen.is_alternate.load(Ordering::Acquire)
    }

    /// This fails only when the chat has ended, and that is told separately.
    fn order(&mut self, order: Message) {
        let _ = order.send(&mut self.orders);
    }

    pub fn show(&mut self, size: Size) {
        self.visits.start();
        self.screen.is_shown.store(true, Ordering::Release);
        self.order(Message::Show(size));
    }

    pub fn resize(&mut self, size: Size) {
        self.order(Message::Size(size));
    }

    /// After this nothing of the chat gets to the screen.
    pub fn hide(&mut self, bell: &Bell) -> io::Result<()> {
        self.visits.end();
        self.order(Message::Hide(self.draft.said()));
        let end = Instant::now() + PATIENCE;
        while self.is_shown() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.screen.is_shown.store(false, Ordering::Release);
            }
            bell.wait_for_news(left)?;
        }
        Ok(())
    }

    /// The agent does not tell what session it has, but this one has just appeared.
    pub fn set_session(&mut self, id: &str) {
        id.clone_into(&mut self.id);
        self.is_new = false;
        self.order(Message::Session(id.to_owned()));
    }

    /// Ends the agent, whatever it is doing.
    pub fn close(&mut self) {
        self.order(Message::Close);
    }

    /// Passes on what has come from the terminal, only whole sequences.
    pub fn type_in(&mut self, parts: &[&str]) {
        let mut piece = Vec::with_capacity(PIECE);
        for part in parts {
            // Only a text can be that long, and it may be cut between any two letters.
            let is_long = part.len() > PIECE;
            for part in part.split_inclusive(|_| is_long) {
                if piece.len() + part.len() > PIECE {
                    self.order(Message::Input(mem::take(&mut piece)));
                }
                piece.extend(part.as_bytes());
            }
        }
        if !piece.is_empty() {
            self.order(Message::Input(piece));
        }
    }
}

/// Shows what the agent draws until it ends.
fn listen(mut news: PipeReader, screen: &Screen, tell: impl Fn(Event)) {
    let hidden = || screen.is_shown.store(false, Ordering::Release);
    loop {
        match Message::receive(&mut news) {
            Ok(Message::Picture(picture)) => {
                if screen.is_shown.load(Ordering::Acquire) {
                    write(&picture);
                }
            }
            Ok(Message::Started(host)) => tell(Event::Started(host)),
            Ok(Message::Hidden(is_alternate)) => {
                screen.is_alternate.store(is_alternate, Ordering::Release);
                hidden();
                tell(Event::Hidden);
            }
            Ok(Message::Ended(message)) => {
                hidden();
                return tell(Event::Ended(message));
            }
            // The others go the other way.
            Ok(_) => {}
            Err(_) => {
                hidden();
                return tell(Event::Ended("this chat has ended unexpectedly".to_owned()));
            }
        }
    }
}

/// If this fails, the terminal is gone, and this program too.
fn write(picture: &[u8]) {
    let mut screen = io::stdout().lock();
    let _ = screen.write_all(picture).and_then(|()| screen.flush());
}

/// The console while chats have it. Then it is as it was before.
pub struct Stage {
    modes: [(RawHandle, Option<u32>); 2],
    title: Vec<u16>,
}

impl Stage {
    pub fn new(bell: &Bell) -> Self {
        // Everything comes as the terminal sends it, also its answers to the agent. A change of
        // the size is reported too.
        const WINDOW_INPUT: u32 = 0x8;
        const EXTENDED_FLAGS: u32 = 0x80;
        const VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
        // Escape sequences are understood, and a line feed does only what it says.
        const OUTPUT: u32 = 0x1 | 0x2 | 0x4 | 0x8;
        let screen = io::stdout().as_raw_handle();
        let modes = [
            (
                bell.keys(),
                WINDOW_INPUT | EXTENDED_FLAGS | VIRTUAL_TERMINAL_INPUT,
            ),
            (screen, OUTPUT),
        ]
        .map(|(console, new)| {
            let mut old = 0;
            // SAFETY: `old` is valid for writing, a wrong handle only gives an error.
            let is_known = unsafe { GetConsoleMode(console, &mut old) } != 0;
            set_mode(console, new);
            (console, is_known.then_some(old))
        });
        let mut title = vec![0; 4096];
        // SAFETY: there is as much room as it is told.
        let len = unsafe { GetConsoleTitleW(title.as_mut_ptr(), title.len() as u32) };
        // With a zero at the end.
        title.truncate(len as usize + 1);
        Self { modes, title }
    }

    /// Makes room for a new agent: otherwise the last one would stay visible until this one draws
    /// something. In Windows the old text is not lost, it goes up, to where you can scroll.
    pub fn clear(&self) {
        write(format!("{RESET}\x1b[H\x1b[2J{DRAWN}").as_bytes());
    }
}

impl Stage {
    /// From now on keys are for the list, but the screen is still the one of the chat.
    pub fn give_back_keys(&self) {
        let (console, mode) = self.modes[0];
        if let Some(mode) = mode {
            set_mode(console, mode);
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        write(RESET.as_bytes());
        for (console, mode) in self.modes {
            if let Some(mode) = mode {
                set_mode(console, mode);
            }
        }
        // SAFETY: there is a zero at the end.
        unsafe { SetConsoleTitleW(self.title.as_ptr()) };
    }
}

fn set_mode(console: RawHandle, mode: u32) {
    // SAFETY: only numbers are passed, a wrong handle only gives an error.
    unsafe { SetConsoleMode(console, mode) };
}

/// What the terminal has sent and nobody has taken yet.
#[derive(Default)]
pub struct Typed {
    text: String,
    /// The first half of a letter that takes two places in UTF-16.
    half: Option<u16>,
}

impl Typed {
    pub fn add(&mut self, records: &[Record]) {
        let mut letters: Vec<u16> = self.half.take().into_iter().collect();
        for record in records {
            let Record {
                code,
                place,
                letter,
                state,
                ..
            } = record;
            match record.key() {
                // This is a key itself and not something that the terminal has sent: it was pressed
                // before the chat has got the console.
                Some(is_down) if *code != 0 => {
                    let is_down = u8::from(is_down);
                    let key = format!("\x1b[{code};{place};{letter};{is_down};{state};1_");
                    letters.extend(key.encode_utf16());
                }
                Some(true) => letters.push(*letter),
                _ => {}
            }
        }
        self.half = letters.pop_if(|last| (0xd800..0xdc00).contains(last));
        self.text += &String::from_utf16_lossy(&letters);
    }

    /// Takes everything except for the beginning of a sequence. With `is_all` that too.
    pub fn take(&mut self, is_all: bool) -> String {
        let mut rest = self.text.as_str();
        while !is_all && terminal::next(&mut rest).is_some() {}
        let rest = if is_all { 0 } else { rest.len() };
        let len = self.text.len() - rest;
        self.text.drain(..len).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// The parts of what was taken from `Typed`.
pub fn parts(mut typed: &str) -> impl Iterator<Item = Input<'_>> {
    iter::from_fn(move || {
        let part = terminal::next(&mut typed);
        part.or_else(|| {
            // For example the key Esc in an old terminal.
            let rest = mem::take(&mut typed);
            (!rest.is_empty()).then_some(Input::Other(rest))
        })
    })
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetConsoleMode(console: RawHandle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: RawHandle, mode: u32) -> i32;
    fn GetConsoleTitleW(title: *mut u16, len: u32) -> u32;
    fn SetConsoleTitleW(title: *const u16) -> i32;
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// What the terminal sends without a key.
    fn sent(text: &str) -> Vec<Record> {
        let letters = text.encode_utf16();
        letters
            .map(|letter| Record::of_key(0, 0, letter, 0, true))
            .collect()
    }

    #[test]
    fn puts_together_what_the_terminal_has_sent() {
        let mut typed = Typed::default();
        typed.add(&sent("привіт 🎉\x1b[1;1R\x1b[49;2"));
        assert_eq!(typed.take(false), "привіт 🎉\x1b[1;1R");
        assert!(!typed.is_empty());
        typed.add(&sent(";49;1;2;1_"));
        assert_eq!(typed.take(false), "\x1b[49;2;49;1;2;1_");
        assert!(typed.is_empty());
        // Only the key Esc in an old terminal.
        typed.add(&sent("\x1b"));
        assert_eq!(typed.take(false), "");
        assert_eq!(typed.take(true), "\x1b");
        // An emoji can be cut too.
        let emoji = sent("🎉");
        typed.add(&emoji[..1]);
        assert_eq!(typed.take(false), "");
        typed.add(&emoji[1..]);
        assert_eq!(typed.take(false), "🎉");
        // Keys that were pressed before the chat has got the console, and what is not a key.
        let mut records = vec![
            Record::of_key(13, 28, 13, 0, true),
            Record::of_key(13, 28, 13, 0, false),
            Record::default(),
        ];
        records.extend(sent("x"));
        // The end of a letter that is typed as a number.
        records.push(Record::of_key(0, 0, 0, 0, false));
        typed.add(&records);
        let keys = "\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_x";
        assert_eq!(typed.take(false), keys);
    }

    #[test]
    fn nothing_of_the_input_is_lost() {
        let text = "a\x1b[49;2;49;1;2;1_b\x1b[A\x1b[49;2";
        let parts: Vec<_> = parts(text)
            .map(|part| match part {
                Input::Key(_, text) | Input::Other(text) => text,
            })
            .collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn gives_the_agent_only_whole_sequences() {
        let new = New {
            agent: Agent::Claude,
            id: None,
            command: launch::new_chat(Path::new("agent"), Path::new("folder")),
            is_only_here: true,
        };
        let (mut orders, pipe) = io::pipe().unwrap();
        let mut chat = Chat::new(1, new, OwnedHandle::from(pipe).into());
        let key = "\x1b[49;2;49;1;2;1_";
        let long = "літера".repeat(1000);
        let mut parts = vec![key; 500];
        parts.extend([&*long, key]);
        let mut got = Vec::new();
        thread::scope(|scope| {
            // The pipe has less room than that.
            scope.spawn(move || {
                chat.type_in(&parts);
                chat.type_in(&[]);
            });
            while let Ok(Message::Input(piece)) = Message::receive(&mut orders) {
                assert!(!piece.is_empty() && piece.len() <= PIECE);
                let piece = String::from_utf8(piece).unwrap();
                let mut rest = piece.as_str();
                while terminal::next(&mut rest).is_some() {}
                assert_eq!(rest, "");
                got.push(piece);
            }
        });
        assert_eq!(got.len(), 6);
        assert_eq!(got.concat(), key.repeat(500) + &long + key);
    }
}
