//! The colors of the screen.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use ratatui::style::{Color, Style};

use crate::session::{Agent, Status};

pub struct Theme {
    pub name: &'static str,
    /// The background and the usual text. The first theme takes both from the terminal.
    pub base: Style,
    /// Whatever is less important.
    pub dim: Color,
    pub frame: Color,
    /// Messages and questions.
    pub message: Color,
    /// In the order of `Status`. Some themes have shades of one color, the lightest is the most
    /// urgent.
    statuses: [Color; 4],
    pub selected: Style,
    /// What the search has found.
    pub found: Style,
    /// In the order of `Agent`.
    agents: [Color; 6],
}

const fn rgb(color: u32) -> Color {
    Color::from_u32(color)
}

const fn on(background: u32, text: u32) -> Style {
    Style::new().fg(rgb(text)).bg(rgb(background))
}

pub static THEMES: [Theme; 9] = [
    Theme {
        name: "dark",
        base: Style::new(),
        dim: rgb(0x6f747a),
        frame: rgb(0x4a4f55),
        message: rgb(0xf2c94c),
        statuses: [rgb(0xf2c94c), rgb(0x4ccd6a), rgb(0x4d9dff), rgb(0x5c6167)],
        selected: on(0x2b3137, 0xffffff),
        found: on(0x6b5a24, 0xffffff),
        agents: [
            rgb(0xe59a76),
            rgb(0x7fb4e8),
            rgb(0xc3a0e8),
            rgb(0xe892b4),
            rgb(0x6fc9c0),
            rgb(0xb4c472),
        ],
    },
    // <https://github.com/morhetz/gruvbox>.
    Theme {
        name: "gruvbox",
        base: on(0x282828, 0xebdbb2),
        dim: rgb(0xa89984),
        frame: rgb(0x665c54),
        message: rgb(0xfabd2f),
        statuses: [rgb(0xfabd2f), rgb(0x9fd04a), rgb(0x7fb2d9), rgb(0x7c6f64)],
        selected: on(0x504945, 0xfbf1c7),
        found: on(0xd79921, 0x282828),
        agents: [
            rgb(0xfe8019),
            rgb(0x83a598),
            rgb(0xd3869b),
            rgb(0xff7b6b),
            rgb(0x8ec07c),
            rgb(0xb8bb26),
        ],
    },
    // <https://www.nordtheme.com>, the statuses are shades of blue.
    Theme {
        name: "nord",
        base: on(0x2e3440, 0xd8dee9),
        dim: rgb(0x949fb3),
        frame: rgb(0x4c566a),
        message: rgb(0xebcb8b),
        statuses: [rgb(0xe6f5ff), rgb(0x93cdf2), rgb(0x5a9bdb), rgb(0x587396)],
        selected: on(0x434c5e, 0xeceff4),
        found: on(0xebcb8b, 0x2e3440),
        agents: [
            rgb(0xe09a82),
            rgb(0x88b4e0),
            rgb(0xc4a0bd),
            rgb(0xe0909a),
            rgb(0x8fbcbb),
            rgb(0xa3be8c),
        ],
    },
    // <https://github.com/folke/tokyonight.nvim>.
    Theme {
        name: "tokyo night",
        base: on(0x1a1b26, 0xc0caf5),
        dim: rgb(0x8088ae),
        frame: rgb(0x3f4666),
        message: rgb(0xe0af68),
        statuses: [rgb(0xe0af68), rgb(0x9ece6a), rgb(0x7aa2f7), rgb(0x5b648c)],
        selected: on(0x33395a, 0xffffff),
        found: on(0xe0af68, 0x1a1b26),
        agents: [
            rgb(0xff9e64),
            rgb(0x7aa2f7),
            rgb(0xbb9af7),
            rgb(0xf7768e),
            rgb(0x73daca),
            rgb(0x9ece6a),
        ],
    },
    // <https://draculatheme.com>.
    Theme {
        name: "dracula",
        base: on(0x282a36, 0xf8f8f2),
        dim: rgb(0x949dc0),
        frame: rgb(0x565a73),
        message: rgb(0xf1fa8c),
        statuses: [rgb(0xf1fa8c), rgb(0x50fa7b), rgb(0x8be9fd), rgb(0x6d78a5)],
        selected: on(0x44475a, 0xffffff),
        found: on(0xffb86c, 0x282a36),
        agents: [
            rgb(0xffb86c),
            rgb(0x8be9fd),
            rgb(0xbd93f9),
            rgb(0xff79c6),
            rgb(0x7fe0c8),
            rgb(0xa5f075),
        ],
    },
    // <https://rosepinetheme.com>, the statuses are shades of rose.
    Theme {
        name: "rose pine",
        base: on(0x191724, 0xe0def4),
        dim: rgb(0x908caa),
        frame: rgb(0x45415e),
        message: rgb(0xf6c177),
        statuses: [rgb(0xffe6e2), rgb(0xf0aeb0), rgb(0xc7738c), rgb(0x7a4d64)],
        selected: on(0x35314d, 0xffffff),
        found: on(0xf6c177, 0x191724),
        agents: [
            rgb(0xebbcba),
            rgb(0x7db6cf),
            rgb(0xc4a7e7),
            rgb(0xeb6f92),
            rgb(0x9ccfd8),
            rgb(0xb5c99a),
        ],
    },
    // <https://github.com/sainnhe/everforest>.
    Theme {
        name: "everforest",
        base: on(0x2d353b, 0xd3c6aa),
        dim: rgb(0x9da9a0),
        frame: rgb(0x56635f),
        message: rgb(0xdbbc7f),
        statuses: [rgb(0xe8c477), rgb(0xa7c080), rgb(0x7fbbb3), rgb(0x74807a)],
        selected: on(0x424e55, 0xf7efd9),
        found: on(0xdbbc7f, 0x2d353b),
        agents: [
            rgb(0xe69875),
            rgb(0x7fbbb3),
            rgb(0xd699b6),
            rgb(0xf0908f),
            rgb(0x83c092),
            rgb(0xa7c080),
        ],
    },
    // Everything is green.
    Theme {
        name: "matrix",
        base: on(0x07100a, 0xa5e8b5),
        dim: rgb(0x5c9a6c),
        frame: rgb(0x28532f),
        message: rgb(0xd9ff66),
        statuses: [rgb(0xe2ffe8), rgb(0x3fdc68), rgb(0x24b84c), rgb(0x1f6b35)],
        selected: on(0x143d20, 0xe2ffe8),
        found: on(0x5dff83, 0x07100a),
        agents: [
            rgb(0xc6f27a),
            rgb(0x62d9b0),
            rgb(0x9fd6a0),
            rgb(0xe0e68a),
            rgb(0x4fd6d0),
            rgb(0x86e34f),
        ],
    },
    // An old monitor.
    Theme {
        name: "amber",
        base: on(0x140d04, 0xffc566),
        dim: rgb(0xb0813a),
        frame: rgb(0x5e4218),
        message: rgb(0xff8a4c),
        statuses: [rgb(0xfff0cc), rgb(0xffb52e), rgb(0xc47f12), rgb(0x74501a)],
        selected: on(0x3f2a0a, 0xfff0cc),
        found: on(0xffb52e, 0x140d04),
        agents: [
            rgb(0xff9d5c),
            rgb(0xe8d18a),
            rgb(0xf0a890),
            rgb(0xff8573),
            rgb(0xd6c25a),
            rgb(0xc9b06e),
        ],
    },
];

