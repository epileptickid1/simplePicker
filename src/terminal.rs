//! What agents and the terminal say to each other between the text and the keys.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use std::{env, str};

use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

use crate::{kernels, search};

/// Columns and rows.
pub type Size = (u16, u16);

const ESC: u8 = 0x1b;
/// A sequence longer than this is not waited for: it is a picture or something else that is of no
/// interest here.
const LONGEST: usize = 64 * 1024;

/// The parts of `RESET` that are not the same everywhere: what ends a sequence that was cut, and
/// the way to the main screen. It moves the cursor to where it was saved, even if this is the main
/// one already.
#[cfg(windows)]
macro_rules! part {
    (end) => {
        "\x18"
    };
    (leave_alternate) => {
        "\x1b[?1049l"
    };
}
/// Konsole would show a sign for the end above, and tmux saves the cursor only on the way to the
/// alternate screen.
#[cfg(not(windows))]
macro_rules! part {
    (end) => {
        "\x1b\\"
    };
    (leave_alternate) => {
        "\x1b[?1049h\x1b[?1049l"
    };
}

/// Takes back whatever an agent may have asked of the terminal, also in the middle of a sequence.
/// After it the terminal keeps the old picture for a moment, so that it does not flicker before
/// there is a new one: `DRAWN` ends that, and agents do it too.
pub const RESET: &str = concat!(
    part!(end),
    "\x1b[?2026h",
    // The keyboard protocol of kitty, separately for both screens.
    "\x1b[<99u\x1b7",
    part!(leave_alternate),
    "\x1b[<99u\x1b[>4m",
    "\x1b[?1;5;9;66;1000;1002;1003;1004;1005;1006;1015;1016;2004;2031;2048;9001l",
    "\x1b[?7;25;1007h\x1b>\x1b[4l\x1b[0 q\x1b]9;4;0;0\x07",
    // The whole screen scrolls. This moves the cursor too.
    "\x1b7\x1b[r\x1b8\x1b[m\x1b(B\x0f",
);
pub const DRAWN: &str = "\x1b[?2026l";
/// The part of `RESET` that brings back the main screen.
pub const LEAVE_ALTERNATE: &str = part!(leave_alternate);

/// The length of the escape sequence these bytes start with. `None` if it goes on after them.
fn sequence(bytes: &[u8]) -> Option<usize> {
    let end = |is_end: fn(&u8) -> bool| bytes[2..].iter().position(is_end).map(|end| end + 3);
    match bytes.get(1)? {
        b'[' => end(|b| matches!(b, 0x40..=0x7e)),
        b']' | b'P' | b'X' | b'^' | b'_' => {
            let end = end(|b| matches!(*b, 0x07 | ESC))?;
            match bytes[end - 1] {
                // The second byte of the end.
                ESC => bytes.get(end).map(|_| end + 1),
                _ => Some(end),
            }
        }
        // Some terminals send arrows and `F1` like this.
        b'O' => bytes.get(2).map(|_| 3),
        b' '..=b'/' => end(|b| matches!(b, 0x30..=0x7e)),
        // The first one was only the key Esc.
        &ESC => Some(1),
        _ => Some(2),
    }
}

/// What an agent has asked of the terminal. When its chat comes back to the screen, the terminal
/// is told all of it again.
#[derive(Default)]
pub struct Asked {
    /// The beginning of a sequence that was cut.
    cut: Vec<u8>,
    pub is_alternate: bool,
    modes: BTreeMap<u16, bool>,
    /// What the keyboard is to report, for the main and for the alternate screen. The last one
    /// counts. <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>
    keyboard: [Vec<u16>; 2],
    /// The last ones of their kind: the keypad, `modifyOtherKeys`, the shape of the cursor,
    /// the title and the progress.
    last: [Vec<u8>; 5],
}

