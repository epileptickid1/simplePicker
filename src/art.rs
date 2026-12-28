//! Quiet pictures behind the list. They are computed, and only while a theme with one is chosen.

use std::mem;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::Color;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Art {
    /// The sun behind the moon, over a dark land.
    Eclipse,
    /// A panda with its breakfast among bamboo.
    Panda,
    /// A windy field with a mill.
    Meadow,
    /// Mountains in the evening, and pines before them.
    Forest,
    /// A planet with a ring.
    Space,
}

/// Red, green and blue.
type Rgb = [f32; 3];

const fn rgb(color: u32) -> Rgb {
    let [_, r, g, b] = color.to_be_bytes();
    [r as f32, g as f32, b as f32]
}

/// From `a` at 0 to `b` at 1.
fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    let part = part.clamp(0.0, 1.0);
    [0, 1, 2].map(|n| a[n] + (b[n] - a[n]) * part)
}

fn color([r, g, b]: Rgb) -> Color {
    Color::Rgb(r.round() as u8, g.round() as u8, b.round() as u8)
}

/// Always the same number from 0 to 1 for the same place.
fn chance(x: i32, y: i32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    (n ^ (n >> 15)) as f32 / u32::MAX as f32
}

/// Pictures have this height, whatever the window has. A wide window shows more to the sides.
const HEIGHT: f32 = 60.0;

const STAR: Rgb = rgb(0xa9b2c6);

/// A picture for one size of the window. It is kept, so that it is computed only once.
pub struct Picture {
    art: Art,
    size: (u16, u16),
    /// Column by column.
    cells: Vec<Colors>,
}

/// A cell of the screen is two squares, one above the other.
struct Colors {
    top: Color,
    bottom: Color,
    /// Behind a text.
    middle: Color,
    star: Option<Color>,
}

impl Picture {
    fn new(art: Art, size @ (columns, rows): (u16, u16)) -> Self {
        let unit = f32::from(rows) * 2.0 / HEIGHT;
        let mut cells = Vec::with_capacity(usize::from(columns) * usize::from(rows));
        for x in 0..columns {
            let column = art.column((f32::from(x) + 0.5) / unit, f32::from(columns) / unit);
            cells.extend((0..rows).map(|y| {
                let square = |half| column.at((f32::from(y) * 2.0 + half) / unit);
                let ((top, sky), (bottom, also_sky)) = (square(0.5), square(1.5));
                let star = chance(x.into(), y.into()) * 50.0;
                let light = || color(mix(bottom, STAR, 0.3 + star * 0.7));
                Colors {
                    top: color(top),
                    bottom: color(bottom),
                    middle: color(mix(top, bottom, 0.5)),
                    star: (sky && also_sky && star < 1.0).then(light),
                }
            }));
        }
        Self { art, size, cells }
    }
}

impl Art {
    /// Paints the background of an area where the text is already. What has a background of its
    /// own, like the selected row, keeps it. The picture is `kept` for the next time.
    pub fn paint(self, kept: &mut Option<Picture>, buf: &mut Buffer, area: Rect, back: Color) {
        let area = area.intersection(buf.area);
        let size = (area.width, area.height);
        let picture = match kept {
            Some(picture) if (picture.art, picture.size) == (self, size) => picture,
            _ => kept.insert(Picture::new(self, size)),
        };
        let mut cells = picture.cells.iter();
        let is_blank = |cell: &Cell| cell.symbol() == " ";
        // Which rows have a text in the column to the left. That one is painted already.
        let mut after_text = vec![false; area.height.into()];
        for x in area.left()..area.right() {
            let rows = (area.top()..area.bottom()).zip(&mut after_text);
            for ((y, after_text), colors) in rows.zip(&mut cells) {
                let before_text = x + 1 < area.right() && !is_blank(&buf[(x + 1, y)]);
                let cell = &mut buf[(x, y)];
                // This is also the second half of a wide character: it has no colors.
                if cell.bg != back {
                    *after_text = true;
                    continue;
                }
                // The spaces between words stay what they are, so that a text can be copied.
                let is_text = !is_blank(cell);
                let is_near = mem::replace(after_text, is_text) || before_text;
                if is_text || is_near {
                    cell.set_bg(colors.middle);
                    continue;
                }
                cell.set_bg(colors.bottom);
                if let Some(star) = colors.star {
                    cell.set_symbol("·").set_fg(star);
                } else if colors.top != colors.bottom {
                    cell.set_symbol("▀").set_fg(colors.top);
                }
            }
        }
    }