impl Theme {
    pub fn agent(&self, agent: Agent) -> Color {
        self.agents[agent as usize]
    }

    pub fn status(&self, status: Status) -> Color {
        self.statuses[status as usize]
    }

    pub fn next(&self) -> &'static Self {
        let place = THEMES.iter().position(|theme| theme.name == self.name);
        &THEMES[place.map_or(0, |n| (n + 1) % THEMES.len())]
    }
}

/// Where the name of the theme is kept. It is the only file of simplePicker itself.
pub fn file() -> Option<PathBuf> {
    let settings = match env::var_os("APPDATA") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => env::home_dir()?.join("AppData").join("Roaming"),
    };
    Some(settings.join("simplePicker").join("theme"))
}

/// The theme you have chosen, or the first one if there is none with such a name.
pub fn load(file: &Path) -> &'static Theme {
    let name = fs::read_to_string(file).unwrap_or_default();
    let chosen = THEMES.iter().find(|theme| theme.name == name.trim());
    chosen.unwrap_or(&THEMES[0])
}

pub fn save(file: &Path, theme: &Theme) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(file, format!("{}\n", theme.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::TempDir;

    /// <https://www.w3.org/TR/WCAG21/#dfn-contrast-ratio>
    fn contrast(a: Color, b: Color) -> f64 {
        let light = |color| {
            let Color::Rgb(r, g, b) = color else {
                panic!("{color} depends on the terminal");
            };
            let [r, g, b] = [r, g, b].map(|part| {
                let part = f64::from(part) / 255.0;
                match part <= 0.04045 {
                    true => part / 12.92,
                    false => ((part + 0.055) / 1.055).powf(2.4),
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn everything_can_be_read() {
        for theme in &THEMES {
            // The usual colors of Windows Terminal.
            let back = theme.base.bg.unwrap_or(rgb(0x0c0c0c));
            let text = theme.base.fg.unwrap_or(rgb(0xcccccc));
            let row = theme.selected.bg.unwrap();
            let check = |what: &str, a, b, least| {
                let contrast = contrast(a, b);
                let name = theme.name;
                assert!(contrast >= least, "{name}, {what}: {contrast:.1} < {least}");
            };
            check("text", text, back, 7.0);
            check("dim", theme.dim, back, 4.0);
            check("message", theme.message, back, 4.5);
            let [needs_you, working, ready, inactive] = theme.statuses;
            check("needs you", needs_you, back, 6.0);
            check("working", working, back, 4.5);
            check("ready", ready, back, 4.0);
            check("inactive", inactive, back, 2.4);
            for color in [needs_you, working, ready] {
                check("selected status", color, row, 2.8);
            }
            check("frame", theme.frame, back, 1.6);
            check("selected", theme.selected.fg.unwrap(), row, 7.0);
            check("selection", row, back, 1.2);
            let found = theme.found;
            check("found", found.fg.unwrap(), found.bg.unwrap(), 4.5);
            for (n, &color) in theme.agents.iter().enumerate() {
                check(&format!("color {n}"), color, back, 4.5);
                check(&format!("selected color {n}"), color, row, 3.0);
            }
        }
    }

    #[test]
    fn shades_go_from_light_to_dark() {
        for name in ["nord", "rose pine", "matrix", "amber"] {
            let theme = THEMES.iter().find(|theme| theme.name == name).unwrap();
            let back = theme.base.bg.unwrap();
            for pair in theme.statuses.windows(2) {
                let [light, dark] = [pair[0], pair[1]].map(|color| contrast(color, back));
                assert!(light > dark * 1.3, "{name}: {light:.1} and {dark:.1}");
            }
        }
    }

    #[test]
    fn themes_are_different() {
        let mut theme = &THEMES[0];
        let mut names = Vec::new();
        for _ in &THEMES {
            assert!(!names.contains(&theme.name));
            names.push(theme.name);
            theme = theme.next();
            for (n, color) in theme.agents.iter().enumerate() {
                assert!(!theme.agents[..n].contains(color), "{}: {n}", theme.name);
            }
        }
        assert_eq!(theme.name, "dark");
    }

    #[test]
    fn remembers_the_theme() {
        let dir = TempDir::new("theme");
        let file = dir.0.join("new folder").join("theme");
        assert_eq!(load(&file).name, "dark");
        for theme in &THEMES {
            save(&file, theme).unwrap();
            assert_eq!(load(&file).name, theme.name);
        }
        // An unknown name, and what a power cut can leave.
        for text in ["catppuccin", "", "\0\0\0\0\0"] {
            fs::write(&file, text).unwrap();
            assert_eq!(load(&file).name, "dark");
        }
        fs::write(dir.0.join("file"), "").unwrap();
        assert!(save(&dir.0.join("file").join("theme"), &THEMES[1]).is_err());
    }
}