impl Asked {
    /// Looks through what the agent draws. Returns the answers to questions that every terminal
    /// answers: a hidden chat has none.
    pub fn see(&mut self, drawn: &[u8]) -> Vec<u8> {
        let mut answers = Vec::new();
        let joined;
        let mut rest = drawn;
        if !self.cut.is_empty() {
            joined = [&self.cut, drawn].concat();
            self.cut.clear();
            rest = &joined;
        }
        while let Some(start) = kernels::find_byte(rest, ESC) {
            rest = &rest[start..];
            let Some(len) = sequence(rest) else {
                if rest.len() < LONGEST {
                    self.cut = rest.to_vec();
                    break;
                }
                rest = &rest[1..];
                continue;
            };
            let (sequence, after) = rest.split_at(len);
            answers.extend(self.learn(sequence));
            rest = after;
        }
        answers
    }

    fn learn(&mut self, sequence: &[u8]) -> &'static [u8] {
        let number = |text: &[u8]| str::from_utf8(text).ok()?.parse::<u16>().ok();
        let keyboard = &mut self.keyboard[usize::from(self.is_alternate)];
        let last = match sequence {
            [ESC, b'[', b'?', modes @ .., end @ (b'h' | b'l')] => {
                let is_on = *end == b'h';
                for mode in modes.split(|b| *b == b';').filter_map(number) {
                    match mode {
                        47 | 1047 | 1049 => self.is_alternate = is_on,
                        // It is over as soon as a picture is complete.
                        2026 => {}
                        _ => drop(self.modes.insert(mode, is_on)),
                    }
                }
                return b"";
            }
            [ESC, b'[', b'>', flags @ .., b'u'] => {
                keyboard.push(number(flags).unwrap_or(0));
                return b"";
            }
            [ESC, b'[', b'<', count @ .., b'u'] => {
                let left = keyboard.len();
                keyboard.truncate(left.saturating_sub(number(count).unwrap_or(1).into()));
                return b"";
            }
            [ESC, b'[', b'=', flags @ .., b'u'] => {
                let mut parts = flags.split(|b| *b == b';');
                let flags = parts.next().and_then(number).unwrap_or(0);
                let now = keyboard.pop().unwrap_or(0);
                keyboard.push(match parts.next().and_then(number) {
                    Some(2) => now | flags,
                    Some(3) => now & !flags,
                    _ => flags,
                });
                return b"";
            }
            // The place of the cursor. The console asks for it after every change of the size,
            // and until it is told the agent stands still.
            b"\x1b[6n" => return b"\x1b[1;1R",
            // What kind of a terminal it is.
            b"\x1b[c" | b"\x1b[0c" => return b"\x1b[?61;22c",
            b"\x1bc" => {
                *self = Self::default();
                return b"";
            }
            [ESC, b'=' | b'>'] => 0,
            [ESC, b'[', b'>', b'4', .., b'm'] => 1,
            [ESC, b'[', .., b' ', b'q'] => 2,
            [ESC, b']', b'0' | b'2', b';', ..] => 3,
            [ESC, b']', b'9', b';', b'4', b';', ..] => 4,
            _ => return b"",
        };
        self.last[last] = sequence.to_vec();
        b""
    }

    /// Whether the agent wants to know if its window has the focus.
    pub fn wants_focus(&self) -> bool {
        self.modes.get(&1004) == Some(&true)
    }

    /// Tells it to the terminal, whatever is there now. After it the screen is empty, and the agent
    /// has to draw.
    pub fn again(&self) -> Vec<u8> {
        let [main, alternate] = &self.keyboard;
        let keyboard = |flags: &[u16]| -> String {
            let push = |flags| format!("\x1b[>{flags}u");
            flags.iter().map(push).collect()
        };
        let mut all = RESET.to_owned() + &keyboard(main);
        if self.is_alternate {
            all += "\x1b[?1049h";
            all += &keyboard(alternate);
        }
        // Not `2J`: Windows Terminal would keep a copy of the old screen each time.
        all += "\x1b[H\x1b[J";
        for (mode, is_on) in &self.modes {
            all += &format!("\x1b[?{mode}{}", if *is_on { 'h' } else { 'l' });
        }
        // The end of the last one is still to come.
        [all.into_bytes(), self.last.concat(), self.cut.clone()].concat()
    }
}

