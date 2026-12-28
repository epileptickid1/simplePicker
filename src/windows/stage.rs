//! The console of the terminal while chats have it.

use std::io;
use std::os::windows::io::{AsRawHandle, RawHandle};

use super::bell::Bell;
use crate::chat::write;
use crate::terminal::{DRAWN, RESET};

/// What the list asks of the terminal, and how it takes that back. Windows tells about all keys
/// anyway.
pub const LIST: &str = "";
pub const NO_LIST: &str = "";

/// When it is dropped, the console is as it was before.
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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetConsoleMode(console: RawHandle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: RawHandle, mode: u32) -> i32;
    fn GetConsoleTitleW(title: *mut u16, len: u32) -> u32;
    fn SetConsoleTitleW(title: *const u16) -> i32;
}
