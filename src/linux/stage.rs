//! The terminal while chats have it.

use ratatui::crossterm::terminal;

use super::bell::Bell;
use crate::chat::write;
use crate::terminal::{DRAWN, RESET};

/// What the list asks of the terminal: to tell all keys apart, in the way of kitty, or in the one
/// of xterm, which tmux understands too, and to mark a text that is pasted. A terminal that does not
/// know this leaves it out.
pub const LIST: &str = "\x1b[>7u\x1b[>4;2m\x1b[?2004h";
/// Takes that back.
pub const NO_LIST: &str = "\x1b[<u\x1b[>4m\x1b[?2004l";

/// When it is dropped, the terminal is as it was before.
pub struct Stage(());

impl Stage {
    pub fn new(_bell: &Bell) -> Self {
        // The terminal itself remembers its title.
        write(b"\x1b[22;0t");
        Self(())
    }

    /// Makes room for a new agent: otherwise the last one would stay visible until this one draws
    /// something. The old text is not lost, it goes up, to where you can scroll: wherever the
    /// cursor is, this many new lines push away all that is above it. Not every terminal does that
    /// with `2J`.
    pub fn clear(&self) {
        let rows = terminal::size().map_or(0, |(_, rows)| rows);
        let lines = "\n".repeat(rows.saturating_sub(1).into());
        write(format!("{RESET}{lines}\x1b[H\x1b[J{DRAWN}").as_bytes());
    }

    /// From now on keys are for the list. It understands them however they are sent.
    pub fn give_back_keys(&self) {}
}

impl Drop for Stage {
    fn drop(&mut self) {
        write(format!("{RESET}\x1b[23;0t").as_bytes());
    }
}