/// What has come from the terminal for a chat.
#[derive(Debug, Default)]
pub struct Taken {
    pub text: String,
    /// The window has got another size.
    pub is_size: bool,
}

/// A key as the list gets it.
#[derive(Clone, Copy, Debug)]
pub struct Press {
    /// See `hot_key`.
    pub place: u32,
    pub modifiers: KeyModifiers,
    pub is_down: bool,
    /// It may be a part of an answer to an agent: the terminal has sent it without a key.
    pub is_sent: bool,
    /// `None` if it means nothing for the list.
    pub key: Option<KeyEvent>,
}

/// The keys that belong to simplePicker everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotKey {
    /// `Alt+1` … `Alt+0`, the last one is the tenth.
    Chat(u8),
    /// The key before `1` together with `Alt`, or `F12`.
    List,
}

/// `place` is the number of the key on the keyboard, whatever the layout. AltGr is not `Alt`.
pub fn hot_key(place: u32, alt: bool, others: bool) -> Option<HotKey> {
    match (place, alt, others) {
        (2..=11, true, false) => Some(HotKey::Chat(place as u8 - 1)),
        (41, true, false) | (88, false, false) => Some(HotKey::List),
        _ => None,
    }
}

/// Tells a new press of a hot key from one that is held down: otherwise the list and the chat would
/// take turns.
#[derive(Clone, Default)]
pub struct Held {
    /// The place of the key, and until when a press is only a repeated one.
    last: Option<(u32, Instant)>,
    /// This terminal tells when a key is let go of.
    is_told: bool,
}

impl Held {
    /// The key on this place is down. Returns whether this is a new press.
    pub fn press(&mut self, place: u32, now: Instant) -> bool {
        // Not every terminal tells when a key is let go of. But a held one is repeated: after half
        // a second for the first time (0.6 s in KDE, 0.66 s in X11), or after a whole one if you
        // have set it so, and then many times in a second. The list may be moving meanwhile.
        const FIRST: Duration = Duration::from_millis(if cfg!(windows) { 600 } else { 750 });
        const FIRST_AT_MOST: Duration = Duration::from_millis(1200);
        const NEXT: Duration = Duration::from_millis(300);
        let is_held = matches!(self.last, Some((held, until)) if held == place && now < until);
        let limit = match (is_held, self.is_told) {
            (true, _) => NEXT,
            (false, true) => FIRST_AT_MOST,
            (false, false) => FIRST,
        };
        self.last = Some((place, now + limit));
        !is_held
    }

    pub fn release(&mut self, place: u32) {
        self.is_told = true;
        self.last = self.last.filter(|(held, _)| *held != place);
    }
}

/// What a record of the console says about the other keys: whether there is `Alt`, and whether
/// there is `Ctrl` or `Shift`.
pub fn modifiers(state: u32) -> (bool, bool) {
    (state & 0x3 != 0, state & 0x1c != 0)
}

/// What the terminal sends for the agent, one sequence or a text between two.
#[derive(Debug, PartialEq, Eq)]
pub enum Input<'a> {
    Key(Key, &'a str),
    /// A text that was pasted, the mouse, an answer to the agent.
    Other(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub hot: Option<HotKey>,
    /// See `hot_key`, zero if it is not known.
    pub place: u32,
    pub is_enter: bool,
    pub is_down: bool,
    /// What it types, `\r` for Enter and `\x03` for Ctrl+C.
    pub letter: Option<char>,
}

/// Takes the next part of the input. `None` if there is nothing or only the beginning of one.
pub fn next<'a>(input: &mut &'a str) -> Option<Input<'a>> {
    let len = match input.find('\x1b') {
        _ if input.is_empty() => return None,
        // Alt and a letter. Outside of ASCII it is more than two bytes, and with some signs sequences
        // begin that nobody types.
        Some(0) => match input.chars().nth(1) {
            Some(c) if !c.is_ascii() || (' '..='/').contains(&c) => 1 + c.len_utf8(),
            _ => sequence(input.as_bytes())?,
        },
        Some(text) => text,
        None => input.len(),
    };
    let (part, rest) = input.split_at(len);
    *input = rest;
    Some(match key(part, *IS_KONSOLE) {
        Some(key) => Input::Key(key, part),
        None => Input::Other(part),
    })
}

