//! Waits for keys and for the background threads at the same time, so that neither has to wait
//! for a timer. And takes the keys as the console reports them.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyModifiers};

use crate::terminal::{Press, Taken};

/// The background threads ring it when they have news.
pub struct Bell {
    event: OwnedHandle,
    /// The input of this console, whatever the standard input is.
    keys: File,
    /// The first half of a letter that takes two places in UTF-16.
    half: Mutex<Option<u16>>,
}

impl Bell {
    pub fn new() -> io::Result<Self> {
        let keys = File::options().read(true).write(true).open("CONIN$")?;
        // SAFETY: the pointers may be null, the new handle belongs to nobody else.
        let event = unsafe {
            let event = CreateEventW(ptr::null(), 0, 0, ptr::null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(event)
        };
        let half = Mutex::default();
        Ok(Self { event, keys, half })
    }

    /// If nobody waits now, the next wait ends at once.
    pub fn ring(&self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(self.event.as_raw_handle()) };
    }

    /// Waits until it rings, something is pressed or the time is up.
    pub fn wait(&self, limit: Duration) -> io::Result<()> {
        wait_for(
            &[self.event.as_raw_handle(), self.keys.as_raw_handle()],
            limit,
        )
    }

    /// Waits until it rings or the time is up.
    pub fn wait_for_news(&self, limit: Duration) -> io::Result<()> {
        wait_for(&[self.event.as_raw_handle()], limit)
    }

    /// The console that the keys come from.
    pub fn keys(&self) -> RawHandle {
        self.keys.as_raw_handle()
    }

    /// Takes what has come for a chat.
    pub fn take(&self) -> io::Result<Taken> {
        let records = self.records()?;
        let mut half = self.half.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Taken {
            text: text(&records, &mut half),
            is_size: records.iter().any(Record::is_size),
        })
    }

    /// The next key for the list. Whatever else has happened before it is left out.
    pub fn next(&self) -> io::Result<Option<Press>> {
        while let Some(record) = self.peek()? {
            // This takes one record. It does not tell the place of the key.
            let event = match event::poll(Duration::ZERO)? {
                true => Some(event::read()?),
                false => None,
            };
            let Some(is_down) = record.key() else {
                continue;
            };
            return Ok(Some(Press {
                place: record.place.into(),
                modifiers: record.modifiers(),
                is_down,
                is_sent: record.is_sent(),
                key: match event {
                    Some(Event::Key(key)) => Some(key),
                    _ => None,
                },
            }));
        }
        Ok(None)
    }

    /// Whether nothing waits to be taken.
    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.peek()?.is_none())
    }

    fn records(&self) -> io::Result<Vec<Record>> {
        let mut count = 0;
        // SAFETY: the handle is open and `count` is valid for writing.
        if unsafe { GetNumberOfConsoleInputEvents(self.keys(), &mut count) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut records = vec![Record::default(); count as usize];
        // Otherwise it would wait for the next one.
        if count > 0 {
            self.read(ReadConsoleInputW, &mut records)?;
        }
        Ok(records)
    }

    /// The next thing that has happened. It stays there.
    fn peek(&self) -> io::Result<Option<Record>> {
        let mut record = [Record::default()];
        let count = self.read(PeekConsoleInputW, &mut record)?;
        Ok((count > 0).then_some(record[0]))
    }

    /// Whether a key has been pressed, not counting Shift, Ctrl, Alt and the like. Everything stays
    /// there.
    pub fn is_pressed(&self) -> io::Result<bool> {
        const ONLY_WITH_OTHERS: [u16; 7] = [0x10, 0x11, 0x12, 0x14, 0x5b, 0x5c, 0x90];
        let mut records = [Record::default(); 32];
        let count = self.read(PeekConsoleInputW, &mut records)? as usize;
        Ok(records[..count].iter().any(|record| {
            let is_down = record.key() == Some(true) && !record.is_sent();
            is_down && !ONLY_WITH_OTHERS.contains(&record.code)
        }))
    }

    fn read(&self, read: ReadRecords, records: &mut [Record]) -> io::Result<u32> {
        let (len, mut count) = (records.len() as u32, 0);
        // SAFETY: `Record` has the layout of INPUT_RECORD, and there is room for as many of them
        // as it is told.
        match unsafe { read(self.keys(), records.as_mut_ptr(), len, &mut count) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(count),
        }
    }
}

