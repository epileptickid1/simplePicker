//! Finds out which key it was from what a terminal on Linux has sent. Only the list needs to know
//! all of them, a chat passes them on.
//!
//! Newer terminals can tell all keys apart, see `stage::LIST`. The others send the same for some of
//! them, so there `Alt+Enter` or `Ctrl+J` does what `Shift+Enter` does.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::terminal::{self, Input, Press};

/// No key is longer than this.
const LONGEST: usize = 4096;

/// The length of the first letter or sequence. `None` if there is nothing or only the beginning of
/// one.
pub fn part(bytes: &[u8]) -> Option<usize> {
    let bytes = &bytes[..bytes.len().min(LONGEST)];
    let len = match *bytes.first()? {
        0x1b => {
            // The end of the bytes may be in the middle of a letter, but no sequence is.
            let text = String::from_utf8_lossy(bytes);
            let mut rest = &*text;
            let len = match terminal::next(&mut rest) {
                Some(Input::Key(_, part) | Input::Other(part)) => part.len(),
                None if bytes.len() == LONGEST => 1,
                None => return None,
            };
            // A letter that cannot be read is longer in the text.
            len.min(bytes.len())
        }
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xff => 4,
        _ => 1,
    };
    (len <= bytes.len()).then_some(len)
}

/// What a part means for the list. `None` if it is not a key, for example an answer to an agent.
pub fn press(part: &str) -> Option<Press> {
    let (code, modifiers, kind) = parse(part)?;
    let mut rest = part;
    // The hot keys are found in the same way as in a chat.
    let place = match terminal::next(&mut rest) {
        Some(Input::Key(key, _)) => key.place,
        _ => 0,
    };
    Some(Press {
        place,
        modifiers,
        is_down: kind != KeyEventKind::Release,
        is_sent: false,
        key: Some(KeyEvent::new_with_kind(code, modifiers, kind)),
    })
}

/// The same for a part of a text that is pasted: there are only letters in it.
pub fn pasted(part: &str) -> Option<Press> {
    let letter = part.chars().next().filter(|c| *c != '\x1b')?;
    let letter = if letter.is_control() { ' ' } else { letter };
    press(letter.encode_utf8(&mut [0; 4]))
}

fn parse(part: &str) -> Option<(KeyCode, KeyModifiers, KeyEventKind)> {
    const PRESS: KeyEventKind = KeyEventKind::Press;
    let Some(rest) = part.strip_prefix('\x1b') else {
        let (code, modifiers) = letter(part.chars().next()?)?;
        return Some((code, modifiers, PRESS));
    };
    let mut letters = rest.chars();
    let Some(first) = letters.next() else {
        return Some((KeyCode::Esc, KeyModifiers::NONE, PRESS));
    };
    let body = letters.as_str();
    if body.is_empty() {
        let (code, modifiers) = letter(first)?;
        return Some((code, modifiers | KeyModifiers::ALT, PRESS));
    }
    let end = body.chars().next_back()?;
    if first == 'O' {
        return Some((named(end)?, KeyModifiers::NONE, PRESS));
    }
    if first != '[' {
        return None;
    }
    // Fields of numbers, some have more than one. An answer to an agent has other signs in it.
    let mut fields = [[None; 3]; 3];
    let texts = body[..body.len() - end.len_utf8()].split(';');
    for (field, text) in fields.iter_mut().zip(texts) {
        for (number, text) in field.iter_mut().zip(text.split(':')) {
            *number = match text {
                "" => None,
                text => Some(text.parse::<u32>().ok()?),
            };
        }
    }
    let [[first, ..], [state, event, _], [other, ..]] = fields;
    let code = match (end, first) {
        // Ctrl+Backspace is Ctrl+H for tmux, see `letter`.
        ('~', Some(27)) if (state, other) == (Some(5), Some(104)) => KeyCode::Backspace,
        // <https://invisible-island.net/xterm/modified-keys.html>
        ('~', Some(27)) => typed(other?)?,
        ('~', first) => numbered(first?)?,
        // <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>
        ('u', first) => typed(first?)?,
        // The first number only makes room for the second one.
        (end, None | Some(1)) => named(end)?,
        _ => return None,
    };
    let state = state.unwrap_or(1).saturating_sub(1);
    let mut modifiers = KeyModifiers::NONE;
    modifiers.set(KeyModifiers::SHIFT, state & 1 != 0);
    modifiers.set(KeyModifiers::ALT, state & 2 != 0);
    modifiers.set(KeyModifiers::CONTROL, state & 4 != 0);
    let code = match code {
        KeyCode::Tab if state & 1 != 0 => KeyCode::BackTab,
        code => code,
    };
    let kind = match event {
        Some(2) => KeyEventKind::Repeat,
        Some(3) => KeyEventKind::Release,
        _ => PRESS,
    };
    Some((code, modifiers, kind))
}