/// The place of the key with this letter. On an English keyboard, or on a Russian one.
fn place(letter: char) -> u32 {
    let digit = "1234567890".find(letter);
    match search::latin_key(letter) {
        '`' => 41,
        _ => digit.map_or(0, |n| n as u32 + 2),
    }
}

/// The same if the terminal tells only the letter. The key before `1` has an apostrophe on
/// a Ukrainian keyboard.
fn place_by_letter(letter: char) -> u32 {
    place(if letter == '\'' { '`' } else { letter })
}

/// Konsole tells the place of another key, for example that of `9` for `1` and of `` ` `` for `f`.
static IS_KONSOLE: LazyLock<bool> =
    LazyLock::new(|| !cfg!(test) && env::var_os("KONSOLE_VERSION").is_some());

/// Terminals report keys in one of two ways: as Windows does, or, if the agent has asked for it,
/// as kitty does. Both tell the place of a key.
fn key(sequence: &str, is_konsole: bool) -> Option<Key> {
    // Old terminals know neither, there only the letter is known.
    if let Some(Ok(letter)) = sequence.strip_prefix('\x1b').map(str::parse) {
        let place = place_by_letter(letter);
        let hot = hot_key(place, true, false)?;
        return Some(Key {
            hot: Some(hot),
            place,
            is_enter: false,
            is_down: true,
            letter: None,
        });
    }
    let body = sequence.strip_prefix("\x1b[")?;
    let end = body.chars().next_back()?;
    // Fields of numbers, an empty number is left out.
    let mut fields = body[..body.len() - end.len_utf8()]
        .split(';')
        .map(|field| field.split(':').map(|number| number.parse::<u32>().ok()));
    let mut field = || fields.next().map(Iterator::collect::<Vec<_>>);
    // <https://github.com/microsoft/terminal/blob/main/doc/specs/%234999%20-%20Improved%20keyboard%20handling%20in%20Conpty.md>
    if end == '_' {
        let mut number = || field()?.first().copied()?;
        let (code, place, letter) = (number()?, number()?, number()?);
        let (is_down, state) = (number()? != 0, number()?);
        let (alt, others) = modifiers(state);
        // With AltGr there is Ctrl too. Enter with another key is not the end of a message.
        let is_letter = match letter {
            13 => !alt && !others,
            _ => !alt || others,
        };
        return Some(Key {
            hot: hot_key(place, alt, others),
            place,
            is_enter: code == 13,
            is_down,
            letter: char::from_u32(letter).filter(|_| is_letter && letter != 0),
        });
    }
    let mut codes = field()?;
    let number = |fields: &[Option<u32>], n: usize| fields.get(n).copied().flatten();
    let state = field().unwrap_or_default();
    let mut code = number(&codes, 0)?;
    // <https://invisible-island.net/xterm/modified-keys.html>
    let is_xterm = (end, code) == ('~', 27);
    if is_xterm {
        codes = field()?;
        code = number(&codes, 0)?;
    }
    let end = if is_xterm { 'u' } else { end };
    let place = match end {
        _ if is_xterm => place_by_letter(char::from_u32(code)?),
        'u' => {
            let letter = char::from_u32(code)?;
            // The third one is the letter on the same place of an English keyboard.
            match number(&codes, 2).filter(|_| !is_konsole) {
                Some(english) => place(char::from_u32(english)?),
                None if cfg!(windows) => place(letter),
                // Not every terminal on Linux tells it.
                None => place_by_letter(letter),
            }
        }
        '~' if code == 24 => 88,
        _ => return None,
    };
    // The first two bits after subtracting one are Shift and Alt, after six more there are only
    // Caps Lock and Num Lock.
    let modifiers = number(&state, 0).unwrap_or(1).saturating_sub(1) & 0x3f;
    let letter = char::from_u32(code).filter(|_| end == 'u');
    let letter = match (modifiers, letter) {
        (0, letter) => letter,
        (1, letter) => letter.filter(|c| !c.is_control()),
        (4, Some(c)) if search::latin_key(c) == 'c' => Some('\x03'),
        _ => None,
    };
    Some(Key {
        hot: hot_key(place, modifiers & 2 != 0, modifiers & !2 != 0),
        place,
        is_enter: end == 'u' && code == 13,
        // One is a press, two is a repeated one.
        is_down: number(&state, 1) != Some(3),
        letter,
    })
}

