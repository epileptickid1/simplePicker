//! The colors of the screen.

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{fs, io};

use ratatui::style::{Color, Style};

use crate::art::Art;
use crate::session::{Agent, Status};
use crate::system;

/// Color capability selected from the terminal environment.
/// TrueColor is the default everywhere except explicit `NO_COLOR` or bare consoles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    TrueColor,
    Basic,
    Monochrome,
}

pub fn color_mode() -> ColorMode {
    let no_color = env::var_os("NO_COLOR");
    let term = env::var("TERM").ok();
    let colorterm = env::var("COLORTERM").ok();
    color_mode_from(no_color.as_deref(), term.as_deref(), colorterm.as_deref())
}

fn color_mode_from(
    no_color: Option<&OsStr>,
    term: Option<&str>,
    colorterm: Option<&str>,
) -> ColorMode {
    if no_color.is_some_and(|v| !v.is_empty() && v != "0") {
        return ColorMode::Monochrome;
    }
    if colorterm
        .is_some_and(|v| v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit"))
    {
        return ColorMode::TrueColor;
    }
    if let Some(term) = term {
        if term.eq_ignore_ascii_case("dumb") {
            return ColorMode::Monochrome;
        }
        let lower = term.to_ascii_lowercase();
        if lower == "linux" || lower.starts_with("linux-") {
            return ColorMode::Basic;
        }
    }
    ColorMode::TrueColor
}

/// ANSI-16 fallback for bare consoles (`TERM=linux`).
pub static BASIC: Theme = Theme {
    name: "basic",
    base: Style::new(),
    dim: Color::Gray,
    frame: Color::DarkGray,
    message: Color::Yellow,
    statuses: [Color::Yellow, Color::Green, Color::Cyan, Color::DarkGray],
    selected: Style::new().fg(Color::White).bg(Color::Blue),
    found: Style::new().fg(Color::Black).bg(Color::Yellow),
    agents: [
        Color::Red,
        Color::Cyan,
        Color::Magenta,
        Color::Yellow,
        Color::Green,
        Color::Gray,
    ],
    art: None,
};

/// Colorless fallback for `NO_COLOR=1` and `TERM=dumb`.
pub static MONOCHROME: Theme = Theme {
    name: "mono",
    base: Style::new(),
    dim: Color::Reset,
    frame: Color::Reset,
    message: Color::Reset,
    statuses: [Color::Reset; 4],
    selected: Style::new().reversed(),
    found: Style::new().reversed().bold(),
    agents: [Color::Reset; 6],
    art: None,
};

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
    /// What is behind the list.
    pub art: Option<Art>,
}

const fn rgb(color: u32) -> Color {
    Color::from_u32(color)
}

const fn on(background: u32, text: u32) -> Style {
    Style::new().fg(rgb(text)).bg(rgb(background))
}

/// Wine, the statuses are shades of red.
const BORDEAUX: Theme = Theme {
    name: "bordeaux",
    base: on(0x2c0c17, 0xf5e1dd),
    dim: rgb(0xcfa3a5),
    frame: rgb(0x95485c),
    message: rgb(0xf2c078),
    statuses: [rgb(0xffe3dc), rgb(0xffb0a6), rgb(0xf47377), rgb(0xb0606c)],
    selected: on(0x8a2d48, 0xffffff),
    found: on(0xf2c078, 0x2c0c17),
    agents: [
        rgb(0xe8956d),
        rgb(0x9fb3d9),
        rgb(0xc9a3dc),
        rgb(0xf288ab),
        rgb(0x8fc4b7),
        rgb(0xc4bd7c),
    ],
    art: None,
};

/// The statuses are shades of lime.
const LIME: Theme = Theme {
    name: "lime",
    base: on(0x161d0b, 0xeaf6cf),
    dim: rgb(0xaec384),
    frame: rgb(0x66822a),
    message: rgb(0xffd166),
    statuses: [rgb(0xf8ffdc), rgb(0xb9ea2f), rgb(0x8dba2c), rgb(0x7d9a45)],
    selected: on(0x456010, 0xffffff),
    found: on(0xc8f542, 0x161d0b),
    agents: [
        rgb(0xf0a56b),
        rgb(0x86c5e0),
        rgb(0xc7aee6),
        rgb(0xf09aa6),
        rgb(0x6fd3b0),
        rgb(0xd3dc62),
    ],
    art: None,
};