    /// `width` is the one of the whole picture.
    fn column(self, x: f32, width: f32) -> Column {
        let wave = |length: f32, shift: f32| (x / length + shift).sin();
        match self {
            Self::Eclipse => Column::Eclipse {
                sun: x - width * 0.7,
                land: 51.0 + 2.5 * wave(14.0, 1.0) + 1.2 * wave(4.7, 0.0) + 0.4 * wave(1.6, 2.0),
            },
            Self::Panda => Column::Panda {
                x,
                panda: x - width * 0.72,
            },
            Self::Meadow => Column::Meadow {
                x,
                mill: x - width * 0.76,
                hill: 36.0 + 2.6 * wave(19.0, 4.0) + 0.8 * wave(6.1, 1.0),
            },
            Self::Forest => Column::Forest {
                x,
                moon: x - width * 0.8,
                far: 29.0 + 7.0 * wave(13.0, 0.6) + 3.0 * wave(5.3, 2.0) + 0.8 * wave(1.7, 0.0),
                near: 39.0 + 5.0 * wave(17.0, 3.4) + 2.0 * wave(6.9, 1.0) + 0.5 * wave(2.1, 4.0),
            },
            Self::Space => Column::Space {
                planet: x - width * 0.72,
                cloud: 30.0 + 9.0 * wave(31.0, 1.0) - x * 0.12,
            },
        }
    }
}

/// What is the same for a whole column, so that it is computed once.
enum Column {
    Eclipse {
        sun: f32,
        land: f32,
    },
    Panda {
        x: f32,
        panda: f32,
    },
    Meadow {
        x: f32,
        mill: f32,
        hill: f32,
    },
    Forest {
        x: f32,
        moon: f32,
        far: f32,
        near: f32,
    },
    Space {
        planet: f32,
        cloud: f32,
    },
}

impl Column {
    /// The color of a square, and whether a star may be there.
    fn at(&self, y: f32) -> (Rgb, bool) {
        match *self {
            Self::Eclipse { sun, land } => eclipse(sun, y, land),
            Self::Panda { x, panda } => {
                let behind = bamboo(x, y);
                (self::panda(panda, y - 41.0).over(behind), false)
            }
            Self::Meadow { x, mill, hill } => (meadow(x, y, mill, hill), false),
            Self::Forest { x, moon, far, near } => {
                if pine(x, y, 5.5, 47.0, 17.0, 1) {
                    return (rgb(0x0b1413), false);
                }
                if pine(x, y, 3.7, 43.0, 11.0, 2) {
                    return (rgb(0x12201e), false);
                }
                if y > near {
                    return (mix(rgb(0x1b2d2f), rgb(0x16262a), (y - near) / 14.0), false);
                }
                if y > far {
                    return (mix(rgb(0x253941), rgb(0x20343a), (y - far) / 14.0), false);
                }
                let sky = mix(rgb(0x10191f), rgb(0x2b3b45), y / 38.0);
                let distance = moon.hypot(y - 11.0);
                let shine = 0.35 * (1.0 - (distance - 5.0) / 11.0);
                let light = shine.max(edge(distance - 5.0));
                (mix(sky, rgb(0x39474d), light), distance > 9.0 && y < 24.0)
            }
            Self::Space { planet, cloud } => {
                const RADIUS: f32 = 11.0;
                let down = y - 30.0;
                let glow = 1.0 - ((y - cloud) / 17.0).abs();
                let sky = mix(rgb(0x0d0e1c), rgb(0x211c3a), glow);
                // The ring is a circle that is seen from the side, and it is tilted.
                let along = planet * 0.95 + down * 0.31;
                let across = down * 0.95 - planet * 0.31;
                let ring = along.hypot(across * 3.4);
                // The light comes from the left and from above.
                let shadow = (planet * 0.8 + down * 0.6) / RADIUS * 0.5 + 0.5;
                let band = 0.08 * (across * 0.9).sin();
                let ball = mix(rgb(0x483a62), rgb(0x171329), shadow + band);
                let distance = planet.hypot(down);
                let below = mix(sky, ball, edge(distance - RADIUS));
                // Far from the middle a square covers more of a circle seen from the side.
                let soft = 1.0 + 2.4 * (across * 3.4 / ring.max(1.0)).abs();
                let part = edge(((ring - 18.0).abs() - 3.0) / soft);
                let is_behind = across < 0.0 && distance < RADIUS;
                let part = if is_behind { 0.0 } else { part * 0.9 };
                let light = mix(rgb(0x4a4063), rgb(0x3a3250), (along + 21.0) / 42.0);
                let is_sky = distance > RADIUS + 1.0 && part == 0.0;
                (mix(below, light, part), is_sky)
            }
        }
    }
}