/// A key that is sent as one letter.
fn letter(letter: char) -> Option<(KeyCode, KeyModifiers)> {
    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
    Some(match letter {
        '\r' => (KeyCode::Enter, NONE),
        '\n' => (KeyCode::Enter, KeyModifiers::SHIFT),
        '\t' => (KeyCode::Tab, NONE),
        '\x7f' => (KeyCode::Backspace, NONE),
        '\x08' => (KeyCode::Backspace, CONTROL),
        '\x01'..='\x1a' => (KeyCode::Char((letter as u8 | 0x60).into()), CONTROL),
        letter if letter.is_control() => return None,
        letter => (KeyCode::Char(letter), NONE),
    })
}

/// A key by the letter that it types, or by a number that no letter has.
fn typed(number: u32) -> Option<KeyCode> {
    const KEYPAD: [KeyCode; 28] = [
        KeyCode::Char('0'),
        KeyCode::Char('1'),
        KeyCode::Char('2'),
        KeyCode::Char('3'),
        KeyCode::Char('4'),
        KeyCode::Char('5'),
        KeyCode::Char('6'),
        KeyCode::Char('7'),
        KeyCode::Char('8'),
        KeyCode::Char('9'),
        KeyCode::Char('.'),
        KeyCode::Char('/'),
        KeyCode::Char('*'),
        KeyCode::Char('-'),
        KeyCode::Char('+'),
        KeyCode::Enter,
        KeyCode::Char('='),
        KeyCode::Char(','),
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Insert,
        KeyCode::Delete,
    ];
    Some(match number {
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Esc,
        8 | 127 => KeyCode::Backspace,
        57399..=57426 => KEYPAD[number as usize - 57399],
        // Other keys without a letter.
        0..=31 | 57344..=63743 => return None,
        number => KeyCode::Char(char::from_u32(number)?),
    })
}

/// The keys that VT220 had.
fn numbered(number: u32) -> Option<KeyCode> {
    Some(match number {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        24 => KeyCode::F(12),
        _ => return None,
    })
}