fn wait_for(handles: &[RawHandle], limit: Duration) -> io::Result<()> {
    const WAIT_FAILED: u32 = u32::MAX;
    // One more: a wait that is cut to whole milliseconds would end too early.
    let limit = limit.as_millis() as u32 + 1;
    // SAFETY: the handles are open, and there are as many as it is told.
    let result =
        unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, limit) };
    match result {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// `INPUT_RECORD`. The rest is about a key and has a meaning only if `kind` says so.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Record {
    kind: u16,
    _gap: u16,
    is_down: i32,
    repeated: u16,
    code: u16,
    /// The number of the key on the keyboard.
    place: u16,
    /// A part of UTF-16.
    letter: u16,
    state: u32,
}

impl Record {
    #[cfg(test)]
    fn of_key(code: u16, place: u16, letter: u16, state: u32, is_down: bool) -> Self {
        Self {
            kind: 1,
            _gap: 0,
            is_down: is_down.into(),
            repeated: 1,
            code,
            place,
            letter,
            state,
        }
    }

    /// Whether it is about a key, and then whether that is down.
    fn key(&self) -> Option<bool> {
        (self.kind == 1).then_some(self.is_down != 0)
    }

    /// Whether it is a letter that the terminal has sent, without a key: from a text that is
    /// pasted or from an answer.
    fn is_sent(&self) -> bool {
        self.kind == 1 && self.code == 0
    }

    /// Whether the window has got another size.
    fn is_size(&self) -> bool {
        self.kind == 4
    }

    fn modifiers(&self) -> KeyModifiers {
        let mut all = KeyModifiers::NONE;
        all.set(KeyModifiers::ALT, self.state & 0x3 != 0);
        all.set(KeyModifiers::CONTROL, self.state & 0xc != 0);
        all.set(KeyModifiers::SHIFT, self.state & 0x10 != 0);
        all
    }
}

/// What the terminal has sent, as a text. A `half` of a letter waits for the other one.
fn text(records: &[Record], half: &mut Option<u16>) -> String {
    let mut letters: Vec<u16> = half.take().into_iter().collect();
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
    *half = letters.pop_if(|last| (0xd800..0xdc00).contains(last));
    String::from_utf16_lossy(&letters)
}

type ReadRecords = unsafe extern "system" fn(RawHandle, *mut Record, u32, *mut u32) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        security: *const u8,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> RawHandle;
    fn SetEvent(event: RawHandle) -> i32;
    fn GetNumberOfConsoleInputEvents(console: RawHandle, count: *mut u32) -> i32;
    fn ReadConsoleInputW(
        console: RawHandle,
        records: *mut Record,
        len: u32,
        count: *mut u32,
    ) -> i32;
    fn PeekConsoleInputW(
        console: RawHandle,
        records: *mut Record,
        len: u32,
        count: *mut u32,
    ) -> i32;
    fn WaitForMultipleObjects(
        count: u32,
        handles: *const RawHandle,
        wait_all: i32,
        milliseconds: u32,
    ) -> u32;
}

#[cfg(test)]
mod tests {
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
        let mut half = None;
        let mut text = |records: &[Record]| text(records, &mut half);
        assert_eq!(text(&sent("привіт 🎉\x1b[1;1R")), "привіт 🎉\x1b[1;1R");
        // An emoji can be cut.
        let emoji = sent("🎉");
        assert_eq!(text(&emoji[..1]), "");
        assert_eq!(text(&emoji[1..]), "🎉");
        // Keys that were pressed before the chat has got the console, and what is not a key.
        let mut records = vec![
            Record::of_key(13, 28, 13, 0, true),
            Record::of_key(13, 28, 13, 0, false),
            Record::default(),
        ];
        records.extend(sent("x"));
        // The end of a letter that is typed as a number.
        records.push(Record::of_key(0, 0, 0, 0, false));
        let keys = "\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_x";
        assert_eq!(text(&records), keys);
    }

    #[test]
    fn tells_what_else_is_pressed() {
        const ALT: KeyModifiers = KeyModifiers::ALT;
        const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
        for (state, expected) in [
            (0, KeyModifiers::NONE),
            (1, ALT),
            (2, ALT),
            (4, CONTROL),
            (8 | 0x10, CONTROL | KeyModifiers::SHIFT),
            // AltGr. The locks do not count.
            (1 | 8 | 0x20 | 0x80, ALT | CONTROL),
        ] {
            let key = Record::of_key(49, 2, 0, state, true);
            assert_eq!(key.modifiers(), expected, "{state}");
        }
    }
}