/// How much of a square is inside, if its middle is so far outside: the edges look round.
fn edge(outside: f32) -> f32 {
    (0.5 - outside).clamp(0.0, 1.0)
}

/// How much of a square is in an ellipse around `middle`, which is turned by `angle`.
fn ellipse(x: f32, y: f32, middle: (f32, f32), radius: (f32, f32), angle: f32) -> f32 {
    let (x, y) = (x - middle.0, y - middle.1);
    // Most squares are far away.
    if x.abs().max(y.abs()) > radius.0.max(radius.1) + 1.0 {
        return 0.0;
    }
    let (sin, cos) = angle.sin_cos();
    let (along, across) = (x * cos + y * sin, y * cos - x * sin);
    let outside = (along / radius.0).hypot(across / radius.1) - 1.0;
    edge(outside * radius.0.min(radius.1))
}

/// A color, and how much of the square has it.
struct Paint(Rgb, f32);

impl Paint {
    fn over(self, below: Rgb) -> Rgb {
        mix(below, self.0, self.1)
    }

    /// Puts more paint on it.
    fn add(&mut self, color: u32, part: f32) {
        let all = part + self.1 * (1.0 - part);
        if part > 0.0 {
            *self = Self(mix(self.0, rgb(color), part / all), all);
        }
    }
}

fn eclipse(sun: f32, y: f32, land: f32) -> (Rgb, bool) {
    const RADIUS: f32 = 10.0;
    let down = y - 24.0;
    let distance = sun.hypot(down);
    let sky = mix(rgb(0x2c0c17), rgb(0x3d0f1e), y / 52.0);
    // Rays of different length, more of them to the sides.
    let angle = down.atan2(sun);
    let ray = 0.5 + 0.28 * (angle * 7.0 + 0.6).sin() + 0.22 * (angle * 17.0).sin();
    let reach = 9.0 + 9.0 * ray + 5.0 * angle.cos().abs();
    let shine = (1.0 - (distance - RADIUS) / reach).clamp(0.0, 1.0);
    let crown = mix(sky, rgb(0x661727), shine * shine * 0.95);
    let ring = edge((distance - RADIUS - 0.4).abs() - 0.7);
    let crown = mix(crown, rgb(0x6f1929), ring);
    let moon = mix(crown, rgb(0x170509), edge(distance - RADIUS));
    if y > land {
        // The land gets a little light where the sun is.
        let light = 1.0 - sun.abs() / 34.0 - (y - land) / 7.0;
        return (mix(rgb(0x1a070d), rgb(0x3a0e1b), light), false);
    }
    (moon, distance > RADIUS + 14.0 && y < 44.0)
}