/// What has become of your messages in a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// There were none.
    Nothing,
    Sent,
    /// The last one is only typed.
    Unsent,
}

/// Finds out whether there is something typed that is not sent yet. It does not know what an agent
/// does with its keys, so it may be wrong: then a chat stays open for nothing.
#[derive(Default)]
pub struct Draft {
    letters: usize,
    is_sent: bool,
    is_pasting: bool,
}

impl Draft {
    pub fn see(&mut self, input: &Input) {
        match *input {
            Input::Key(key, _) if key.is_down => key.letter.into_iter().for_each(|c| self.add(c)),
            Input::Key(..) => {}
            Input::Other("\x1b[200~") => self.is_pasting = true,
            Input::Other("\x1b[201~") => self.is_pasting = false,
            Input::Other(text) if text.starts_with('\x1b') => {}
            Input::Other(text) => text.chars().for_each(|c| self.add(c)),
        }
    }

    fn add(&mut self, letter: char) {
        match letter {
            '\r' | '\x03' if !self.is_pasting => {
                self.letters = 0;
                self.is_sent |= letter == '\r';
            }
            _ if letter.is_control() => {}
            _ => self.letters += 1,
        }
    }

    pub fn said(&self) -> Said {
        match self.letters {
            // One letter is only an answer to a question of the agent.
            0 | 1 if self.is_sent => Said::Sent,
            0 | 1 => Said::Nothing,
            _ => Said::Unsent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).replace('\x1b', "^")
    }

    /// What is told to the terminal again after an agent has drawn this.
    fn again(drawn: &str) -> String {
        let mut asked = Asked::default();
        assert_eq!(text(&asked.see(drawn.as_bytes())), "");
        // It does not matter where the pieces end.
        let mut slowly = Asked::default();
        for byte in drawn.bytes() {
            slowly.see(&[byte]);
        }
        let again = text(&asked.again());
        assert_eq!(again, text(&slowly.again()));
        let reset = text(RESET.as_bytes());
        again.strip_prefix(&reset).unwrap().to_owned()
    }

    #[test]
    fn remembers_what_the_agent_has_asked_for() {
        assert_eq!(again("just a text, привіт"), "^[H^[J");
        // Like Claude Code: it asks for the keys on both screens.
        assert_eq!(
            again(
                "\x1b[?9001h\x1b[?1004h\x1b[?2004h\x1b[<u\x1b[>5u\x1b[>4;2m\x1b[?1049h\x1b[<u\
                \x1b[>5u\x1b[?1000;1006h\x1b[?25l\x1b[?2026htext\x1b[?2026l\x1b]0;one\x07"
            ),
            "^[>5u^[?1049h^[>5u^[H^[J^[?25l^[?1000h^[?1004h^[?1006h^[?2004h^[?9001h\
            ^[>4;2m^]0;one\x07"
        );
        // The rest of a sequence that was cut comes after this.
        assert_eq!(again("text\x1b[38;2;1"), "^[H^[J^[38;2;1");
        // Only the last one of a kind counts.
        assert_eq!(
            again(
                "\x1b]0;one\x1b\\\x1b]2;два\x1b\\\x1b]9;4;3;0\x07\x1b[2 q\x1b[6 q\x1b=\x1b>\
                \x1b[?25l\x1b[?25h"
            ),
            "^[H^[J^[?25h^>^[6 q^]2;два^\\^]9;4;3;0\x07"
        );
    }