/// A light one: the sky on a warm day, the selected row is a cloud.
const CLOUD: Theme = Theme {
    name: "cloud",
    base: on(0xc3d6e6, 0x262a38),
    dim: rgb(0x4c4d5a),
    frame: rgb(0x8088a0),
    message: rgb(0x78340b),
    statuses: [rgb(0x6a180e), rgb(0x145235), rgb(0x1d4e90), rgb(0x5f7188)],
    selected: on(0xfffaf0, 0x262a38),
    found: on(0xffd9a0, 0x262a38),
    agents: [
        rgb(0x763510),
        rgb(0x184a80),
        rgb(0x5b3685),
        rgb(0x832349),
        rgb(0x0e5250),
        rgb(0x424c0d),
    ],
    art: None,
};

/// An evening in the mountains.
const FOREST: Theme = Theme {
    name: "forest",
    base: on(0x10191f, 0xe4ebe4),
    dim: rgb(0xa9b6b0),
    frame: rgb(0x60757a),
    message: rgb(0xf0c674),
    statuses: [rgb(0xffdf94), rgb(0x9bd67e), rgb(0x86bfe6), rgb(0x7d8d8c)],
    selected: on(0x2f5a4c, 0xffffff),
    found: on(0xf0c674, 0x10191f),
    agents: [
        rgb(0xf0a47c),
        rgb(0x93c3ee),
        rgb(0xcdb0e6),
        rgb(0xf2a0ae),
        rgb(0x86d3c4),
        rgb(0xc2d07e),
    ],
    art: None,
};

/// Far away.
const SPACE: Theme = Theme {
    name: "space",
    base: on(0x0d0e1c, 0xe6e4f5),
    dim: rgb(0xada9c9),
    frame: rgb(0x6a6494),
    message: rgb(0xf5c982),
    statuses: [rgb(0xf8cf7e), rgb(0x86dfae), rgb(0x93b4ff), rgb(0x8883ad)],
    selected: on(0x5145a0, 0xffffff),
    found: on(0xf5c982, 0x0d0e1c),
    agents: [
        rgb(0xf5a886),
        rgb(0x8fc0f7),
        rgb(0xc9acf7),
        rgb(0xf49ac4),
        rgb(0x80d8d8),
        rgb(0xc3d589),
    ],
    art: None,
};

/// In the order of `Ctrl+T`. A theme with a picture comes after the same one without it.
pub static THEMES: [Theme; 15] = [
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
        art: None,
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
        art: None,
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
        art: None,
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
        art: None,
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
        art: None,
    },
    BORDEAUX,
    Theme {
        name: "bordeaux eclipse",
        art: Some(Art::Eclipse),
        ..BORDEAUX
    },
    LIME,
    Theme {
        name: "lime panda",
        art: Some(Art::Panda),
        ..LIME
    },
    CLOUD,
    Theme {
        name: "cloud meadow",
        art: Some(Art::Meadow),
        ..CLOUD
    },
    FOREST,
    Theme {
        name: "forest mountains",
        art: Some(Art::Forest),
        ..FOREST
    },
    SPACE,
    Theme {
        name: "space planet",
        art: Some(Art::Space),
        ..SPACE
    },
];

impl Theme {
    pub fn agent(&self, agent: Agent) -> Color {
        self.agents[agent as usize % self.agents.len()]
    }

    pub fn status(&self, status: Status) -> Color {
        self.statuses[status as usize]
    }

    pub fn next(&self) -> &'static Self {
        let place = THEMES.iter().position(|theme| theme.name == self.name);
        &THEMES[place.map_or(0, |n| (n + 1) % THEMES.len())]
    }
}