fn bamboo(x: f32, y: f32) -> Rgb {
    let mut color = mix(rgb(0x161d0b), rgb(0x232f10), y / 60.0);
    // Far ones first.
    for (row, apart, half, stem, knot, leaf) in [
        (1, 6.5, 0.7, 0x26330f, 0x2e3d13, 0x283610),
        (2, 12.0, 1.35, 0x2e4017, 0x384b1a, 0x314612),
    ] {
        let place = (x / apart).floor() as i32;
        for n in place - 1..=place + 1 {
            let [shift, lean, side] = [row, row + 9, row + 18].map(|kind| chance(n, kind));
            let bottom = (n as f32 + 0.2 + shift * 0.6) * apart;
            let size = half * 1.6 + 1.6;
            // Too far even for the leaves.
            if (x - bottom).abs() > size * 2.0 + 4.0 {
                continue;
            }
            let middle = bottom + (60.0 - y) * (lean - 0.5) * 0.09;
            let part = edge((x - middle).abs() - half);
            // The stems have knots at the same distance.
            let long = 7.0 + 3.0 * side;
            let knots = (y + shift * long) / long;
            let from_knot = (knots - knots.round()).abs() * long;
            let is_light = from_knot < 0.55;
            color = mix(color, rgb(if is_light { knot } else { stem }), part);
            for m in [knots.floor(), knots.ceil()] {
                // Two leaves at every second knot, at another side each time.
                let m_y = (m - shift) * long;
                if (m as i32 + n) % 2 != 0 || m_y > 44.0 {
                    continue;
                }
                let side = if m as i32 % 4 < 2 { 1.0 } else { -1.0 };
                for (away, turn) in [(1.0, 0.5), (0.75, 1.05)] {
                    let at = (middle + side * size * away, m_y + size * turn * 0.65);
                    let part = ellipse(x, y, at, (size, size * 0.24), side * turn);
                    color = mix(color, rgb(leaf), part);
                }
            }
        }
    }
    // The ground.
    mix(
        color,
        rgb(0x11170a),
        edge((57.0 - y) + 0.6 * (x * 0.9).sin()),
    )
}

/// Sits around (0, 0), about 26 wide and 32 high.
fn panda(x: f32, y: f32) -> Paint {
    const WHITE: u32 = 0x3e4834;
    const SHADE: u32 = 0x343d2b;
    const BLACK: u32 = 0x0a0d06;
    const GREEN: u32 = 0x334a14;
    let mut paint = Paint([0.0; 3], 0.0);
    if x.abs() > 21.0 || y.abs() > 20.0 {
        return paint;
    }
    let mut put = |color, middle, radius, angle| {
        paint.add(color, ellipse(x, y, middle, radius, angle));
    };
    // The body, then the legs with their soles.
    put(SHADE, (0.0, 6.5), (10.6, 10.5), 0.0);
    put(WHITE, (0.0, 6.0), (8.6, 9.0), 0.0);
    put(BLACK, (0.0, -2.2), (9.6, 4.0), 0.0);
    for side in [-1.0, 1.0] {
        put(BLACK, (side * 8.4, 14.0), (5.2, 3.9), side * -0.35);
        put(SHADE, (side * 9.6, 13.8), (2.0, 2.1), 0.0);
        put(BLACK, (side * 7.4, -14.8), (3.0, 3.0), 0.0);
    }
    put(WHITE, (0.0, -8.4), (9.8, 8.0), 0.0);
    for side in [-1.0, 1.0] {
        put(BLACK, (side * 4.2, -8.6), (2.1, 2.7), side * 0.55);
        put(WHITE, (side * 3.7, -9.1), (0.55, 0.55), 0.0);
    }
    put(BLACK, (0.0, -5.0), (1.5, 0.95), 0.0);
    put(SHADE, (0.0, -2.9), (2.4, 0.6), 0.0);
    // The stick with leaves goes to its mouth, and both arms hold it.
    put(GREEN, (6.0, -0.6), (9.5, 0.75), -0.42);
    put(GREEN, (15.2, -6.6), (3.0, 0.95), -1.0);
    put(GREEN, (16.4, -4.0), (3.2, 0.95), -0.1);
    put(BLACK, (-5.4, 3.0), (6.6, 2.6), 0.32);
    put(BLACK, (7.6, 1.2), (5.0, 2.6), -0.75);
    paint
}