    #[test]
    fn follows_the_levels_of_the_keyboard() {
        for (drawn, keyboard) in [
            ("\x1b[>1u\x1b[>5u", "^[>1u^[>5u"),
            ("\x1b[>1u\x1b[>5u\x1b[<u", "^[>1u"),
            ("\x1b[>1u\x1b[>5u\x1b[<9u", ""),
            ("\x1b[>1u\x1b[=4;2u", "^[>5u"),
            ("\x1b[>7u\x1b[=2;3u", "^[>5u"),
            ("\x1b[>1u\x1b[=8u", "^[>8u"),
            // After the alternate screen the level of the main one is back.
            ("\x1b[>1u\x1b[?1049h\x1b[>5u\x1b[?1049l", "^[>1u"),
            ("\x1b[>1u\x1b[?1049h\x1bc", ""),
        ] {
            assert_eq!(again(drawn), format!("{keyboard}^[H^[J"), "{drawn:?}");
        }
    }

    #[test]
    fn answers_only_what_a_terminal_would() {
        let mut asked = Asked::default();
        assert_eq!(asked.see(b"text\x1b[6"), b"");
        assert_eq!(asked.see(b"n\x1b[c\x1b[5m"), b"\x1b[1;1R\x1b[?61;22c");
        assert_eq!(asked.see(b"\x1b]11;?\x07\x1b[?6n\x1b[>c"), b"");
    }

    #[test]
    fn does_not_keep_long_pictures() {
        let mut asked = Asked::default();
        asked.see(b"\x1bPq");
        for _ in 0..100 {
            asked.see(&[b'~'; 1000]);
        }
        assert!(asked.cut.len() < LONGEST);
        asked.see(b"\x1b\\\x1b[?25l");
        assert!(text(&asked.again()).ends_with("^[H^[J^[?25l"));
    }

    #[test]
    fn a_reset_takes_everything_back() {
        // Everything is off then, except for the modes that are on by themselves.
        let mut asked = Asked::default();
        asked.see(b"\x1b[>5u\x1b[?1049h\x1b[>5u\x1b[?1;25;1000;1006;2004h\x1b[?7l\x1b[6 q");
        asked.see(RESET.as_bytes());
        assert!(!asked.is_alternate);
        assert!(asked.keyboard.iter().all(Vec::is_empty));
        let on: Vec<_> = asked.modes.iter().filter(|(_, is_on)| **is_on).collect();
        assert_eq!(on, [(&7, &true), (&25, &true), (&1007, &true)]);
    }