/// Where the name of the theme is kept.
pub fn file() -> Option<PathBuf> {
    Some(system::settings()?.join("theme"))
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
            let mut backs = vec![back];
            // The text is over the picture.
            backs.extend(theme.art.iter().flat_map(|art| art.colors(back)));
            let text = theme.base.fg.unwrap_or(rgb(0xcccccc));
            let row = theme.selected.bg.unwrap();
            let check_all = |what: &str, a, backs: &[Color], least| {
                let all = backs.iter().map(|&back| contrast(a, back));
                let contrast = all.fold(f64::MAX, f64::min);
                let name = theme.name;
                assert!(contrast >= least, "{name}, {what}: {contrast:.1} < {least}");
            };
            let check = |what: &str, a, b, least| check_all(what, a, &[b], least);
            check_all("text", text, &backs, 7.0);
            check_all("dim", theme.dim, &backs, 4.0);
            check_all("message", theme.message, &backs, 4.5);
            let [needs_you, working, ready, inactive] = theme.statuses;
            check_all("needs you", needs_you, &backs, 6.0);
            check_all("working", working, &backs, 4.5);
            check_all("ready", ready, &backs, 4.0);
            check_all("inactive", inactive, &backs, 2.4);
            for color in [needs_you, working, ready] {
                check("selected status", color, row, 2.8);
            }
            check_all("frame", theme.frame, &backs, 1.6);
            check("selected", theme.selected.fg.unwrap(), row, 7.0);
            check_all("selection", row, &backs, 1.2);
            let found = theme.found;
            check("found", found.fg.unwrap(), found.bg.unwrap(), 4.5);
            for (n, &color) in theme.agents.iter().enumerate() {
                check_all(&format!("color {n}"), color, &backs, 4.5);
                check(&format!("selected color {n}"), color, row, 3.0);
            }
        }
    }

    #[test]
    fn shades_go_from_light_to_dark() {
        for name in ["nord", "rose pine", "amber", "bordeaux", "lime"] {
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

    #[test]
    fn selects_color_mode_and_degraded_themes_have_no_rgb() {
        let mode = |no_color: Option<&str>, term: Option<&str>, colorterm: Option<&str>| {
            color_mode_from(no_color.map(OsStr::new), term, colorterm)
        };
        assert_eq!(
            mode(Some("1"), Some("xterm-256color"), Some("truecolor")),
            ColorMode::Monochrome
        );
        assert_eq!(mode(Some("yes"), None, None), ColorMode::Monochrome);
        assert_eq!(
            mode(Some("0"), Some("xterm-256color"), None),
            ColorMode::TrueColor
        );
        assert_eq!(
            mode(Some(""), Some("xterm-256color"), None),
            ColorMode::TrueColor
        );
        assert_eq!(mode(None, Some("linux"), None), ColorMode::Basic);
        assert_eq!(mode(None, Some("linux-16color"), None), ColorMode::Basic);
        assert_eq!(
            mode(None, Some("linux"), Some("truecolor")),
            ColorMode::TrueColor
        );
        assert_eq!(
            mode(None, Some("linux"), Some("24bit")),
            ColorMode::TrueColor
        );
        assert_eq!(mode(None, Some("dumb"), None), ColorMode::Monochrome);
        assert_eq!(
            mode(None, Some("dumb"), Some("24bit")),
            ColorMode::TrueColor
        );
        assert_eq!(
            mode(None, Some("xterm-256color"), None),
            ColorMode::TrueColor
        );
        assert_eq!(mode(None, None, None), ColorMode::TrueColor);

        for theme in [&BASIC, &MONOCHROME] {
            assert!(theme.art.is_none());
            let colors = [
                theme.base.fg,
                theme.base.bg,
                Some(theme.dim),
                Some(theme.frame),
                Some(theme.message),
                theme.selected.fg,
                theme.selected.bg,
                theme.found.fg,
                theme.found.bg,
            ];
            for color in colors
                .into_iter()
                .flatten()
                .chain(theme.statuses)
                .chain(theme.agents)
            {
                assert!(
                    !matches!(color, Color::Rgb(..)),
                    "{}: {color:?}",
                    theme.name
                );
            }
        }
    }
}
