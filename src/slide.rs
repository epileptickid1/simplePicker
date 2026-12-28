//! The list pushes a chat off the screen to the right, and makes room for it when it comes back.
//!
//! Nobody here knows what is on the screen: the terminal itself moves it. What the agent will draw
//! is not known either, so on the way back there is only the list that leaves. To do without all of
//! this, remove this file and the two places in `tui::run` that use it.

use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::terminal;

use crate::terminal::{DRAWN, LEAVE_ALTERNATE, RESET};

const BACK: Duration = Duration::from_millis(180);
/// This one is shorter: only after it the terminal shows what the agent draws.
const AWAY: Duration = Duration::from_millis(120);
const FRAME: Duration = Duration::from_millis(15);

/// The list comes from the left and pushes away the chat. A key that is pressed ends that.
pub fn back<B: Backend<Error = io::Error> + Write>(
    screen: &mut B,
    list: &Buffer,
    is_pressed: impl Fn() -> io::Result<bool>,
) -> io::Result<()> {
    let area = list.area;
    // Whatever the agent has asked for ends here, only its picture stays.
    let reset = RESET.replace(LEAVE_ALTERNATE, "");
    write!(screen, "{reset}\x1b[?25l")?;
    frames(area.width, BACK, is_pressed, |from, to| {
        let new = to - from;
        write!(screen, "\x1b[?2026h\x1b[m")?;
        for y in 1..=area.height {
            write!(screen, "\x1b[{y};1H\x1b[{new}@")?;
        }
        // The right side of the list comes first.
        let start = area.width - to;
        let cells = (0..area.height)
            .flat_map(|y| (0..new).map(move |x| (x, y)))
            .map(|(x, y)| (x, y, &list[(start + x, y)]));
        screen.draw(cells)?;
        write!(screen, "{DRAWN}")
    })
}

/// The list leaves to the left.
pub fn away(screen: &mut impl Write) -> io::Result<()> {
    let (width, height) = terminal::size()?;
    away_from(screen, width, height)
}

fn away_from(screen: &mut impl Write, width: u16, height: u16) -> io::Result<()> {
    frames(
        width,
        AWAY,
        || Ok(false),
        |from, to| {
            write!(screen, "\x1b[?2026h\x1b[m")?;
            for y in 1..=height {
                write!(screen, "\x1b[{y};1H\x1b[{}P", to - from)?;
            }
            write!(screen, "{DRAWN}")
        },
    )
}

/// Moves something by the whole width, first fast and then slower. `step` gets how far it was
/// and how far it is to be.
fn frames(
    width: u16,
    time: Duration,
    is_over: impl Fn() -> io::Result<bool>,
    mut step: impl FnMut(u16, u16) -> io::Result<()>,
) -> io::Result<()> {
    let start = Instant::now();
    let mut from = 0;
    while from < width {
        let passed = (start.elapsed() + FRAME).as_secs_f32() / time.as_secs_f32();
        let left = (1.0 - passed).max(0.0);
        let to = match is_over()? {
            true => width,
            false => width - (f32::from(width) * left * left) as u16,
        };
        if to > from {
            step(from, to)?;
            io::stdout().flush()?;
            from = to;
        }
        if from < width {
            thread::sleep(FRAME);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::backend::CrosstermBackend;
    use ratatui::style::Color;

    use super::*;

    /// A terminal that knows only what is needed here. Returns its screen after each frame.
    fn show(sent: &str, mut screen: Vec<Vec<char>>) -> Vec<Vec<String>> {
        let mut frames = Vec::new();
        let (mut x, mut y) = (0, 0);
        let mut rest = sent.chars();
        while let Some(c) = rest.next() {
            if c != '\x1b' {
                if !c.is_control() {
                    screen[y][x] = c;
                    x += 1;
                }
                continue;
            }
            match rest.next() {
                Some('[') => {}
                Some(']') => {
                    rest.find(|c| *c == '\x07');
                    continue;
                }
                // The letters of a country.
                Some('(') => {
                    rest.next();
                    continue;
                }
                _ => continue,
            }
            let mut numbers = String::new();
            let end = loop {
                match rest.next().unwrap() {
                    c @ ('0'..='?' | ' ') => numbers.push(c),
                    c => break c,
                }
            };
            let is_drawn = numbers == "?2026";
            let mut numbers = numbers.split(';');
            let mut number = || numbers.next()?.parse::<usize>().ok();
            match end {
                'H' => (y, x) = (number().unwrap() - 1, number().unwrap() - 1),
                '@' => {
                    let row = &mut screen[y];
                    let len = row.len();
                    let new = vec![' '; number().unwrap()];
                    row.splice(x..x, new);
                    row.truncate(len);
                }
                'P' => {
                    let count = number().unwrap();
                    screen[y].drain(x..x + count);
                    screen[y].extend(vec![' '; count]);
                }
                'l' if is_drawn => {
                    frames.push(screen.iter().map(|row| row.iter().collect()).collect());
                }
                _ => {}
            }
        }
        frames
    }

    const CHAT: [&str; 2] = ["chat 1 chat 1 chat", "2 chat 2 chat 2 ch"];
    const LIST: [&str; 2] = ["all my sessions :)", "ще один рядок тут!"];

    fn screen(rows: [&str; 2]) -> Vec<Vec<char>> {
        rows.map(|row| row.chars().collect()).into()
    }

    #[test]
    fn the_list_pushes_a_chat_away() {
        let mut list = Buffer::with_lines(LIST);
        list[(3, 0)].set_fg(Color::Red);
        let mut sent = Vec::new();
        let mut backend = CrosstermBackend::new(&mut sent);
        back(&mut backend, &list, || Ok(false)).unwrap();
        let sent = String::from_utf8(sent).unwrap();
        assert!(!sent.contains("1049"));
        let frames = show(&sent, screen(CHAT));
        // A busy computer draws fewer of them.
        assert!(frames.len() > 1);
        assert_eq!(*frames.last().unwrap(), LIST);
        // In between there is the end of the list and then the beginning of the chat.
        for frame in &frames {
            for (row, (list, chat)) in frame.iter().zip(LIST.iter().zip(CHAT)) {
                let row: Vec<_> = row.chars().collect();
                let [list, chat] = [*list, chat].map(|text| text.chars().collect::<Vec<_>>());
                let is_it = |n: &usize| {
                    row[..*n] == list[list.len() - n..] && row[*n..] == chat[..chat.len() - n]
                };
                assert!((0..=row.len()).any(|n| is_it(&n)), "{row:?}");
            }
        }
    }

    #[test]
    fn a_key_ends_the_animation() {
        let mut sent = Vec::new();
        let mut backend = CrosstermBackend::new(&mut sent);
        back(&mut backend, &Buffer::with_lines(LIST), || Ok(true)).unwrap();
        let frames = show(str::from_utf8(&sent).unwrap(), screen(CHAT));
        assert_eq!(*frames.last().unwrap(), LIST);
        assert!(frames.len() <= 2, "{}", frames.len());
    }

    #[test]
    fn the_list_leaves() {
        let mut sent = Vec::new();
        away_from(&mut sent, 18, 2).unwrap();
        let frames = show(str::from_utf8(&sent).unwrap(), screen(LIST));
        assert!(frames.len() > 1);
        assert_eq!(*frames.last().unwrap(), [" ".repeat(18), " ".repeat(18)]);
        assert!(frames[0][0].trim_end().ends_with("sessions :)"));
    }
}