    fn keys(mut input: &str) -> Vec<Input<'_>> {
        let parts = std::iter::from_fn(|| next(&mut input)).collect();
        assert_eq!(input, "");
        parts
    }

    fn hot(input: &str) -> Option<HotKey> {
        match keys(input)[..] {
            [Input::Key(key, _)] => key.hot,
            _ => panic!("{input:?} is not a key"),
        }
    }

    #[test]
    fn finds_hot_keys_by_their_place() {
        use HotKey::{Chat, List};
        for (input, expected) in [
            // As Windows reports them: `1`, `0`, `ё`, the same in an English and in a Ukrainian
            // layout, F12.
            ("\x1b[49;2;49;1;2;1_", Some(Chat(1))),
            ("\x1b[48;11;48;1;1;1_", Some(Chat(10))),
            ("\x1b[192;41;1105;1;2;1_", Some(List)),
            ("\x1b[192;41;96;1;2;1_", Some(List)),
            ("\x1b[192;41;39;1;34;1_", Some(List)),
            ("\x1b[123;88;0;1;0;1_", Some(List)),
            // Without Alt, with Shift, with AltGr, and `'` on its own place.
            ("\x1b[49;2;49;1;0;1_", None),
            ("\x1b[49;2;33;1;18;1_", None),
            ("\x1b[49;2;185;1;9;1_", None),
            ("\x1b[222;40;39;1;2;1_", None),
            ("\x1b[123;88;0;1;16;1_", None),
            // As kitty reports them.
            ("\x1b[49;3u", Some(Chat(1))),
            ("\x1b[48;3:1u", Some(Chat(10))),
            ("\x1b[38::49;3u", Some(Chat(1))),
            ("\x1b[96;3u", Some(List)),
            ("\x1b[1105::96;3u", Some(List)),
            ("\x1b[39::96;131u", Some(List)),
            ("\x1b[24~", Some(List)),
            ("\x1b[24;1:1~", Some(List)),
            // As old terminals report them.
            ("\x1b1", Some(Chat(1))),
            ("\x1b0", Some(Chat(10))),
            ("\x1b`", Some(List)),
            ("\x1bё", Some(List)),
            // In a Ukrainian layout, the second one from Alacritty.
            ("\x1b'", Some(List)),
            ("\x1b[39;3u", (!cfg!(windows)).then_some(List)),
            // From xterm and tmux.
            ("\x1b[27;3;49~", Some(Chat(1))),
            ("\x1b[27;3;39~", Some(List)),
            ("\x1b[27;5;49~", None),
            ("\x1b[49;4u", None),
            ("\x1b[49;7u", None),
            ("\x1b[49u", None),
            ("\x1b[24;2~", None),
        ] {
            assert_eq!(hot(input), expected, "{input:?}");
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn does_not_believe_konsole() {
        use HotKey::{Chat, List};
        // `1`, `0`, the key before `1` in three layouts, and `f` in two.
        for (input, expected) in [
            ("\x1b[49::57;3u", Some(Chat(1))),
            ("\x1b[48::114;3u", Some(Chat(10))),
            ("\x1b[96::110;3u", Some(List)),
            ("\x1b[1105::110;3u", Some(List)),
            ("\x1b[39::110;3u", Some(List)),
            ("\x1b[102::96;3u", None),
            ("\x1b[1072::96;3u", None),
        ] {
            let hot = key(input, true).unwrap().hot;
            assert_eq!(hot, expected, "{input:?}");
        }
    }

    #[test]
    fn a_held_key_is_one_press() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut held = Held::default();
        assert!(held.press(41, at(0)));
        for repeated in (500..1000).step_by(33) {
            assert!(!held.press(41, at(repeated)));
        }
        assert!(held.press(2, at(1010)), "another key");
        // Nobody has told that it was let go of, but a held key would be repeated sooner.
        assert!(held.press(2, at(1770)));
        assert!(!held.press(2, at(2000)));
        assert!(held.press(2, at(2400)));
        held.release(41);
        assert!(!held.press(2, at(2420)));
        held.release(2);
        assert!(held.press(2, at(2430)));
        // This terminal tells it, so it is held until then, even if it is repeated late.
        assert!(!held.press(2, at(3500)));
        assert!(!held.press(2, at(3700)));
        // The release has got lost.
        assert!(held.press(2, at(4100)));
    }

    #[test]
    fn knows_what_is_not_sent_yet() {
        let is_there = |text: &str| {
            let mut draft = Draft::default();
            let mut rest = text;
            while let Some(part) = next(&mut rest) {
                draft.see(&part);
            }
            draft.said() == Said::Unsent
        };
        let keys = |keys: &[(u32, u32)]| -> String {
            let key = |(letter, state)| {
                format!("\x1b[0;0;{letter};1;{state};1_\x1b[0;0;{letter};0;{state};1_")
            };
            keys.iter().copied().map(key).collect()
        };
        for (text, expected) in [
            // An old terminal.
            ("", false),
            ("hi", true),
            ("1", false),
            ("hi\r", false),
            ("hi\rok", true),
            ("hi\x03", false),
            ("\x1b[A\x1b[B\x1b[I\x1b[<0;10;20M\x1b[12;40R", false),
            ("\x1b[200~two\rlines\r\x1b[201~", true),
            ("\x1b[200~two\rlines\r\x1b[201~\r", false),
            // Kitty.
            ("\x1b[1092::97u\x1b[1092::97u", true),
            ("hi\x1b[13u", false),
            ("hi\x1b[13;2u", true),
            ("hi\x1b[99;5u", false),
            ("hi\x1b[1089::99;5u", false),
            ("\x1b[111;5u\x1b[111;5u\x1b[98;3u\x1b[98;3u", false),
        ] {
            assert_eq!(is_there(text), expected, "{text:?}");
        }
        let mut draft = Draft::default();
        draft.see(&Input::Other("\x1b[A\x03"));
        assert_eq!(draft.said(), Said::Nothing);
        draft.see(&Input::Other("hi\r"));
        draft.see(&Input::Other("\x03"));
        assert_eq!(draft.said(), Said::Sent);
        // Windows: letters, Enter, Shift+Enter, Ctrl+C, Ctrl+O, Alt+B and one with AltGr.
        let hi = [(1080, 0), (72, 0x10)];
        assert!(is_there(&keys(&hi)));
        assert!(!is_there(&keys(&[hi[0], hi[1], (13, 0)])));
        assert!(is_there(&keys(&[hi[0], hi[1], (13, 0x10)])));
        assert!(!is_there(&keys(&[hi[0], hi[1], (3, 8)])));
        assert!(!is_there(&keys(&[
            (15, 8),
            (15, 8),
            (98, 2),
            (98, 2),
            (0, 0)
        ])));
        assert!(is_there(&keys(&[(8364, 9), (8364, 9)])));
    }

    #[test]
    fn tells_presses_from_releases() {
        let key = |input| match keys(input)[..] {
            [Input::Key(key, _)] => (key.is_enter, key.is_down),
            _ => panic!("{input:?} is not a key"),
        };
        assert_eq!(key("\x1b[13;28;13;1;0;1_"), (true, true));
        assert_eq!(key("\x1b[13;28;13;0;0;1_"), (true, false));
        assert_eq!(key("\x1b[13;1:2u"), (true, true));
        assert_eq!(key("\x1b[13;1:3u"), (true, false));
        assert_eq!(key("\x1b[65;30;97;1;0;1_"), (false, true));
    }

    #[test]
    fn leaves_everything_else_as_it_is() {
        use Input::Other;
        assert_eq!(
            keys("\x1b[200~привіт\x1b[201~\x1b[<64;20;10M\x1b[1;1R\x1b]11;rgb:1/2/3\x1b\\"),
            [
                Other("\x1b[200~"),
                Other("привіт"),
                Other("\x1b[201~"),
                Other("\x1b[<64;20;10M"),
                Other("\x1b[1;1R"),
                Other("\x1b]11;rgb:1/2/3\x1b\\"),
            ]
        );
        assert_eq!(
            keys("\x1bї\x1b[Ax"),
            [Other("\x1bї"), Other("\x1b[A"), Other("x")]
        );
        // Not everything that ends like a key is one.
        assert_eq!(keys("\x1b[_\x1b[3~"), [Other("\x1b[_"), Other("\x1b[3~")]);
    }

    #[test]
    fn waits_for_the_end_of_a_sequence() {
        for start in ["\x1b", "\x1b[49;2", "\x1b]11;rgb", "\x1b]11;x\x1b"] {
            let mut input = start;
            assert_eq!(next(&mut input), None);
            assert_eq!(input, start);
        }
        let mut input = "text\x1b[1";
        assert_eq!(next(&mut input), Some(Input::Other("text")));
        assert_eq!(next(&mut input), None);
        assert_eq!(input, "\x1b[1");
    }
}