fn meadow(x: f32, y: f32, mill: f32, hill: f32) -> Rgb {
    let mut color = mix(rgb(0xc3d6e6), rgb(0xd6e0e4), y / 36.0);
    // Clouds with a flat bottom.
    for (at_x, at_y, size) in [
        (14.0, 11.0, 1.0),
        (46.0, 6.5, 0.7),
        (70.0, 17.0, 1.15),
        (102.0, 9.0, 0.9),
        (138.0, 14.0, 1.1),
    ] {
        let (x, y) = ((x - at_x) / size, (y - at_y) / size);
        if x.abs() > 13.0 || y.abs() > 8.0 {
            continue;
        }
        let puffs = [
            (-6.0, 0.0, 3.6),
            (-1.5, -2.2, 4.8),
            (4.0, -0.8, 4.2),
            (8.5, 0.6, 2.8),
        ];
        let part = puffs
            .iter()
            .map(|&(at, up, radius)| edge((x - at).hypot(y - up) - radius));
        let part = part.fold(0.0, f32::max) * edge(y - 2.2);
        color = mix(color, rgb(0xdbe5ec), part * 0.9);
    }
    // The mill stands on the hill behind the field.
    let up = 37.0 - y;
    let tower = edge(mill.abs() - 2.6 + up * 0.09) * edge(up - 13.0) * edge(-up - 3.0);
    color = mix(color, rgb(0xb9c3cd), tower);
    color = mix(
        color,
        rgb(0xb0bac6),
        edge(mill.abs() - 1.9 + (up - 13.0) * 0.6) * edge(12.6 - up),
    );
    let (sin, cos) = 0.42_f32.sin_cos();
    let (along, across) = (
        mill * cos + (up - 13.0) * sin,
        (up - 13.0) * cos - mill * sin,
    );
    for (along, across) in [(along, across), (across, -along)] {
        // A sail is a pole with a cloth at one side.
        let pole = edge(across.abs() - 0.35) * edge(along.abs() - 10.0);
        let cloth_at = if along > 0.0 { across } else { -across };
        let cloth = edge((cloth_at - 1.2).abs() - 1.0) * edge((along.abs() - 6.2).abs() - 3.4);
        color = mix(color, rgb(0xb0bac6), pole.max(cloth * 0.75));
    }
    if y < hill {
        return color;
    }
    // The wind goes over the grass in waves.
    let wind = (x * 0.16 - y * 0.42 + 1.4 * (x * 0.05 + y * 0.1).sin()).sin();
    let deep = (y - hill) / 24.0;
    let grass = mix(rgb(0xc2d4b4), rgb(0xb0c9a1), deep);
    let grass = mix(grass, rgb(0xd0dcb6), (wind - 0.45) * 1.3);
    // Blades in front, all bent by the wind.
    blades(x, y, grass)
}

fn blades(x: f32, y: f32, mut color: Rgb) -> Rgb {
    for (row, apart, ground, height, tone) in [
        (3, 2.3, 60.0, 13.0, 0xaec99f),
        (4, 3.1, 62.0, 18.0, 0xa6c298),
    ] {
        // The higher, the more a blade is bent, so look for it further to the left.
        let up = ground - y;
        let place = ((x - up * up * 0.028) / apart).floor() as i32;
        for n in place - 1..=place + 1 {
            let [shift, size] = [row, row + 9].map(|kind| chance(n, kind));
            let height = height * (0.6 + 0.4 * size);
            let middle = (n as f32 + shift) * apart + up * up * 0.028;
            if up < height {
                let half = 0.85 * (1.0 - up / height) + 0.15;
                color = mix(color, rgb(tone), edge((x - middle).abs() - half));
            }
            // Some have a flower.
            if size > 0.72 {
                let at = (n as f32 + shift) * apart + height * height * 0.028;
                let part = ellipse(x, y, (at, ground - height), (1.2, 1.2), 0.0);
                let flower = if shift > 0.5 { 0xe8c9b8 } else { 0xebdcae };
                color = mix(color, rgb(flower), part);
            }
        }
    }
    color
}