fn named(letter: char) -> Option<KeyCode> {
    Some(match letter {
        'A' => KeyCode::Up,
        'B' => KeyCode::Down,
        'C' => KeyCode::Right,
        'D' => KeyCode::Left,
        'F' => KeyCode::End,
        'H' => KeyCode::Home,
        'M' => KeyCode::Enter,
        'Z' => KeyCode::BackTab,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

    fn check(part: &str, code: KeyCode, modifiers: KeyModifiers) {
        assert_eq!(super::part(part.as_bytes()), Some(part.len()), "{part:?}");
        let press = press(part).unwrap_or_else(|| panic!("{part:?} is no key"));
        let key = press.key.unwrap();
        assert_eq!((key.code, key.modifiers), (code, modifiers), "{part:?}");
        assert_eq!((press.modifiers, press.is_down), (modifiers, true));
    }

    #[test]
    fn knows_the_keys_of_all_terminals() {
        use KeyCode::*;
        for (part, code, modifiers) in [
            ("a", Char('a'), NONE),
            ("Ґ", Char('Ґ'), NONE),
            ("🎉", Char('🎉'), NONE),
            ("\r", Enter, NONE),
            ("\t", Tab, NONE),
            ("\x7f", Backspace, NONE),
            ("\x08", Backspace, CONTROL),
            ("\x03", Char('c'), CONTROL),
            ("\x17", Char('w'), CONTROL),
            ("\x1b[A", Up, NONE),
            ("\x1bOB", Down, NONE),
            ("\x1b[D", Left, NONE),
            ("\x1b[1;5C", Right, CONTROL),
            ("\x1b[H", Home, NONE),
            ("\x1b[4~", End, NONE),
            ("\x1b[5~", PageUp, NONE),
            ("\x1b[6;2~", PageDown, SHIFT),
            ("\x1b[3~", Delete, NONE),
            ("\x1b[Z", BackTab, NONE),
            ("\x1b[24~", F(12), NONE),
            // The only ways to say it in an old terminal.
            ("\x1b\r", Enter, ALT),
            ("\n", Enter, SHIFT),
        ] {
            check(part, code, modifiers);
        }
    }

    #[test]
    fn knows_the_keys_of_newer_terminals() {
        use KeyCode::*;
        for (part, code, modifiers) in [
            ("\x1b[27u", Esc, NONE),
            ("\x1b[13;2u", Enter, SHIFT),
            ("\x1b[9;2u", BackTab, SHIFT),
            ("\x1b[127;5u", Backspace, CONTROL),
            // Ctrl+C in a Russian layout.
            ("\x1b[1089::99;5u", Char('с'), CONTROL),
            // The locks do not count.
            ("\x1b[99;133u", Char('c'), CONTROL),
            ("\x1b[57414u", Enter, NONE),
            ("\x1b[57399u", Char('0'), NONE),
            ("\x1b[57426u", Delete, NONE),
            ("\x1b[1;1:1B", Down, NONE),
            // In xterm, and in tmux if it is set up for this.
            ("\x1b[27;2;13~", Enter, SHIFT),
            ("\x1b[27;5;119~", Char('w'), CONTROL),
            ("\x1b[27;5;104~", Backspace, CONTROL),
        ] {
            check(part, code, modifiers);
        }
        for (part, kind) in [
            ("\x1b[97;1:2u", KeyEventKind::Repeat),
            ("\x1b[1;1:3A", KeyEventKind::Release),
        ] {
            let press = press(part).unwrap();
            assert_eq!(press.key.unwrap().kind, kind);
            assert_eq!(press.is_down, kind == KeyEventKind::Repeat);
        }
    }

    #[test]
    fn knows_the_place_of_hot_keys() {
        for (part, place, modifiers) in [
            ("\x1b1", 2, ALT),
            ("\x1b0", 11, ALT),
            ("\x1b`", 41, ALT),
            ("\x1bё", 41, ALT),
            // The same key in a Ukrainian layout.
            ("\x1b'", 41, ALT),
            ("\x1b[49;3u", 2, ALT),
            ("\x1b[1105::96;3u", 41, ALT),
            ("\x1b[39::96;3u", 41, ALT),
            ("\x1b[24~", 88, NONE),
            ("\x1b[49;5u", 2, CONTROL),
            ("\x1b[27;5;49~", 2, CONTROL),
            ("\x1b[27;3;1105~", 41, ALT),
        ] {
            let press = press(part).unwrap();
            assert_eq!(
                (press.place, press.modifiers),
                (place, modifiers),
                "{part:?}"
            );
        }
    }

    #[test]
    fn an_answer_is_not_a_key() {
        for part in [
            "\x1b[12;40R",
            "\x1b[?61;22c",
            "\x1b[?7u",
            "\x1b]11;rgb:0000/0000/0000\x1b\\",
            "\x1bP>|kitty\x1b\\",
            "\x1b[I",
            "\x1b[<0;10;10M",
            "\x1b[57441;2u",
            "\0",
        ] {
            assert_eq!(super::part(part.as_bytes()), Some(part.len()), "{part:?}");
            assert!(press(part).is_none(), "{part:?}");
        }
        // The beginning of a sequence, of a letter, and something that does not end.
        assert_eq!(super::part(b"\x1b\x1b"), Some(1));
        for part in [&b""[..], b"\x1b", b"\x1b[1;5", b"\xd1", b"\x1b]11;rgb"] {
            assert_eq!(super::part(part), None);
        }
        let endless = [b"\x1b]".to_vec(), vec![b'x'; LONGEST]].concat();
        assert_eq!(super::part(&endless), Some(1));
        assert_eq!(super::part("\x1b\u{451}".as_bytes()), Some(3));
    }
}