/// Whether a square belongs to a row of pines that stand `apart` from each other on the `ground`.
fn pine(x: f32, y: f32, apart: f32, ground: f32, height: f32, row: i32) -> bool {
    if y > ground + 8.0 {
        return true;
    }
    let place = (x / apart).floor() as i32;
    (place - 1..=place + 1).any(|n| {
        let [shift, size] = [row, row + 9].map(|kind| chance(n, kind));
        let middle = (n as f32 + 0.25 + shift * 0.5) * apart;
        let down = y - (ground + 8.0 - height * (0.55 + size * 0.45));
        // Every branch is wider than the one above it.
        let half = 0.35 + down * 0.17 + (down % 3.0) * 0.38;
        down >= 0.0 && (x - middle).abs() < half
    })
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;

    use super::*;

    const BACK: Color = Color::Rgb(1, 2, 3);
    const ALL: [Art; 5] = [
        Art::Eclipse,
        Art::Panda,
        Art::Meadow,
        Art::Forest,
        Art::Space,
    ];

    impl Art {
        /// Everything that can be behind a text.
        pub fn colors(self, back: Color) -> Vec<Color> {
            let mut buf = Buffer::empty(Rect::new(0, 0, 120, 50));
            buf.set_style(buf.area, Style::new().bg(back));
            let area = buf.area;
            self.paint(&mut None, &mut buf, area, back);
            let half = |cell: &Cell| (cell.symbol() == "▀").then_some(cell.fg);
            let cells = buf.content().iter();
            cells
                .flat_map(|c| [Some(c.bg), half(c)])
                .flatten()
                .collect()
        }
    }

    #[test]
    fn keeps_the_text_and_the_selected_row() {
        let mut kept = None;
        for art in ALL {
            let mut buf = Buffer::empty(Rect::new(0, 0, 60, 24));
            buf.set_style(buf.area, Style::new().bg(BACK));
            let text = "Ядра на asm!  界 · ok";
            for y in 0..24 {
                buf.set_string(9, y, text, Style::new().fg(Color::Rgb(9, 9, 9)));
            }
            buf.set_style(Rect::new(0, 7, 60, 1), Style::new().bg(Color::Rgb(7, 7, 7)));
            let before = buf.clone();
            art.paint(&mut kept, &mut buf, Rect::new(1, 2, 40, 20), BACK);
            for y in 0..24 {
                for x in 0..60 {
                    let (old, new) = (&before[(x, y)], &buf[(x, y)]);
                    let is_painted = (1..41).contains(&x) && (2..22).contains(&y) && y != 7;
                    if !is_painted {
                        assert_eq!(old, new, "{x} {y}");
                    } else if (9..30).contains(&x) {
                        assert_eq!(old.symbol(), new.symbol(), "{x} {y}");
                        // The second half of a wide character is never drawn.
                        assert!(new.bg != BACK, "{x} {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn fits_into_every_window() {
        let mut kept = None;
        for art in ALL {
            for (width, height) in [(0, 0), (1, 0), (0, 1), (1, 1), (3, 200), (500, 2), (9, 9)] {
                let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
                buf.set_style(buf.area, Style::new().bg(BACK));
                art.paint(
                    &mut kept,
                    &mut buf,
                    Rect::new(0, 0, width + 5, height + 5),
                    BACK,
                );
                assert!(buf.content().iter().all(|cell| cell.bg != BACK));
            }
        }
    }
}
