//! The nixie tube clock face (`--font nixie`): thin wire digits in glass tubes,
//! shaped after the IN-8-2 (a real 5, a comma at the bottom right).
//!
//! Each cell is a `▀` whose foreground is the upper pixel and whose
//! background is the lower one, so the tubes are a small true-color image:
//! anti-aliased wires, glow, unlit cathodes and glass. For effects the
//! target chars are the wires alone, as `▀▄█` (like the block font); the
//! image is drawn when the clock is at rest.

use std::{cell::RefCell, f32::consts::PI, rc::Rc};

use crate::{
    effects::Effect,
    font::{Glyphs, NO_OWNER},
    glow::{add_light, blur, from_linear, is_light, kernel, mix, rgbf, to_linear, to_rgb},
    pixels::{behind, blend, block, blocks, encode, halves},
    scene::{Scene, TICK_FX},
    term::{Cell, Frame},
    theme::Rgb,
    util::hash,
};

/// What separates hours, minutes and seconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Separator {
    /// Two neon dots, like a colon
    Colon,
    /// One small square neon dot at the bottom, like a lamp between the tubes
    Dot,
    /// No separator, only a gap
    #[value(name = "none")]
    Off,
}

/// How small tubes (narrower than `SMALL_TUBE_W`) are drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum SmallTubes {
    /// Octants in terminals known to draw them (Ghostty, Alacritty, foot, kitty), else half blocks
    Auto,
    /// Octants: thin wires and the glass outline at twice the resolution, no glow
    Octant,
    /// Half blocks like big tubes, with glow and unlit symbols
    Half,
}

impl SmallTubes {
    /// Whether small tubes use octants here.
    pub fn octants(self) -> bool {
        match self {
            SmallTubes::Octant => true,
            SmallTubes::Half => false,
            SmallTubes::Auto => {
                let var = |k: &str| std::env::var(k).unwrap_or_default();
                var("TERM_PROGRAM").eq_ignore_ascii_case("ghostty")
                    || var("TERM") == "xterm-ghostty"
                    || std::env::var_os("ALACRITTY_WINDOW_ID").is_some()
                    || std::env::var_os("KITTY_WINDOW_ID").is_some()
                    || var("TERM").starts_with("foot")
            }
        }
    }
}

/// The color of the lit digits.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Tint {
    /// Neon orange, like a real tube
    Neon,
    /// The theme's colors, held still
    Theme,
    /// One theme color (its first) for all digits, no gradient
    ThemeSolid,
    /// The theme's colors drifting across the tubes like the other fonts
    /// (more CPU: every tube is drawn anew each frame)
    ThemeHeavy,
}

/// The parts of the look that can be switched (from the command line).
#[derive(Clone, Copy, PartialEq, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "independent on/off CLI flags")]
pub struct Style {
    pub glass: bool,
    /// A tip on top of the glass, where the tube was sealed.
    pub glass_tip: bool,
    /// How strongly the unlit cathodes show, 0..=1.
    pub unlit: f32,
    /// Glow strength, 0..=1.
    pub glow: f32,
    /// Brightness of the lit digits and their light, 0..=1.
    pub brightness: f32,
    pub tint: Tint,
    pub separator: Separator,
    /// Small tubes drawn with octants (`SmallTubes::octants`).
    pub octants: bool,
    /// Separator lit only every other second.
    pub blink: bool,
    pub flicker: bool,
    /// Effects light the glass (`bloom`).
    pub effect_glow: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            glass: true,
            glass_tip: false,
            unlit: 0.3,
            glow: 0.6,
            brightness: 1.0,
            tint: Tint::Neon,
            separator: Separator::Colon,
            octants: false,
            blink: false,
            flicker: false,
            effect_glow: true,
        }
    }
}

/// Digit box, in digit units: x 0..1, y 0..`H` (y down), the IN-8-2's 12 x 18 mm.
const H: f32 = 1.6;
/// Room around the digit box inside a tube (glass, glow).
const PAD: f32 = 0.32;
/// Wire width.
const STROKE: f32 = 0.085;
/// The comma cathode, at the bottom right of the digit.
const COMMA: (f32, f32) = (1.14, 1.55);
/// The colon's dots: their heights and radius.
const DOTS: [f32; 2] = [0.55, 1.05];
const DOT_R: f32 = 0.07;
/// The single dot: its height and half its side (it's a small square).
const DOT_Y: f32 = 1.5;
const DOT_HALF: f32 = 0.08;
/// Height of the tip on top of the glass (--glass-tip).
const TIP: f32 = 0.16;
/// How far the glow reaches.
const GLOW_R: f32 = 0.09;
/// How far a lamp lights its glass (the rim and streak).
const NEAR_R: f32 = 0.35;
/// Title tubes: the widest, and the narrowest in which letters still read.
const TITLE_TUBE_W: usize = 16;
const MIN_TITLE_TUBE_W: usize = 10;
/// Tubes narrower than this are small: with `Style::octants`, drawn in
/// octants (wires and glass outline only), which stay readable down to
/// `MIN_FINE_TUBE_W`.
const SMALL_TUBE_W: usize = 10;
const MIN_FINE_TUBE_W: usize = 5;
/// The symbols' height in small tubes, down to the comma's tail.
const FINE_BOX_H: f32 = H + 0.15;
/// Narrowest tube, in cells; below that the clock uses another font.
const MIN_TUBE_W: usize = 7;
/// Half-block tubes narrower than this have less glow and fainter unlit
/// cathodes (`Style::sized`): a wire is a pixel or two there, and both
/// blur into it.
const FULL_LOOK_W: usize = 14;
/// What's left of the glow and the unlit cathodes in the smallest such tubes.
const SMALL_GLOW: f32 = 0.4;
const SMALL_UNLIT: f32 = 0.0;

impl Style {
    /// The narrowest tubes for the clock, and for a title.
    fn min_tube(self) -> usize {
        if self.octants { MIN_FINE_TUBE_W } else { MIN_TUBE_W }
    }

    /// How strongly a lit lamp glows now, flaring with the alert `pulse`.
    fn lamp(self, pulse: f32) -> f32 {
        self.glow * 1.4 * (1.0 + 2.0 * pulse)
    }

    fn min_title_tube(self) -> usize {
        if self.octants {
            MIN_FINE_TUBE_W
        } else {
            MIN_TITLE_TUBE_W
        }
    }

    /// This look for tubes `tube_w` cells wide: in small half-block tubes the
    /// glow (and with it the lit rim) and the unlit cathodes fade towards the
    /// smallest, where at full strength they washed over the few pixels a
    /// wire has and the digits turned muddy.
    fn sized(self, tube_w: usize) -> Style {
        if self.per_cell(tube_w) != 1 || tube_w >= FULL_LOOK_W {
            return self;
        }
        let k = tube_w.saturating_sub(MIN_TUBE_W) as f32 / (FULL_LOOK_W - MIN_TUBE_W) as f32;
        Style {
            glow: self.glow * (SMALL_GLOW + (1.0 - SMALL_GLOW) * k),
            unlit: self.unlit * (SMALL_UNLIT + (1.0 - SMALL_UNLIT) * k),
            ..self
        }
    }

    /// Pixels per cell column for tubes `tube_w` wide: 2 drawn in octants.
    fn per_cell(self, tube_w: usize) -> usize {
        if self.octants && tube_w < SMALL_TUBE_W { 2 } else { 1 }
    }
}
/// Steps of the crossfade when a digit changes.
const FADE_STEPS: f32 = 8.0;
const NEON: Rgb = Rgb::hex("#ff6e14");
const NEON_HOT: Rgb = Rgb::hex("#ffdcaa");
const UNLIT: Rgb = Rgb::hex("#5f5048");
const GLASS: Rgb = Rgb::hex("#464650");

type Pt = (f32, f32);

fn arc(c: Pt, r: Pt, a0: f32, a1: f32, n: usize) -> Vec<Pt> {
    (0..=n)
        .map(|i| {
            let a = (a0 + (a1 - a0) * i as f32 / n as f32) * PI / 180.0;
            (c.0 + r.0 * a.cos(), c.1 + r.1 * a.sin())
        })
        .collect()
}

fn bezier(p0: Pt, p1: Pt, p2: Pt, n: usize) -> Vec<Pt> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let (a, b, c) = ((1.0 - t) * (1.0 - t), 2.0 * (1.0 - t) * t, t * t);
            (a * p0.0 + b * p1.0 + c * p2.0, a * p0.1 + b * p1.1 + c * p2.1)
        })
        .collect()
}

/// The wire of digit `d` as polylines (angles in degrees, y down).
fn strokes(d: u8) -> Vec<Vec<Pt>> {
    let six = || {
        vec![
            bezier((0.85, 0.02), (0.1, 0.25), (0.05, 1.17), 16),
            arc((0.5, 1.17), (0.45, 0.43), 0.0, 360.0, 48),
        ]
    };
    match d {
        0 => vec![arc((0.5, 0.8), (0.5, 0.8), 0.0, 360.0, 64)],
        1 => vec![vec![(0.5, 0.0), (0.5, H)]],
        2 => {
            let mut s = arc((0.5, 0.45), (0.45, 0.45), 180.0, 400.0, 32);
            s.extend([(0.0, H), (1.0, H)]);
            vec![s]
        }
        // Flat top, a diagonal to the middle, then the round bottom.
        3 => {
            let mut s = vec![(0.05, 0.0), (0.95, 0.0)];
            // Across 0.05..0.95 like the bar, the tail (at 160°) ending right
            // under the bar's left end, so hinting puts both on one column.
            let r = 0.9 / (1.0 + 20_f32.to_radians().cos());
            s.extend(arc((0.95 - r, 1.16), (r, 0.45), -100.0, 160.0, 52));
            vec![s]
        }
        4 => vec![vec![(0.75, H), (0.75, 0.0), (0.0, 1.1), (1.0, 1.1)]],
        5 => {
            // The upright leans, its foot right over where the tail ends
            // (x of the arc at 515°), so hinting puts both on one column.
            // The bar ends right over the bowl's right side: a little short of
            // it, hinting both onto one pixel flattened the bowl.
            let mut s = vec![
                (0.95, 0.0),
                (0.132, 0.0),
                (0.5 + 0.45 * 155_f32.to_radians().cos(), 0.8),
            ];
            s.extend(arc((0.5, 1.17), (0.45, 0.43), 215.0, 515.0, 60));
            // Across 0.05..0.95 like the 3 and the 6: drawn from 0.09 it
            // came out a column narrower and off center (`digits_are_centered`).
            let left = s[2].0;
            vec![
                s.into_iter()
                    .map(|(x, y)| (0.05 + (x - left) * 0.9 / (0.95 - left), y))
                    .collect(),
            ]
        }
        6 => six(),
        7 => vec![vec![(0.0, 0.0), (1.0, 0.0), (0.3, H)]],
        // Two loops that touch (at 0.78): crossing, their turns were two
        // rows a hair apart, and a waist hinted onto one became a bar.
        8 => vec![
            arc((0.5, 0.4), (0.38, 0.38), 0.0, 360.0, 40),
            arc((0.5, 1.19), (0.45, 0.41), 0.0, 360.0, 48),
        ],
        // The 6 turned around.
        _ => six()
            .into_iter()
            .map(|s| s.into_iter().map(|(x, y)| (1.0 - x, H - y)).collect())
            .collect(),
    }
}

/// The digits drawn by hand for the smallest tubes in octants (10x16
/// pixels, `MIN_FINE_TUBE_W`; rows 2-12): drawn from the wires they came
/// out lumpy there (a candle for an 8, two-pixel knots in the 5, 6 and 9).
/// So, as pixel artists clean up art shrunk to a few pixels, one-pixel
/// wires all six pixels wide, flat four-pixel tops and bottoms, even
/// stairs, the 9 the 6 turned around. Bigger tubes draw from `strokes`.
const DRAWN: [[&str; 11]; 10] = [
    [
        "...####...",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "...####...",
    ],
    [
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
        ".....#....",
    ],
    [
        "...####...",
        "..#....#..",
        ".......#..",
        ".......#..",
        "......#...",
        ".....#....",
        "....#.....",
        "...#......",
        "..#.......",
        "..#.......",
        "..######..",
    ],
    [
        "..######..",
        "......#...",
        ".....#....",
        "....#.....",
        "....###...",
        ".......#..",
        ".......#..",
        ".......#..",
        ".......#..",
        "..#....#..",
        "...####...",
    ],
    [
        "......#...",
        ".....##...",
        ".....##...",
        "....#.#...",
        "....#.#...",
        "...#..#...",
        "...#..#...",
        "..######..",
        "......#...",
        "......#...",
        "......#...",
    ],
    [
        "..######..",
        "..#.......",
        "..#.......",
        "..#.......",
        "..#####...",
        ".......#..",
        ".......#..",
        ".......#..",
        ".......#..",
        "..#....#..",
        "...####...",
    ],
    [
        ".....##...",
        "....#.....",
        "...#......",
        "..#.......",
        "..#.......",
        "..#####...",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "...####...",
    ],
    [
        "..######..",
        ".......#..",
        "......#...",
        "......#...",
        ".....#....",
        ".....#....",
        ".....#....",
        "....#.....",
        "....#.....",
        "...#......",
        "...#......",
    ],
    [
        "...####...",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "...####...",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "...####...",
    ],
    [
        "...####...",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "..#....#..",
        "...#####..",
        ".......#..",
        ".......#..",
        "......#...",
        ".....#....",
        "...##.....",
    ],
];

/// Where `DRAWN` goes in a tube: its size in pixels and its first row.
const DRAWN_AT: (usize, usize, usize) = (10, 16, 2);

/// The wire of symbol `c` (letters after the IN-15's: tall, full width,
/// upright sides), as polylines like `strokes`.
#[allow(clippy::too_many_lines, reason = "a table of glyphs")]
fn symbol_strokes(c: char) -> Vec<Vec<Pt>> {
    let o = || arc((0.5, 0.8), (0.5, 0.8), 0.0, 360.0, 64);
    let p = || {
        let mut s = vec![(0.05, H), (0.05, 0.0), (0.55, 0.0)];
        s.extend(arc((0.55, 0.42), (0.4, 0.42), -90.0, 90.0, 24));
        s.extend([(0.55, 0.84), (0.05, 0.84)]);
        vec![s]
    };
    let dot = |x: f32| vec![(x, 1.5), (x, 1.52)];
    let join = |mut a: Vec<Pt>, b: &[Pt]| {
        a.extend_from_slice(b);
        a
    };
    match c {
        'A' => vec![vec![(0.0, H), (0.5, 0.0), (1.0, H)], vec![(0.2, 1.0), (0.8, 1.0)]],
        'B' => vec![
            vec![(0.05, 0.0), (0.05, H)],
            join(
                join(
                    vec![(0.05, 0.0), (0.58, 0.0)],
                    &arc((0.58, 0.38), (0.35, 0.38), -90.0, 90.0, 24),
                ),
                &[(0.58, 0.76), (0.05, 0.76)],
            ),
            join(
                join(
                    vec![(0.05, 0.76), (0.6, 0.76)],
                    &arc((0.6, 1.18), (0.38, 0.42), -90.0, 90.0, 24),
                ),
                &[(0.6, H), (0.05, H)],
            ),
        ],
        'C' => vec![arc((0.55, 0.8), (0.5, 0.8), 315.0, 45.0, 48)],
        'D' => vec![
            vec![(0.05, 0.0), (0.05, H)],
            join(
                join(
                    vec![(0.05, 0.0), (0.4, 0.0)],
                    &arc((0.4, 0.8), (0.55, 0.8), -90.0, 90.0, 40),
                ),
                &[(0.4, H), (0.05, H)],
            ),
        ],
        'E' => vec![
            vec![(0.95, 0.0), (0.05, 0.0), (0.05, H), (0.95, H)],
            vec![(0.05, 0.78), (0.75, 0.78)],
        ],
        'F' => vec![
            vec![(0.95, 0.0), (0.05, 0.0), (0.05, H)],
            vec![(0.05, 0.78), (0.75, 0.78)],
        ],
        'G' => vec![join(
            arc((0.55, 0.8), (0.5, 0.8), 315.0, 30.0, 48),
            &[(0.98, 0.85), (0.55, 0.85)],
        )],
        'H' => vec![
            vec![(0.05, 0.0), (0.05, H)],
            vec![(0.95, 0.0), (0.95, H)],
            vec![(0.05, 0.78), (0.95, 0.78)],
        ],
        'I' => vec![
            vec![(0.5, 0.0), (0.5, H)],
            vec![(0.25, 0.0), (0.75, 0.0)],
            vec![(0.25, H), (0.75, H)],
        ],
        'J' => vec![join(
            vec![(0.8, 0.0), (0.8, 1.15)],
            &arc((0.45, 1.15), (0.35, 0.45), 0.0, 180.0, 24),
        )],
        'K' => vec![
            vec![(0.05, 0.0), (0.05, H)],
            vec![(0.95, 0.0), (0.05, 0.9)],
            vec![(0.35, 0.62), (0.95, H)],
        ],
        'L' => vec![vec![(0.05, 0.0), (0.05, H), (0.9, H)]],
        'M' => vec![vec![(0.05, H), (0.05, 0.0), (0.5, 0.9), (0.95, 0.0), (0.95, H)]],
        'N' => vec![vec![(0.05, H), (0.05, 0.0), (0.95, H), (0.95, 0.0)]],
        'O' => vec![o()],
        'P' => p(),
        'Q' => vec![o(), vec![(0.6, 1.2), (1.0, 1.65)]],
        'R' => {
            let mut r = p();
            r.push(vec![(0.45, 0.84), (0.95, H)]);
            r
        }
        'S' => {
            // The tail (at 150°) ends right under the upper bowl's left side,
            // so hinting puts both on one column.
            let r = 0.88 / (1.0 + 30_f32.to_radians().cos());
            vec![
                arc((0.5, 0.42), (0.43, 0.4), -30.0, -270.0, 32),
                join(vec![(0.5, 0.82)], &arc((0.95 - r, 1.21), (r, 0.39), -90.0, 150.0, 32)),
            ]
        }
        'T' => vec![vec![(0.0, 0.0), (1.0, 0.0)], vec![(0.5, 0.0), (0.5, H)]],
        'U' => vec![join(
            join(
                vec![(0.05, 0.0), (0.05, 1.1)],
                &arc((0.5, 1.1), (0.45, 0.5), 180.0, 0.0, 32),
            ),
            &[(0.95, 1.1), (0.95, 0.0)],
        )],
        'V' => vec![vec![(0.0, 0.0), (0.5, H), (1.0, 0.0)]],
        // The IN-15B's W: an M upside down.
        'W' => vec![vec![(0.05, 0.0), (0.05, H), (0.5, 0.75), (0.95, H), (0.95, 0.0)]],
        'X' => vec![vec![(0.0, 0.0), (1.0, H)], vec![(1.0, 0.0), (0.0, H)]],
        'Y' => vec![vec![(0.0, 0.0), (0.5, 0.8), (1.0, 0.0)], vec![(0.5, 0.8), (0.5, H)]],
        'Z' => vec![vec![(0.05, 0.0), (0.95, 0.0), (0.05, H), (0.95, H)]],
        'd' => vec![
            vec![(0.92, 0.0), (0.92, H)],
            arc((0.5, 1.1), (0.42, 0.5), 0.0, 360.0, 48),
        ],
        'h' => vec![
            vec![(0.08, 0.0), (0.08, H)],
            join(
                join(vec![(0.08, 1.0)], &arc((0.48, 1.0), (0.4, 0.4), 180.0, 360.0, 24)),
                &[(0.88, 1.0), (0.88, H)],
            ),
        ],
        'm' => vec![
            vec![(0.05, H), (0.05, 0.6)],
            join(
                arc((0.275, 0.95), (0.225, 0.35), 180.0, 360.0, 20),
                &[(0.5, 0.95), (0.5, H)],
            ),
            join(
                arc((0.725, 0.95), (0.225, 0.35), 180.0, 360.0, 20),
                &[(0.95, 0.95), (0.95, H)],
            ),
        ],
        '+' => vec![vec![(0.5, 0.45), (0.5, 1.15)], vec![(0.15, 0.8), (0.85, 0.8)]],
        '-' => vec![vec![(0.2, 0.8), (0.8, 0.8)]],
        '!' => vec![vec![(0.5, 0.0), (0.5, 1.15)], dot(0.5)],
        '?' => vec![
            join(
                arc((0.5, 0.4), (0.4, 0.38), 200.0, 450.0, 32),
                &[(0.5, 0.78), (0.5, 1.15)],
            ),
            dot(0.5),
        ],
        '/' => vec![vec![(0.9, 0.0), (0.1, H)]],
        '\'' => vec![vec![(0.5, 0.0), (0.5, 0.4)]],
        ',' => vec![vec![(0.55, 1.35), (0.55, 1.5), (0.4, 1.75)]],
        '.' => vec![dot(0.5)],
        _ => vec![],
    }
}

/// A tube's set of cathodes, stacked like the digits 0-9 are: the digits
/// (and the comma), or a group of letters or signs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Digits,
    Letters(u8),
    /// `d`, `h`, `m` after a number: `2d 03:04:05`, `1h 05m`.
    Units,
    Signs,
}

/// The symbols of the groups other than the digits, in cathode order.
const LETTER_GROUPS: [&str; 3] = ["ABCDEFGHIJK", "LMNOPQRSTUV", "WXYZ"];
const UNITS: &str = "dhm";
const SIGNS: &str = "+-!?/',.";

impl Group {
    fn symbols(self) -> &'static str {
        match self {
            Group::Digits => "0123456789",
            Group::Letters(n) => LETTER_GROUPS[usize::from(n)],
            Group::Units => UNITS,
            Group::Signs => SIGNS,
        }
    }

    /// The wires of cathode `k`.
    fn strokes(self, k: u8) -> Vec<Vec<Pt>> {
        match self {
            Group::Digits => strokes(k),
            g => g
                .symbols()
                .chars()
                .nth(usize::from(k))
                .map_or_else(Vec::new, symbol_strokes),
        }
    }
}

/// The tube and cathode for `c`; `after_digit` makes `d`, `h`, `m` units.
fn cathode(c: char, after_digit: bool) -> Option<(Group, u8)> {
    if let Some(d) = c.to_digit(10) {
        return Some((Group::Digits, d as u8));
    }
    let find = |g: Group, c: char| g.symbols().find(c).map(|k| (g, k as u8));
    if after_digit && let Some(found) = find(Group::Units, c) {
        return Some(found);
    }
    let up = c.to_ascii_uppercase();
    (0..3u8)
        .find_map(|n| find(Group::Letters(n), up))
        .or_else(|| find(Group::Signs, c))
}

fn seg_dist(p: Pt, a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0)
    };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// Hint a symbol's wires (`lines`, `s` pixels a unit) like a font hinter:
/// vertical and horizontal wires, and where curves turn (a 0's top and
/// sides, a 3's bottom), go onto pixel centers, and the points between
/// move along in proportion, per axis (TrueType's IUP). Between two pixels
/// a thin wire lights both at half strength: two dim rows where the curve
/// runs flat, beside the hot single row of a wire that sits on one.
fn hint(lines: &[Vec<Pt>], s: f32, v0: f32) -> Vec<Vec<Pt>> {
    let (xs, ys) = (anchors(lines, |p| p.0, s, PAD), anchors(lines, |p| p.1, s, v0));
    lines
        .iter()
        .map(|l| {
            let (xs, ys) = (anchors_of(l, |p| p.0, &xs), anchors_of(l, |p| p.1, &ys));
            l.iter().map(|&(x, y)| (warp(&xs, x), warp(&ys, y))).collect()
        })
        .collect()
}

/// The hinting along one axis (`at` reads it): where a wire is straight
/// across it or a line turns back on it (an extreme, `turns_at`), the
/// nearest pixel center, as (where it is, where it goes); `warp` moves the
/// points between those.
fn anchors(lines: &[Vec<Pt>], at: impl Fn(Pt) -> f32, s: f32, off: f32) -> Vec<(f32, f32)> {
    let center = |u: f32| (((u + off) * s).floor() + 0.5) / s - off;
    let mut marks: Vec<f32> = lines.iter().flat_map(|l| turns_at(l, &at)).collect();
    marks.sort_by(f32::total_cmp);
    marks.dedup_by(|a, b| *a - *b < 1e-6);
    let px = 1.0 / s;
    // Marks under half a pixel apart go together (an 8's loops touching: one
    // waist row), also with a pixel's edge between them: else they came out
    // a whole pixel apart at some sizes.
    let groups: Vec<&[f32]> = marks.chunk_by(|a, b| b - a < px / 2.0).collect();
    // Where each group is: the outer mark for the outer ones, so the symbol
    // keeps its size, else the middle.
    let last = groups.len().saturating_sub(1);
    let spots: Vec<f32> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| match i {
            0 if last > 0 => g[0],
            _ if i == last && last > 0 => g[g.len() - 1],
            _ => g[0].midpoint(g[g.len() - 1]),
        })
        .collect();
    // Each group on its nearest pixel center. Of two on one center, one
    // moves to the next, so nothing between them is squeezed away (merging
    // marks up to a pixel apart took a fifth off an A) and every mark stays
    // within a pixel or so of where it was. Which one moves is the same on
    // both sides of a mirrored symbol.
    let mut t: Vec<f32> = spots.iter().map(|&u| center(u)).collect();
    for i in 1..t.len() {
        t[i] = t[i].max(t[i - 1]);
        if t[i] - t[i - 1] > px / 2.0 {
            continue;
        }
        // The inner one of the two moves, so the symbol keeps its size; an
        // outer one only with no room inside (then it grows a pixel), else
        // the one farther from the center.
        let room_below = i >= 2 && t[i - 1] - t[i - 2] > 1.5 * px;
        let up = if i == 1 {
            true
        } else if i == t.len() - 1 {
            !room_below
        } else {
            (spots[i] - t[i]).abs() >= (spots[i - 1] - t[i - 1]).abs() || !room_below
        };
        if up {
            t[i] += px;
        } else {
            t[i - 1] -= px;
        }
    }
    groups
        .iter()
        .zip(t)
        .flat_map(|(g, t)| g.iter().map(move |&u| (u, t)))
        .collect()
}

/// The `anchors` that move `line`: where one of its own marks shares a pixel
/// center with other wires' marks, only its own. All of them would put what
/// it has between them on that center too: a B's lower bowl, a little wider
/// than the upper one, got a straight wall for a side.
fn anchors_of(line: &[Pt], at: impl Fn(Pt) -> f32, anchors: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let marks = turns_at(line, at);
    let own = |a: f32| marks.iter().any(|m| (m - a).abs() < 2e-6);
    let shared = |t: f32| anchors.iter().any(|&(a, ta)| (ta - t).abs() < 1e-6 && own(a));
    anchors.iter().copied().filter(|&(a, t)| own(a) || !shared(t)).collect()
}

/// Where the hinting puts `u`: in proportion between the `anchors` around it.
fn warp(anchors: &[(f32, f32)], u: f32) -> f32 {
    let i = anchors.partition_point(|&(a, _)| a <= u);
    match (i.checked_sub(1).map(|j| anchors[j]), anchors.get(i)) {
        (Some((a, ta)), Some(&(b, tb))) => ta + (u - a) * (tb - ta) / (b - a),
        (Some((a, ta)), None) | (None, Some(&(a, ta))) => u + ta - a,
        (None, None) => u,
    }
}

/// Where `line` turns back along an axis (`at`), runs straight across it,
/// or ends: points both neighbors are on the same side of, or level with
/// one, and an open line's ends. A closed line (a 0) wraps around.
fn turns_at(line: &[Pt], at: impl Fn(Pt) -> f32) -> Vec<f32> {
    let closed = line.len() > 2 && {
        let (a, b) = (line[0], line[line.len() - 1]);
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    };
    let pts = if closed { &line[..line.len() - 1] } else { line };
    let n = pts.len();
    (0..n)
        .filter_map(|i| {
            let v = at(pts[i]);
            let (prev, next) = if closed {
                (at(pts[(i + n - 1) % n]), at(pts[(i + 1) % n]))
            } else if i == 0 || i == n - 1 {
                // An open line's ends: where it ends (a 1's top and foot: else
                // the end falls between two pixels and neither is lit full).
                return Some(v);
            } else {
                (at(pts[i - 1]), at(pts[i + 1]))
            };
            let (a, b) = (v - prev, v - next);
            (a * b > 0.0 || a.abs() < 1e-6 || b.abs() < 1e-6).then_some(v)
        })
        .collect()
}

/// Glow allowed at pixel `p` of `n` (`s` pixels per unit): none at the edges.
fn edge_fade(p: usize, n: usize, s: f32) -> f32 {
    let d = (p.min(n - 1 - p) as f32 + 0.5) / s;
    (d / 0.25).clamp(0.0, 1.0)
}

/// What each cathode (ten digits, comma) does to one pixel when fully lit:
/// its wire's coverage, its coverage as an unlit cathode, its glow and its
/// light on the glass.
#[derive(Clone, Copy)]
struct Shade {
    core: [f32; 11],
    unlit: [f32; 11],
    halo: [f32; 11],
    near: [f32; 11],
}

/// Signed distance from `p` to a rect centered at `c` with half sizes `half`
/// and corner radius `r`.
fn rounded_rect(p: Pt, c: Pt, half: Pt, r: f32) -> f32 {
    let q = ((p.0 - c.0).abs() - half.0 + r, (p.1 - c.1).abs() - half.1 + r);
    q.0.max(0.0).hypot(q.1.max(0.0)) + q.0.max(q.1).min(0.0) - r
}

/// Signed distance from `p` to a glass tip: a nub `len` tall and `r` round
/// standing on (`x`, `top`).
fn tip(p: Pt, x: f32, top: f32, len: f32, r: f32) -> f32 {
    seg_dist(p, (x, top - len + r), (x, top)) - r
}

/// The light of a wire (`core`, its coverage over a tube `w` x `h` pixels,
/// `s` pixels a unit) reaching `r` units: the wire blurred like a bloom
/// pass, so crossings get more and ends less. Two Gaussians, fitted to fall
/// off like `exp(-d / r)` beside a straight wire, where it's 1. The glow is
/// this at `GLOW_R`; effects light the tubes with it every frame (`bloom`).
/// With `full_res`, wide blurs too run at full resolution: exact (`soft`'s
/// shortcut is up to about a level off), and quicker for the few lit pixels
/// of a resting tube's wire, which is worked out once.
fn halo<const N: usize>(core: &[[f32; N]], w: usize, h: usize, s: f32, r: f32, full_res: bool) -> Vec<[f32; N]> {
    // Weight and sigma (in `r`) of each blur.
    const BLURS: [(f32, f32); 2] = [(0.483, 0.28), (0.517, 1.237)];
    let mut out = vec![[0.0; N]; w * h];
    for (weight, sigma) in BLURS {
        for (o, b) in out.iter_mut().zip(soft(core, w, h, s, sigma * r, full_res)) {
            for c in 0..N {
                o[c] += weight * b[c];
            }
        }
    }
    out
}

/// `src` blurred by a Gaussian `sigma` units wide, scaled so a straight
/// wire's middle stays as bright. Wide blurs run at lower resolution, as
/// bloom passes do (too soft to tell): each pixel spread bilinearly over
/// the small pixels around it, and bilinear back up, so the light stays
/// centered where it was (averaging boxes moved it to the box's middle).
fn soft<const N: usize>(src: &[[f32; N]], w: usize, h: usize, s: f32, sigma: f32, full_res: bool) -> Vec<[f32; N]> {
    let sigma = sigma * s;
    let f = if full_res {
        1
    } else {
        (sigma / 1.5).floor().clamp(1.0, 4.0) as usize
    };
    let (blurred, sigma) = if f == 1 {
        (blur(src, w, h, sigma), sigma)
    } else {
        let (cw, ch) = (w.div_ceil(f), h.div_ceil(f));
        // Where pixel `j` is among the small pixels: the one up and left of
        // it, and how far on to the next across and down.
        let place = |j: usize| {
            let at = |v: usize| ((v as f32 + 0.5) / f as f32 - 0.5).max(0.0);
            let (fx, fy) = (at(j % w), at(j / w));
            let (x0, y0) = (fx as usize, fy as usize);
            (x0, y0, fx - x0 as f32, fy - y0 as f32)
        };
        let cell = |x: usize, y: usize| y.min(ch - 1) * cw + x.min(cw - 1);
        let mut small = vec![[0.0; N]; cw * ch];
        for (j, v) in src.iter().enumerate().filter(|(_, v)| v.iter().any(|&c| c != 0.0)) {
            let (x0, y0, tx, ty) = place(j);
            for (x, y, k) in [
                (x0, y0, (1.0 - tx) * (1.0 - ty)),
                (x0 + 1, y0, tx * (1.0 - ty)),
                (x0, y0 + 1, (1.0 - tx) * ty),
                (x0 + 1, y0 + 1, tx * ty),
            ] {
                let to = &mut small[cell(x, y)];
                for c in 0..N {
                    to[c] += v[c] * k / (f * f) as f32;
                }
            }
        }
        // Spreading and interpolating widen it (by about f² / 4 in variance,
        // measured), so the small blur is that much narrower.
        let small = blur(&small, cw, ch, (sigma * sigma - (f * f) as f32 / 4.0).sqrt() / f as f32);
        let lerp = |a: [f32; N], b: [f32; N], t: f32| std::array::from_fn(|c| a[c] + (b[c] - a[c]) * t);
        let up = (0..w * h).map(|j| {
            let (x0, y0, tx, ty) = place(j);
            let at = |x, y| small[cell(x, y)];
            let top = lerp(at(x0, y0), at(x0 + 1, y0), tx);
            lerp(top, lerp(at(x0, y0 + 1), at(x0 + 1, y0 + 1), tx), ty)
        });
        (up.collect(), sigma)
    };
    // What a straight wire's middle comes out at, to scale that to 1.
    let width = STROKE.max(1.0 / s);
    let across: f32 = kernel(sigma)
        .map(|(i, k)| k * cover(i.unsigned_abs() as f32 / s, width, 1.0 / s))
        .sum();
    blurred.into_iter().map(|b| b.map(|v| v / across)).collect()
}

/// Index of the comma in a pixel's distances (after the ten digits).
const COMMA_I: usize = 10;

/// Per-pixel distances for one tube size, computed once and shared.
pub struct Field {
    /// Pixels per digit unit.
    s: f32,
    /// Pixels across and down one tube.
    w: usize,
    h: usize,
    /// Top of the digit box, in units from the tube's top edge.
    v0: f32,
    /// Each group's cathodes, worked out when first needed.
    groups: RefCell<Vec<(Group, Rc<Cathodes>)>>,
    /// For each pixel: signed distance to the glass outline (< 0 inside).
    glass: Vec<f32>,
    /// For each pixel: how much glow it may show, fading out towards the
    /// tube's edges so the glow doesn't end in a visible box.
    edge: Vec<f32>,
    /// For each pixel: how much of the reflection streak inside the glass it shows.
    streak: Vec<f32>,
    /// Whether the glass has a tip on top.
    tip: bool,
    /// Pixels a cell is wide (`Style::per_cell`): 2 for octants.
    m: usize,
    /// The cells each slot was last drawn as, and what from (see
    /// `draw_lamps`), by the layout's row, the slot and whether it's lit:
    /// up to `CACHE_PER_TUBE` each, least recently used first.
    cache: RefCell<Vec<(Place, Drawn)>>,
    /// The cells each tube was last lit as under an effect, and what from
    /// (see `light_cached`), by the layout's row and the tube's position.
    lit: RefCell<Vec<Lighted>>,
}

/// A group's cathodes in one tube size.
struct Cathodes {
    /// For each pixel: the distance to each cathode's wire (digits: and the
    /// comma); unused ones are far away.
    dist: Vec<[f32; 11]>,
    /// For each pixel: what each cathode does to it, from `dist` (fixed for
    /// a tube size, so frames only weigh these by how lit each cathode is).
    shade: Vec<Shade>,
    /// Small tubes in octants: for each pixel, the cathodes (bits) whose
    /// wire lights it (`fine_pixels`); empty in half-block tubes.
    fine: Vec<u16>,
}

impl Field {
    fn new(tube_w: usize, rows: usize, with_tip: bool, m: usize) -> Field {
        let s = (tube_w * m) as f32 / (1.0 + 2.0 * PAD);
        let (w, h) = (tube_w * m, rows * 2 * m);
        let v0 = (h as f32 / s - H) / 2.0;
        // The glass: a rounded rect half a pixel inside the tube's cells,
        // lower by the tip's height if it has one.
        let inset = 0.6 / s;
        let (top, bottom) = (
            H / 2.0 - h as f32 / s / 2.0 + inset,
            H / 2.0 + h as f32 / s / 2.0 - inset,
        );
        let top = if with_tip { top + TIP } else { top };
        let (hw, hh) = (0.5 + PAD - inset, (bottom - top) / 2.0);
        let cy = top.midpoint(bottom);
        let mut glass = Vec::with_capacity(w * h);
        let mut edge = Vec::with_capacity(w * h);
        let mut streak = Vec::with_capacity(w * h);
        for py in 0..h {
            for px in 0..w {
                let p = ((px as f32 + 0.5) / s - PAD, (py as f32 + 0.5) / s - v0);
                let mut sd = rounded_rect(p, (0.5, cy), (hw, hh), 0.45);
                if with_tip {
                    sd = sd.min(tip(p, 0.5, top + 0.05, TIP + 0.05, 0.035));
                }
                glass.push(sd);
                edge.push(edge_fade(px, w, s) * edge_fade(py, h, s));
                // A thin band just inside the glass down both sides, fading
                // towards the top and bottom.
                let band = cover((sd + 0.1).abs(), 0.04_f32.max(1.0 / s), 1.0 / s);
                let side = ((0.5 - p.0).abs() - 0.3).clamp(0.0, 0.2) / 0.2;
                let along = (1.0 - (p.1 - H / 2.0).abs() / (H / 2.0 + 0.1)).clamp(0.0, 1.0);
                streak.push(band * side * along * along);
            }
        }
        Field {
            s,
            w,
            h,
            v0,
            groups: RefCell::default(),
            glass,
            edge,
            streak,
            tip: with_tip,
            m,
            cache: RefCell::default(),
            lit: RefCell::default(),
        }
    }

    /// The shared field for this tube size (a few sizes are kept: the
    /// clock's and the title's).
    fn get(tube_w: usize, rows: usize, tip: bool, m: usize) -> Rc<Field> {
        thread_local! {
            static CACHE: RefCell<Vec<Rc<Field>>> = const { RefCell::new(Vec::new()) };
        }
        CACHE.with_borrow_mut(|c| {
            if let Some(f) = c
                .iter()
                // `m` too: 7-cell tubes in octants are as many pixels as 14-cell ones in half blocks.
                .find(|f| f.m == m && f.w == tube_w * m && f.h == rows * 2 * m && f.tip == tip)
            {
                return f.clone();
            }
            let f = Rc::new(Field::new(tube_w, rows, tip, m));
            if c.len() >= 4 {
                c.remove(0);
            }
            c.push(f.clone());
            f
        })
    }

    /// The glow beside a straight wire in this tube size, by distance from
    /// it (units): what a wire's glow is at least, everywhere around it. The
    /// glow is the wire blurred, so crossings get more, but an end got only
    /// half, as if cut off; a real tube's glow wraps around the wire's end.
    fn sleeve(&self) -> impl Fn(f32) -> f32 {
        let (w, h, s) = (self.w, self.h, self.s);
        let x0 = w / 2;
        let core: Vec<[f32; 1]> = (0..w * h)
            .map(|j| {
                let d = ((j % w) as f32 - x0 as f32).abs() / s;
                [cover(d, STROKE.max(1.0 / s), 1.0 / s)]
            })
            .collect();
        let row = h / 2 * w;
        let side: Vec<f32> = halo(&core, w, h, s, GLOW_R, true)[row + x0..row + w]
            .iter()
            .map(|&[g]| g)
            .collect();
        move |d: f32| {
            let at = d.max(0.0) * s;
            let i = at as usize;
            match (side.get(i), side.get(i + 1)) {
                (Some(&a), Some(&b)) => a + (b - a) * at.fract(),
                (Some(&a), None) => a,
                _ => 0.0,
            }
        }
    }

    /// Where a point of a symbol goes in this tube: as it is, but in small
    /// tubes in octants, which have no glass and so let the symbols take
    /// the whole tube, but a pixel or two at its edges (their box reaching
    /// down to the comma, `FINE_BOX_H`).
    fn fit(&self) -> impl Fn(Pt) -> Pt {
        let (s, v0) = (self.s, self.v0);
        let fit = (self.m == 2).then(|| {
            let (w, h) = (self.w as f32, self.h as f32);
            let (x0, x1) = (1.5 / s - PAD, (w - 1.5) / s - PAD);
            let (y0, y1) = (2.5 / s - v0, (h - 2.5) / s - v0);
            let k = ((x1 - x0) / 1.0).min((y1 - y0) / FINE_BOX_H);
            (x0.midpoint(x1), y0.midpoint(y1), k)
        });
        move |(x, y): Pt| match fit {
            Some((cx, cy, k)) => (cx + (x - 0.5) * k, cy + (y - FINE_BOX_H * 0.5) * k),
            None => (x, y),
        }
    }

    /// Cathode `k` of `group`'s wires in this tube, before hinting.
    fn lines(&self, group: Group, k: u8) -> Vec<Vec<Pt>> {
        let fit = self.fit();
        group
            .strokes(k)
            .iter()
            .map(|l| l.iter().copied().map(&fit).collect())
            .collect()
    }

    /// The cathodes of `group` in this tube size.
    fn cathodes(&self, group: Group) -> Rc<Cathodes> {
        if let Some((_, c)) = self.groups.borrow().iter().find(|(g, _)| *g == group) {
            return c.clone();
        }
        let (s, v0) = (self.s, self.v0);
        let shrink = self.fit();
        let mut steps: Vec<Vec<Stair>> = Vec::new();
        let segs: Vec<Vec<(Pt, Pt)>> = (0..group.symbols().len() as u8)
            .map(|k| {
                let mut lines = hint(&self.lines(group, k), s, v0);
                if self.m == 2 {
                    let pixels = || lines.iter().flatten().map(|&p| pixel_of(p, s, v0));
                    let bounds = [
                        pixels().fold((isize::MAX, isize::MAX), |a, p| (a.0.min(p.0), a.1.min(p.1))),
                        pixels().fold((isize::MIN, isize::MIN), |a, p| (a.0.max(p.0), a.1.max(p.1))),
                    ];
                    steps.push(lines.iter_mut().flat_map(|l| even_slopes(l, bounds, s, v0)).collect());
                }
                lines
                    .iter()
                    .flat_map(|l| l.windows(2).map(|p| (p[0], p[1])).collect::<Vec<_>>())
                    .collect()
            })
            .collect();
        let mut dist = Vec::with_capacity(self.w * self.h);
        let mut shade = Vec::with_capacity(self.w * self.h);
        for py in 0..self.h {
            for px in 0..self.w {
                let p = ((px as f32 + 0.5) / s - PAD, (py as f32 + 0.5) / s - v0);
                let mut d = [f32::INFINITY; 11];
                for (k, segs) in segs.iter().enumerate() {
                    d[k] = segs
                        .iter()
                        .map(|&(a, b)| seg_dist(p, a, b))
                        .fold(f32::INFINITY, f32::min);
                }
                if group == Group::Digits {
                    let comma = shrink(COMMA);
                    d[COMMA_I] = (p.0 - comma.0).hypot(p.1 - comma.1) - DOT_R / 2.0;
                }
                dist.push(d);
                shade.push(Shade {
                    // At least a pixel wide, or small tubes' wires come out dim and uneven.
                    core: d.map(|d| cover(d, STROKE.max(1.0 / s), 1.0 / s)),
                    unlit: d.map(|d| cover(d, STROKE * 0.6, 1.0 / s)),
                    halo: [0.0; 11],
                    near: d.map(|d| (-d / NEAR_R).exp()),
                });
            }
        }
        let sleeve = self.sleeve();
        for k in 0..11 {
            let core: Vec<[f32; 1]> = shade.iter().map(|p| [p.core[k]]).collect();
            if core.iter().any(|&[c]| c > 0.0) {
                for ((p, [g]), d) in shade
                    .iter_mut()
                    .zip(halo(&core, self.w, self.h, s, GLOW_R, true))
                    .zip(&dist)
                {
                    p.halo[k] = g.max(sleeve(d[k]));
                }
            }
        }
        let fine = if self.m == 2 {
            let drawn = group == Group::Digits && (self.w, self.h) == (DRAWN_AT.0, DRAWN_AT.1);
            fine_pixels(self, &segs, &steps, drawn, &dist)
        } else {
            Vec::new()
        };
        let c = Rc::new(Cathodes { dist, shade, fine });
        self.groups.borrow_mut().push((group, c.clone()));
        c
    }

    /// Signed distance from pixel (`px`, `py`) of a separator slot `w`
    /// pixels wide to the glass of the dot's bulb: a small tube standing
    /// on the digit tubes' baseline, around the dot.
    fn bulb_dist(&self, w: usize, px: usize, py: usize) -> f32 {
        let p = (
            (px as f32 + 0.5 - w as f32 / 2.0) / self.s,
            (py as f32 + 0.5) / self.s - self.v0,
        );
        let inset = 0.6 / self.s;
        let (top, bottom) = (DOT_Y - 0.4, H / 2.0 + self.h as f32 / self.s / 2.0 - inset);
        let (hw, hh) = (w as f32 / self.s / 2.0 - inset, (bottom - top) / 2.0);
        let sd = rounded_rect(p, (0.0, top.midpoint(bottom)), (hw, hh), hw.min(0.2));
        if self.tip {
            sd.min(tip(p, 0.0, top + 0.03, 0.13, 0.03))
        } else {
            sd
        }
    }

    /// Signed distance from pixel (`px`, `py`) of a separator slot `w`
    /// pixels wide to its dots.
    fn colon_dist(&self, sep: Separator, w: usize, px: usize, py: usize) -> f32 {
        let p = (
            (px as f32 + 0.5 - w as f32 / 2.0) / self.s,
            (py as f32 + 0.5) / self.s - self.v0,
        );
        // Like the wires: on a pixel's center and at least a pixel across, or
        // small tubes show a dot under a pixel as a dim smudge over two.
        // Across, only a dot under a pixel moves (half a pixel, in a slot an
        // even number of pixels wide): a bigger one stays centered.
        let on_px = |u: f32| ((u * self.s - 0.5).round() + 0.5) / self.s;
        let y = |y: f32| on_px(y + self.v0) - self.v0;
        let half_px = 0.5 / self.s;
        let x = |r: f32| {
            if r < half_px {
                on_px(w as f32 / 2.0 / self.s) - w as f32 / 2.0 / self.s
            } else {
                0.0
            }
        };
        if sep == Separator::Dot {
            let half = DOT_HALF.max(half_px);
            return rounded_rect(p, (x(DOT_HALF), y(DOT_Y)), (half, half), 0.0);
        }
        DOTS.iter()
            .map(|&d| (p.0 - x(DOT_R)).hypot(p.1 - y(d)) - DOT_R.max(half_px))
            .fold(f32::INFINITY, f32::min)
    }
}

/// What lights up in a slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lamp {
    /// Cathode `k` of a tube with `group`'s symbols, and (digits) the comma.
    Tube {
        group: Group,
        k: u8,
        comma: bool,
    },
    /// A tube for a character none has: glass and unlit symbols only.
    Blank,
    Colon,
}

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    /// First column, row (of a line of tubes) and width, in cells.
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub lamp: Lamp,
    /// What it showed before the last change, and when that was.
    pub prev: Option<Lamp>,
    pub changed: f64,
    /// The input character it was drawn from (for the tick fade).
    pub owner: usize,
}

/// The tubes of the clock face, part of its `Glyphs`.
#[derive(Clone)]
pub struct Layout {
    pub slots: Vec<Slot>,
    /// Columns before the first tube (when stacked over a wider title), and
    /// rows above it (the title's tubes, under the clock).
    pub dx: usize,
    pub dy: usize,
    pub rows: usize,
    pub style: Style,
    field: Rc<Field>,
}

impl Layout {
    /// Carry the tick fade over from the layout shown before. Only slots
    /// drawn from input characters before `fx_until` fade.
    pub fn follow(&mut self, old: &Layout, now: f64, fx_until: usize) {
        if old.slots.len() != self.slots.len() {
            return;
        }
        for (new, old) in self.slots.iter_mut().zip(&old.slots) {
            if new.lamp == old.lamp {
                new.prev = old.prev;
                new.changed = old.changed;
            } else if new.owner < fx_until {
                new.prev = Some(old.lamp);
                new.changed = now;
            }
        }
    }
}

/// True if every char of `text` is in the nixie font.
/// Anything else gets a blank tube; only control characters and the like don't.
pub fn supports(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| !c.is_control())
}

/// The clock face for `text`, as large as fits (like the block font, a good
/// chunk of `max_w` x `max_h`), or `None` if even small tubes don't fit.
/// With `wrap` (a done-text) it may go on several lines (`wrappings`), left
/// aligned, when that gives bigger tubes.
pub fn glyphs(text: &str, max_w: usize, max_h: usize, style: Style, wrap: bool) -> Option<Glyphs> {
    if !supports(text) {
        return None;
    }
    let width = |line: &str, tube_w: usize| slots(line, tube_w, style.separator).last().map_or(0, |s| s.x + s.w);
    let fits = |lines: &[Line], tube_w: usize, w: usize, h: usize| {
        let n = lines.len();
        lines.iter().all(|(_, l)| width(l, tube_w) <= w) && n * tube_rows(tube_w) + n - 1 <= h
    };
    let ways = if wrap {
        wrappings(text, style.separator)
    } else {
        vec![vec![(0, text.to_string())]]
    };
    // The biggest tubes over all ways to break the lines (fewer lines on a tie).
    let mut best: Option<(&[Line], usize)> = None;
    for lines in &ways {
        // Several lines may take more of the height: they're all there is to see.
        let h = if lines.len() > 1 { max_h * 4 / 5 } else { max_h * 3 / 5 };
        let mut tube_w = style.min_tube();
        while fits(lines, tube_w + 1, max_w * 4 / 5, h) {
            tube_w += 1;
        }
        if fits(lines, tube_w, max_w * 4 / 5, h) && best.is_none_or(|(_, w)| tube_w > w) {
            best = Some((lines, tube_w));
        }
    }
    // Nothing fits that comfortably: the smallest tubes, if they fit at all.
    let (lines, tube_w) = best.or_else(|| {
        ways.iter()
            .find(|l| fits(l, style.min_tube(), max_w, max_h))
            .map(|l| (l.as_slice(), style.min_tube()))
    })?;
    Some(sized(lines, tube_w, style))
}

/// A line of text and the index of its first character in the whole.
type Line = (usize, String);

/// For 1 to 4 lines, the best way to break `text` into that many
/// (`font::wrappings`).
fn wrappings(text: &str, sep: Separator) -> Vec<Vec<Line>> {
    let chars: Vec<char> = text.chars().collect();
    let width: Vec<f32> = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            advance(c, prev_digit, sep).map_or(0.0, |u| u + GAP)
        })
        .collect();
    crate::font::wrappings(&chars, &width)
        .into_iter()
        .map(|lines| {
            lines
                .into_iter()
                .map(|r| (r.start, chars[r].iter().collect()))
                .collect()
        })
        .collect()
}

/// Rows of a tube `tube_w` cells wide.
fn tube_rows(tube_w: usize) -> usize {
    let s = tube_w as f32 / (1.0 + 2.0 * PAD);
    ((H + 2.0 * PAD) * s / 2.0).ceil() as usize
}

/// Tubes for the title: about a twelfth of the screen wide, at most
/// `TITLE_TUBE_W`, narrower to fit `max_w`; `None` below `MIN_TITLE_TUBE_W`,
/// where letters stop being readable.
pub fn title(text: &str, max_w: usize, style: Style) -> Option<Glyphs> {
    if !supports(text) {
        return None;
    }
    let min = style.min_title_tube();
    (min..=(max_w / 12).clamp(min, TITLE_TUBE_W))
        .rev()
        // Only the one that fits is drawn: each size drawn takes a place in `Field::get`'s cache.
        .find(|&w| slots(text, w, style.separator).last().map_or(0, |s| s.x + s.w) <= max_w)
        .map(|w| sized(&[(0, text.to_string())], w, style))
}

/// `lines` (which `supports`) in tubes `tube_w` cells wide, each from the
/// left, a row apart.
fn sized(lines: &[Line], tube_w: usize, style: Style) -> Glyphs {
    let style = style.sized(tube_w);
    let rows = tube_rows(tube_w);
    let width = |slots: &[Slot]| slots.last().map_or(0, |s| s.x + s.w);
    let per_line: Vec<Vec<Slot>> = lines.iter().map(|(_, l)| slots(l, tube_w, style.separator)).collect();
    let w = per_line.iter().map(|s| width(s)).max().unwrap_or(0);
    let h = lines.len() * (rows + 1) - 1;
    let mut slots = vec![];
    for (n, (line, &(at, _))) in per_line.iter().zip(lines).enumerate() {
        slots.extend(line.iter().map(|s| Slot {
            y: n * (rows + 1),
            owner: s.owner + at,
            ..*s
        }));
    }
    let m = style.per_cell(tube_w);
    let field = Field::get(tube_w, rows, style.glass_tip, m);
    let mut chars = vec![' '; w * h];
    let mut owner = vec![NO_OWNER; w * h];
    // The wires as half blocks: a pixel is on where the wire passes through it.
    let thr = (STROKE / 2.0).max(0.6 / field.s);
    for slot in &slots {
        for py in 0..rows * 2 * m {
            for px in 0..slot.w * m {
                let on = match slot.lamp {
                    // Octants: the pixels the tube shows (`fine_pixels`), so effects end on them.
                    Lamp::Tube { group, k, comma } if m == 2 => {
                        let bits = field.cathodes(group).fine[py * field.w + px];
                        bits >> k & 1 == 1 || comma && bits >> COMMA_I & 1 == 1
                    }
                    Lamp::Tube { group, k, comma } => {
                        let d = &field.cathodes(group).dist[py * field.w + px];
                        d[usize::from(k)] < thr || comma && d[COMMA_I] < thr
                    }
                    Lamp::Colon => field.colon_dist(style.separator, slot.w * m, px, py) < thr,
                    Lamp::Blank => false,
                };
                if on {
                    // Effects play the wires as half blocks, whatever the pixels.
                    let half_row = py / m;
                    let i = (slot.y + half_row / 2) * w + slot.x + px / m;
                    let [top, bottom] = blocks(chars[i]).unwrap_or_default();
                    let upper = half_row.is_multiple_of(2);
                    chars[i] = block(top || upper, bottom || !upper);
                    owner[i] = slot.owner;
                }
            }
        }
    }
    Glyphs {
        w,
        h,
        chars,
        owner,
        nixie: Some(Layout {
            slots,
            dx: 0,
            dy: 0,
            rows,
            style,
            field,
        }),
        nixie_title: None,
        flip: None,
        vfd: None,
        vfd_title: None,
    }
}

/// Lay out `text` in tubes `tube_w` cells wide.
fn slots(text: &str, tube_w: usize, sep: Separator) -> Vec<Slot> {
    let s = tube_w as f32 / (1.0 + 2.0 * PAD);
    let cells = |u: f32| ((u * s).round() as usize).max(1);
    let gap = cells(GAP);
    let mut out: Vec<Slot> = vec![];
    let mut x = 0;
    let mut after_digit = false;
    for (n, c) in text.chars().enumerate() {
        let tube = cathode(c, after_digit);
        let prev_digit = after_digit;
        after_digit = c.is_ascii_digit();
        let Some(u) = advance(c, prev_digit, sep) else {
            // The comma cathode of the tube before.
            if let Some(Slot {
                lamp:
                    Lamp::Tube {
                        group: Group::Digits,
                        comma,
                        ..
                    },
                ..
            }) = out.last_mut()
            {
                *comma = true;
            }
            continue;
        };
        let (w, lamp) = match c {
            ':' => (cells(u), (!matches!(sep, Separator::Off)).then_some(Lamp::Colon)),
            ' ' => (cells(u), None),
            // A symbol, or a blank tube for a character no tube has.
            _ => (
                tube_w,
                Some(tube.map_or(Lamp::Blank, |(group, k)| Lamp::Tube { group, k, comma: false })),
            ),
        };
        if n > 0 {
            x += gap;
        }
        if let Some(lamp) = lamp {
            out.push(Slot {
                x,
                y: 0,
                w,
                lamp,
                prev: None,
                changed: f64::NEG_INFINITY,
                owner: n,
            });
        }
        x += w;
    }
    out
}

/// Room between two characters, in units of `s` (a tube is `1 + 2 * PAD`).
const GAP: f32 = 0.12;

/// How wide `c` is in units of `s` (a tube is `1 + 2 * PAD`), or `None` for
/// a period after a digit: the comma cathode of the tube before.
fn advance(c: char, prev_digit: bool, sep: Separator) -> Option<f32> {
    match c {
        ':' => Some(match sep {
            Separator::Colon => 0.45,
            Separator::Dot => 0.5,
            Separator::Off => 0.25,
        }),
        '.' if prev_digit => None,
        ' ' => Some(0.5),
        _ => Some(1.0 + 2.0 * PAD),
    }
}

/// The colors of a lit lamp: wire, its hot core, glow.
#[derive(Clone, Copy, PartialEq)]
struct Colors {
    wire: Rgb,
    hot: Rgb,
    glow: Rgb,
    /// Glass and unlit cathodes, to suit the background (darker on a light one).
    glass: Rgb,
    unlit: Rgb,
    /// A light background: glow tints it rather than adding light (which
    /// would only wash out to white).
    light: bool,
}

/// How much each cathode (ten digits, comma) is lit, 0..=1.
type Lit = [f32; 11];

/// Light `lamp`'s cathodes by `k`. Added up, so a cathode lit both before
/// and after a change (the comma) stays at full strength through the fade.
fn lit_of(lamp: Option<Lamp>, k: f32, lit: &mut Lit) {
    if let Some(Lamp::Tube { k: digit, comma, .. }) = lamp {
        lit[usize::from(digit)] = (lit[usize::from(digit)] + k).min(1.0);
        if comma {
            lit[COMMA_I] = (lit[COMMA_I] + k).min(1.0);
        }
    }
}

/// Anti-aliased coverage of a line `w` wide at distance `d`, pixels `px` big.
fn cover(d: f32, w: f32, px: f32) -> f32 {
    (0.5 + (w / 2.0 - d) / px).clamp(0.0, 1.0)
}

/// One pixel of a tube: `None` where nothing shows (the background stays).
#[allow(clippy::too_many_arguments, reason = "one pixel's inputs, called in a hot loop")]
fn tube_pixel(
    style: &Style,
    field: &Field,
    cath: &Cathodes,
    j: usize,
    rest: Rgb,
    lit: &Lit,
    c: Colors,
    glow: f32,
) -> Option<Rgb> {
    let px = 1.0 / field.s;
    let (sh, glass) = (&cath.shade[j], field.glass[j]);
    let mut col = [f32::from(rest.0), f32::from(rest.1), f32::from(rest.2)];
    let mut shown = false;
    if style.glass {
        if glass > px {
            return None;
        }
        let near = (0..11).map(|k| lit[k] * sh.near[k]).fold(0.0, f32::max);
        let on = lit.iter().copied().fold(0.0, f32::max);
        col = glass_shade(col, glass, px, near, field.streak[j] * on, c, glow);
        shown = true;
    }
    let glow = glow * field.edge[j];
    if style.unlit > 0.0 {
        let m = (0..11).map(|k| sh.unlit[k] * (1.0 - lit[k])).fold(0.0, f32::max) * style.unlit;
        col = mix(col, c.unlit, m);
        shown |= m > 0.01;
    }
    let g: f32 = (0..11).map(|k| lit[k] * sh.halo[k]).sum::<f32>() * glow;
    let before = col;
    col = glow_onto(col, c, g);
    shown |= glowed(col, before);
    let core = (0..11).map(|k| lit[k] * sh.core[k]).fold(0.0, f32::max);
    if core > 0.0 {
        col = mix(col, c.wire.lerp(c.hot, core * 0.7), core);
        shown = true;
    }
    shown.then(|| to_rgb(col))
}

/// Glow `g` from a lit cathode onto `col`.
fn glow_onto(col: [f32; 3], c: Colors, g: f32) -> [f32; 3] {
    if c.light {
        return mix(col, c.wire, (g * 0.5).min(0.6));
    }
    add_light(col, rgbf(c.glow).map(|v| to_linear(v) * g))
}

/// Whether `glow_onto` changed `col` from `before` enough to draw the pixel
/// (outside glass, where it's otherwise empty). Not just visibly: in a
/// transparent terminal a drawn pixel is an opaque patch of the background
/// around a colon's dots or glass-less tubes, so the faint tail is left out.
fn glowed(col: [f32; 3], before: [f32; 3]) -> bool {
    col.iter().zip(before).any(|(a, b)| a - b > 5.0)
}

/// Glass over a pixel `sd` from its outline (< 0 inside): a faint tint, the
/// outline, and the lamp's light on it: on the rim by `near` (how close the
/// lit cathode is), and as a reflection streak by `streak`.
fn glass_shade(col: [f32; 3], sd: f32, px: f32, near: f32, streak: f32, c: Colors, glow: f32) -> [f32; 3] {
    let col = if sd < 0.0 { mix(col, c.glass, 0.08) } else { col };
    let rim = rim(sd, px);
    let col = mix(col, c.glass, rim * 0.8);
    let k = rim_light(glow, rim, near, streak);
    mix(col, c.hot.lerp(c.glow, 0.4), k.min(1.0))
}

/// How much of the glass outline a pixel `sd` from it covers: at least a
/// pixel, and thicker on big tubes (small fonts) so it stays visible.
fn rim(sd: f32, px: f32) -> f32 {
    cover(sd.abs(), (px * 0.9).max(0.025), px)
}

/// How strongly a lamp lights the glass: on the rim by `near` (how close the
/// light is), and on the reflection streak. Shared by the tubes at rest and
/// under an effect, which must end on the same look.
fn rim_light(lamp: f32, rim: f32, near: f32, streak: f32) -> f32 {
    lamp * (rim * near * 1.6 + streak * 0.35)
}

/// Where a separator pixel is: distance to its dots, the glass of the dot's
/// bulb (signed distance, with glass and `--separator dot`), and how much glow
/// it may show (none at the slot's edges).
struct SepPx {
    d: f32,
    bulb: Option<f32>,
    edge: f32,
}

/// A separator pixel: its dots and their glow, and the dot's bulb.
fn colon_pixel(px: f32, rest: Rgb, at: &SepPx, k: f32, c: Colors, glow: f32) -> Option<Rgb> {
    let mut col = [f32::from(rest.0), f32::from(rest.1), f32::from(rest.2)];
    let mut shown = false;
    if let Some(sd) = at.bulb {
        if sd > px {
            return None;
        }
        col = glass_shade(col, sd, px, k * (-at.d.max(0.0) / 0.35).exp(), 0.0, c, glow);
        shown = true;
    }
    let g = k * (-at.d.max(0.0) / (GLOW_R * 0.8)).exp() * glow * at.edge;
    let before = col;
    col = glow_onto(col, c, g);
    shown |= glowed(col, before);
    let core = k * (0.5 - at.d / px).clamp(0.0, 1.0);
    col = mix(col, c.wire.lerp(c.hot, core * 0.7), core);
    (shown || core > 0.0).then(|| to_rgb(col))
}

/// Run `play` (an effect) over the tubes drawn unlit (glass and unlit
/// cathodes), then light them with what it drew (`bloom`).
pub fn under_effect<R>(sc: &Scene, f: &mut Frame, play: impl FnOnce(&mut Frame) -> R) -> R {
    let tubes = || sc.t.nixie.iter().chain(&sc.t.nixie_title);
    for nx in tubes() {
        draw(sc, nx, f, false);
    }
    let base = f.clone();
    let done = play(f);
    let mut rest = base.clone();
    for nx in tubes() {
        draw(sc, nx, &mut rest, true);
    }
    for nx in tubes() {
        bloom(sc, nx, &base, &rest, f);
    }
    done
}

/// A cell's index in the canvas, and where it is on screen.
type CellAt = (usize, (i32, i32));

/// Each slot of `nx` with its cells, row by row: index in the canvas, and
/// where on screen.
fn slot_cells<'a>(sc: &'a Scene, nx: &'a Layout) -> impl Iterator<Item = (&'a Slot, Vec<CellAt>)> + 'a {
    nx.slots.iter().map(move |slot| {
        let first = (nx.dy + slot.y) * sc.tw() + nx.dx + slot.x;
        let cells = (0..nx.rows * slot.w)
            .map(|k| {
                let i = k / slot.w * sc.tw() + first + k % slot.w;
                (i, sc.pos(i))
            })
            .collect();
        (slot, cells)
    })
}

/// What an effect drew over a tube's cells (row by row, `w` wide), as
/// pixels: what shows without it, its wire pixels, their light (linear) and
/// how much of each pixel they cover, and its other characters (symbols).
struct Played {
    shown: Vec<Option<Rgb>>,
    wire: Vec<Option<Rgb>>,
    light: Vec<[f32; 3]>,
    cover: Vec<[f32; 1]>,
    glyphs: Vec<Option<Cell>>,
}

/// The pixels of cell `k` of a slot `w` cells wide, in rows of pixels.
fn pixels_at(k: usize, w: usize) -> [usize; 2] {
    let (row, col) = (k / w, k % w);
    [2 * row * w + col, (2 * row + 1) * w + col]
}

/// What an effect drew over `cells` (`base`: them before it), `None` if it
/// lit nothing there.
fn played(cells: &[CellAt], w: usize, base: &Frame, f: &Frame) -> Option<Played> {
    let n = cells.len() * 2;
    let mut p = Played {
        shown: vec![None; n],
        wire: vec![None; n],
        light: vec![[0.0; 3]; n],
        cover: vec![[0.0]; n],
        glyphs: vec![None; cells.len()],
    };
    let mut lit = false;
    for (k, &(_, (x, y))) in cells.iter().enumerate() {
        let at = pixels_at(k, w);
        let was = base.get(x, y);
        [p.shown[at[0]], p.shown[at[1]]] = halves(was);
        let Some(cell) = f.get(x, y).filter(|&c| Some(c) != was) else {
            continue;
        };
        let on = match (cell.ch, blocks(cell.ch)) {
            (_, Some(halves)) => halves.map(f32::from),
            (' ', None) => [0.0, 0.0],
            _ => {
                p.glyphs[k] = Some(cell);
                [0.35, 0.35]
            }
        };
        for (j, on) in at.into_iter().zip(on) {
            if on > 0.0 {
                lit = true;
                if on >= 1.0 {
                    p.wire[j] = Some(cell.fg);
                }
                let Rgb(r, g, b) = cell.fg;
                p.light[j] = [r, g, b].map(|v| to_linear(f32::from(v)) * on);
                p.cover[j] = [on];
            }
        }
    }
    lit.then_some(p)
}

/// Which of `cells` an effect has put in place, in about their color: they
/// show as at rest, so it ends on the tubes' own wires, not its blocks.
fn settled_cells(sc: &Scene, cells: &[CellAt], f: &Frame) -> Vec<bool> {
    let near = |a: Rgb, b: Rgb| a.0.abs_diff(b.0) <= 6 && a.1.abs_diff(b.1) <= 6 && a.2.abs_diff(b.2) <= 6;
    cells
        .iter()
        .map(|&(i, (x, y))| match (f.get(x, y), sc.settled(i)) {
            (Some(a), Some(b)) => a.ch == b.ch && near(a.fg, b.fg),
            _ => false,
        })
        .collect()
}

/// What an effect lights in the tubes: their settled cells drawn as at rest
/// (`settled_cells`), and the glass lit by the rest of what it drew
/// (`light`; not in octant tubes, which have no glow, or on a light
/// background). Separators come up with their dots and the digits
/// (`separator`).
fn bloom(sc: &Scene, nx: &Layout, base: &Frame, rest: &Frame, f: &mut Frame) {
    let glowing = nx.style.effect_glow && nx.field.m == 1 && !is_light(sc.rest);
    let (seps, tubes): (Vec<_>, Vec<_>) = slot_cells(sc, nx).partition(|(slot, _)| slot.lamp == Lamp::Colon);
    for (slot, cells) in &tubes {
        let settled = settled_cells(sc, cells, f);
        if glowing {
            light_cached(sc, nx, slot, cells, base, f);
        }
        for (&(_, (x, y)), _) in cells.iter().zip(&settled).filter(|(_, s)| **s) {
            f.set(x, y, rest.get(x, y));
        }
    }
    let digits = look(sc, tubes.iter().flat_map(|(_, cells)| cells), f, base, rest);
    for (_, cells) in seps {
        separator(sc, &cells, digits, base, rest, f);
    }
}

/// How far `cells` look in `f` from unlit (`base`) to `rest`, 0..1, by
/// brightness.
fn look<'a>(sc: &Scene, cells: impl Iterator<Item = &'a CellAt>, f: &Frame, base: &Frame, rest: &Frame) -> f32 {
    let lum = |c: Option<Rgb>| lum(c.unwrap_or(sc.rest));
    let (mut off, mut unlit) = (0.0, 0.0);
    for &(_, (x, y)) in cells {
        let pixels = halves(f.get(x, y)).into_iter().zip(halves(base.get(x, y)));
        for ((now, was), at_rest) in pixels.zip(halves(rest.get(x, y))) {
            off += (lum(now) - lum(at_rest)).abs();
            unlit += (lum(was) - lum(at_rest)).abs();
        }
    }
    if unlit > 0.0 { 1.0 - off / unlit } else { 1.0 }
}

/// The brightness of `c`: its channels added up (enough to compare).
fn lum(Rgb(r, g, b): Rgb) -> f32 {
    f32::from(r) + f32::from(g) + f32::from(b)
}

/// A separator under an effect (it has no glass to light): as lit as the
/// effect has drawn its dots, against them at rest, glow and bulb included,
/// but no further than the `digits` look (0..1 from unlit to rest), so it
/// comes up with the numbers, the crossfade after the effect included; and
/// never back down while the effect plays. Anything else the effect
/// draws over it stays on top.
fn separator(sc: &Scene, cells: &[CellAt], digits: f32, base: &Frame, rest: &Frame, f: &mut Frame) {
    let dot = |i: usize, c: Option<Cell>| sc.settled(i).zip(c).filter(|(want, c)| want.ch == c.ch);
    let (mut lit, mut dots) = (0.0, 0.0);
    for &(i, (x, y)) in cells {
        if sc.settled(i).is_some() {
            dots += 1.0;
            if let Some((want, c)) = dot(i, f.get(x, y)) {
                lit += (lum(c.fg) / lum(want.fg).max(1.0)).min(1.0);
            }
        }
    }
    // Only brightening, or it flickers as effects dim the digits or move the dots.
    let k = if dots > 0.0 { lit / dots } else { 0.0 }
        .min(digits)
        .max(sc.t.sep_lit.get());
    sc.t.sep_lit.set(k);
    for &(i, (x, y)) in cells {
        let (drawn, was) = (f.get(x, y), base.get(x, y));
        if drawn != was && dot(i, drawn).is_none() {
            continue;
        }
        let ([a0, a1], [b0, b1]) = (halves(was), halves(rest.get(x, y)));
        f.set(x, y, encode(blend(a0, b0, k, sc.rest), blend(a1, b1, k, sc.rest)));
    }
}

/// A tube as last lit under an effect: where (the layout's row, and the
/// tube's row and column in it), what from, and its cells.
struct Lighted {
    at: (usize, usize, usize),
    key: LightKey,
    cells: Vec<Option<Cell>>,
}

/// What a tube was lit from under an effect: the same key lights it the same.
#[derive(PartialEq)]
struct LightKey {
    /// Each cell before the effect and as it drew it.
    cells: Vec<(Option<Cell>, Option<Cell>)>,
    lamp: f32,
    rest: Rgb,
    slot: Lamp,
    glass: bool,
}

/// `light` the tube, unless it's lit from the same as last frame: then its
/// cells from then (effects often leave tubes alone for a few frames).
fn light_cached(sc: &Scene, nx: &Layout, slot: &Slot, cells: &[CellAt], base: &Frame, f: &mut Frame) {
    let key = LightKey {
        cells: cells.iter().map(|&(_, (x, y))| (base.get(x, y), f.get(x, y))).collect(),
        lamp: nx.style.lamp(sc.pulse),
        rest: sc.rest,
        slot: slot.lamp,
        glass: nx.style.glass,
    };
    let place = (nx.dy, slot.y, slot.x);
    let mut cache = nx.field.lit.borrow_mut();
    let at = cache.iter().position(|l| l.at == place);
    if let Some(i) = at
        && cache[i].key == key
    {
        for (&(_, (x, y)), &cell) in cells.iter().zip(&cache[i].cells) {
            f.set(x, y, cell);
        }
        return;
    }
    if let Some(p) = played(cells, slot.w, base, f) {
        light(sc, nx, slot, cells, &p, f);
    }
    let lit = Lighted {
        at: place,
        key,
        cells: cells.iter().map(|&(_, (x, y))| f.get(x, y)).collect(),
    };
    match at {
        Some(i) => cache[i] = lit,
        None => cache.push(lit),
    }
}

/// Light tube `slot` (its `cells`) with what an effect drew over it, like
/// its glow at rest: blurred like the glow and added in linear light onto
/// the glass, and on the rim and reflection streak as `glass_shade` does.
/// Half blocks are wire pixels in their own color; other characters (an
/// effect's symbols) stay, and light the tube a little.
fn light(sc: &Scene, nx: &Layout, slot: &Slot, cells: &[CellAt], p: &Played, f: &mut Frame) {
    let (field, style) = (&nx.field, &nx.style);
    let (w, h, px) = (slot.w, nx.rows * 2, 1.0 / field.s);
    let lamp = style.lamp(sc.pulse);
    // As the glow at rest: its color is the wire's at 0.55, in linear light;
    // and 0.8, as an effect's wires are whole pixels in the hotter lit color.
    let strength = lamp * 0.55_f32.powf(2.4) * 0.8;
    let glow = halo(&p.light, w, h, field.s, GLOW_R, false);
    // On the rim by how near light is (its `near` at rest), and on the
    // streak by how much the tube gives (its lit symbol's wire is all of
    // it), in the color of the light.
    let near = if style.glass {
        halo(&p.cover, w, h, field.s, NEAR_R, false)
    } else {
        vec![]
    };
    let total: f32 = p.cover.iter().map(|[c]| c).sum();
    let given = match slot.lamp {
        Lamp::Tube { group, k, .. } => {
            let k = usize::from(k);
            (total / field.cathodes(group).shade.iter().map(|s| s.core[k]).sum::<f32>()).min(1.0)
        }
        _ => 0.0,
    };
    let shine = {
        let sum = p
            .light
            .iter()
            .fold([0.0; 3], |a, l| [a[0] + l[0], a[1] + l[1], a[2] + l[2]]);
        let e = to_rgb(sum.map(|v| from_linear(v / total)));
        e.lerp(e.scale(0.55), 0.4)
    };
    let pixel = |j: usize| {
        if p.wire[j].is_some() {
            return p.wire[j];
        }
        let at = (j / w) * field.w + j % w;
        // Glow stays inside the glass, fading towards the tube's edges.
        if style.glass && field.glass[at] > px {
            return p.shown[j];
        }
        let mut before = p.shown[j].unwrap_or(sc.rest);
        if style.glass {
            let k = rim_light(
                lamp,
                rim(field.glass[at], px),
                near[j][0].min(1.0),
                field.streak[at] * given,
            );
            before = before.lerp(shine, k.min(1.0));
        }
        let k = strength * field.edge[at];
        // Too faint to show (well under a level).
        if glow[j].iter().all(|&g| g * k < 1e-5) {
            return p.shown[j].map(|_| before);
        }
        let was = rgbf(before);
        let col = add_light(was, glow[j].map(|v| v * k));
        (p.shown[j].is_some() || glowed(col, was)).then(|| to_rgb(col))
    };
    for (k, &(_, (x, y))) in cells.iter().enumerate() {
        let [top, bottom] = pixels_at(k, w).map(pixel);
        f.set(
            x,
            y,
            match p.glyphs[k] {
                // A symbol keeps its own look, on the lit glass.
                Some(g) => Some(Cell {
                    bg: behind(top, bottom),
                    ..g
                }),
                None => encode(top, bottom),
            },
        );
    }
}

/// Brightness of slot `n` with --flicker. Like a real tube it's mostly
/// steady: now and then (about every 20 s per tube) a short burst of one to
/// three quick dips, 60 ms each. Steady frames are drawn from the cache.
fn flicker(n: usize, now: f64) -> f32 {
    const STEP: f64 = 0.06;
    let seed = (n as u64) << 40;
    // One chance a second, at a random moment in it.
    let second = now.max(0.0).floor() as u64;
    let h = hash(seed ^ second);
    if !h.is_multiple_of(20) {
        return 1.0;
    }
    let start = (h >> 8) % 12;
    let len = 1 + (h >> 16) % 3;
    let step = (now.fract() / STEP).floor() as u64;
    if !(start..start + len).contains(&step) {
        return 1.0;
    }
    [0.92, 0.84, 0.9, 0.78][(hash(seed ^ second ^ step) % 4) as usize]
}
/// Draw the tubes. Without `lit`, only what stays while an effect plays the
/// wires: glass and the unlit cathodes.
pub fn draw(sc: &Scene, nx: &Layout, f: &mut Frame, lit: bool) {
    draw_lamps(sc, nx, f, lit, |_, slot| {
        let k = if sc.tick_fx {
            // In steps: frames between them are the same, so cached and not resent.
            let k = ((sc.now - slot.changed) / TICK_FX).clamp(0.0, 1.0) as f32;
            (k * FADE_STEPS).round() / FADE_STEPS
        } else {
            1.0
        };
        let mut on: Lit = [0.0; 11];
        if lit {
            lit_of(Some(slot.lamp), k, &mut on);
            // A change to another tube's symbols (a letter after a digit) just switches.
            let same = |p: &Lamp| matches!((p, slot.lamp), (Lamp::Tube { group: a, .. }, Lamp::Tube { group: b, .. }) if *a == b);
            lit_of(slot.prev.filter(same), 1.0 - k, &mut on);
        }
        on
    });
}

thread_local! {
    // Tubes taken from the cache, and drawn (for the debug panel).
    static CACHE_COUNTS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// Tubes taken from the cache so far, and tubes drawn.
pub fn cache_counts() -> (u64, u64) {
    CACHE_COUNTS.get()
}

/// Draw the tubes with the cathodes `on(slot index, slot)` lights; colons
/// light with `colon_lit`.
fn draw_lamps(sc: &Scene, nx: &Layout, f: &mut Frame, colon_lit: bool, on: impl Fn(usize, &Slot) -> Lit) {
    let field = &nx.field;
    let style = &nx.style;
    let glow = style.lamp(sc.pulse);
    let colon_lit = colon_lit && !(style.blink && sc.blink_dark);
    // A tube's cells only change when what's lit, its colors or the
    // background do: reuse them otherwise. Not with drifting colors.
    // One color for every cell: work it out once per tube.
    let uniform = matches!(style.tint, Tint::Neon | Tint::ThemeSolid);
    let cached = style.tint != Tint::ThemeHeavy;
    let mut cache = field.cache.borrow_mut();
    for (n, slot) in nx.slots.iter().enumerate() {
        let on = on(n, slot);
        let bright = if style.flicker { flicker(n, sc.now) } else { 1.0 };
        let first = (nx.dy + slot.y) * sc.tw() + nx.dx + slot.x;
        let group = match slot.lamp {
            Lamp::Tube { group, .. } => Some(group),
            Lamp::Blank => Some(Group::Signs),
            Lamp::Colon => None,
        };
        let key = SlotKey {
            w: slot.w,
            group,
            on,
            colon_lit,
            colors: sc.nixie_colors(first, bright),
            rest: sc.rest,
            glow,
            // Theme colors vary across the canvas: where the tube is in it, and which theme.
            at: (first, sc.tw(), sc.th()),
            theme: sc.theme.name.clone(),
        };
        let put = |f: &mut Frame, cells: &[Option<Cell>]| {
            for (k, &cell) in cells.iter().enumerate() {
                let (x, y) = sc.pos(k / slot.w * sc.tw() + first + k % slot.w);
                f.set(x, y, cell);
            }
        };
        // Lit and unlit (under an effect, drawn each frame then) apart.
        let place = (nx.dy, n, colon_lit || on.iter().any(|&v| v > 0.0));
        let hit = cached
            .then(|| cache.iter().position(|(at, (k, _))| *at == place && *k == key))
            .flatten();
        if let Some(i) = hit {
            // Most recently used last.
            let entry = cache.remove(i);
            put(f, &entry.1.1);
            cache.push(entry);
            CACHE_COUNTS.set((CACHE_COUNTS.get().0 + 1, CACHE_COUNTS.get().1));
            continue;
        }
        CACHE_COUNTS.set((CACHE_COUNTS.get().0, CACHE_COUNTS.get().1 + 1));
        let cath = group.map(|g| field.cathodes(g));
        let cells = if field.m == 2 {
            fine_cells(nx, slot, cath.as_deref(), &on, colon_lit, key.colors)
        } else {
            half_cells(
                sc,
                nx,
                slot,
                cath.as_deref(),
                &on,
                colon_lit,
                glow,
                bright,
                uniform.then_some(key.colors),
            )
        };
        put(f, &cells);
        if cached {
            if cache.iter().filter(|(at, _)| *at == place).count() >= CACHE_PER_TUBE
                && let Some(i) = cache.iter().position(|(at, _)| *at == place)
            {
                cache.remove(i);
            }
            cache.push((place, (key, cells)));
        }
    }
}

/// A tube's cells in half blocks: each cell's upper and lower pixel in its
/// own color. `colors`: one set for the whole tube (else per cell).
#[allow(clippy::too_many_arguments, reason = "a tube's drawing inputs")]
fn half_cells(
    sc: &Scene,
    nx: &Layout,
    slot: &Slot,
    cath: Option<&Cathodes>,
    on: &Lit,
    colon_lit: bool,
    glow: f32,
    bright: f32,
    colors: Option<Colors>,
) -> Vec<Option<Cell>> {
    let (field, style) = (&nx.field, &nx.style);
    let px = 1.0 / field.s;
    let first = (nx.dy + slot.y) * sc.tw() + nx.dx + slot.x;
    let mut cells = Vec::with_capacity(nx.rows * slot.w);
    for row in 0..nx.rows {
        for col in 0..slot.w {
            let i = row * sc.tw() + first + col;
            let colors = colors.unwrap_or_else(|| sc.nixie_colors(i, bright));
            // The cell's upper (`y` 0) or lower pixel.
            let pixel = |y: usize| {
                let (x, y) = (col, row * 2 + y);
                match slot.lamp {
                    Lamp::Tube { .. } | Lamp::Blank => {
                        let cath = cath.expect("a tube has cathodes");
                        tube_pixel(style, field, cath, y * field.w + x, sc.rest, on, colors, glow)
                    }
                    Lamp::Colon => {
                        let k = if colon_lit { 1.0 } else { 0.0 };
                        let w = slot.w;
                        let at = SepPx {
                            d: field.colon_dist(style.separator, w, x, y),
                            bulb: (style.glass && style.separator == Separator::Dot).then(|| field.bulb_dist(w, x, y)),
                            edge: edge_fade(x, w, field.s) * edge_fade(y, field.h, field.s),
                        };
                        colon_pixel(px, sc.rest, &at, k, colors, glow)
                    }
                }
            };
            cells.push(encode(pixel(0), pixel(1)));
        }
    }
    cells
}

/// The character for each octant pattern: bit `k` set lights pixel `k`
/// of the cell's 2x4, row by row. `\0`: the middle quarter of one side,
/// whose character the tested terminals weren't checked with (`octant`
/// widens it).
#[rustfmt::skip]
const OCTANTS: [char; 256] = [
    '\u{20}', '\u{1cea8}', '\u{1ceab}', '\u{1fb82}', '\u{1cd00}', '\u{2598}', '\u{1cd01}', '\u{1cd02}',
    '\u{1cd03}', '\u{1cd04}', '\u{259d}', '\u{1cd05}', '\u{1cd06}', '\u{1cd07}', '\u{1cd08}', '\u{2580}',
    '\u{1cd09}', '\u{1cd0a}', '\u{1cd0b}', '\u{1cd0c}', '\0', '\u{1cd0d}', '\u{1cd0e}', '\u{1cd0f}',
    '\u{1cd10}', '\u{1cd11}', '\u{1cd12}', '\u{1cd13}', '\u{1cd14}', '\u{1cd15}', '\u{1cd16}', '\u{1cd17}',
    '\u{1cd18}', '\u{1cd19}', '\u{1cd1a}', '\u{1cd1b}', '\u{1cd1c}', '\u{1cd1d}', '\u{1cd1e}', '\u{1cd1f}',
    '\0', '\u{1cd20}', '\u{1cd21}', '\u{1cd22}', '\u{1cd23}', '\u{1cd24}', '\u{1cd25}', '\u{1cd26}',
    '\u{1cd27}', '\u{1cd28}', '\u{1cd29}', '\u{1cd2a}', '\u{1cd2b}', '\u{1cd2c}', '\u{1cd2d}', '\u{1cd2e}',
    '\u{1cd2f}', '\u{1cd30}', '\u{1cd31}', '\u{1cd32}', '\u{1cd33}', '\u{1cd34}', '\u{1cd35}', '\u{1fb85}',
    '\u{1cea3}', '\u{1cd36}', '\u{1cd37}', '\u{1cd38}', '\u{1cd39}', '\u{1cd3a}', '\u{1cd3b}', '\u{1cd3c}',
    '\u{1cd3d}', '\u{1cd3e}', '\u{1cd3f}', '\u{1cd40}', '\u{1cd41}', '\u{1cd42}', '\u{1cd43}', '\u{1cd44}',
    '\u{2596}', '\u{1cd45}', '\u{1cd46}', '\u{1cd47}', '\u{1cd48}', '\u{258c}', '\u{1cd49}', '\u{1cd4a}',
    '\u{1cd4b}', '\u{1cd4c}', '\u{259e}', '\u{1cd4d}', '\u{1cd4e}', '\u{1cd4f}', '\u{1cd50}', '\u{259b}',
    '\u{1cd51}', '\u{1cd52}', '\u{1cd53}', '\u{1cd54}', '\u{1cd55}', '\u{1cd56}', '\u{1cd57}', '\u{1cd58}',
    '\u{1cd59}', '\u{1cd5a}', '\u{1cd5b}', '\u{1cd5c}', '\u{1cd5d}', '\u{1cd5e}', '\u{1cd5f}', '\u{1cd60}',
    '\u{1cd61}', '\u{1cd62}', '\u{1cd63}', '\u{1cd64}', '\u{1cd65}', '\u{1cd66}', '\u{1cd67}', '\u{1cd68}',
    '\u{1cd69}', '\u{1cd6a}', '\u{1cd6b}', '\u{1cd6c}', '\u{1cd6d}', '\u{1cd6e}', '\u{1cd6f}', '\u{1cd70}',
    '\u{1cea0}', '\u{1cd71}', '\u{1cd72}', '\u{1cd73}', '\u{1cd74}', '\u{1cd75}', '\u{1cd76}', '\u{1cd77}',
    '\u{1cd78}', '\u{1cd79}', '\u{1cd7a}', '\u{1cd7b}', '\u{1cd7c}', '\u{1cd7d}', '\u{1cd7e}', '\u{1cd7f}',
    '\u{1cd80}', '\u{1cd81}', '\u{1cd82}', '\u{1cd83}', '\u{1cd84}', '\u{1cd85}', '\u{1cd86}', '\u{1cd87}',
    '\u{1cd88}', '\u{1cd89}', '\u{1cd8a}', '\u{1cd8b}', '\u{1cd8c}', '\u{1cd8d}', '\u{1cd8e}', '\u{1cd8f}',
    '\u{2597}', '\u{1cd90}', '\u{1cd91}', '\u{1cd92}', '\u{1cd93}', '\u{259a}', '\u{1cd94}', '\u{1cd95}',
    '\u{1cd96}', '\u{1cd97}', '\u{2590}', '\u{1cd98}', '\u{1cd99}', '\u{1cd9a}', '\u{1cd9b}', '\u{259c}',
    '\u{1cd9c}', '\u{1cd9d}', '\u{1cd9e}', '\u{1cd9f}', '\u{1cda0}', '\u{1cda1}', '\u{1cda2}', '\u{1cda3}',
    '\u{1cda4}', '\u{1cda5}', '\u{1cda6}', '\u{1cda7}', '\u{1cda8}', '\u{1cda9}', '\u{1cdaa}', '\u{1cdab}',
    '\u{2582}', '\u{1cdac}', '\u{1cdad}', '\u{1cdae}', '\u{1cdaf}', '\u{1cdb0}', '\u{1cdb1}', '\u{1cdb2}',
    '\u{1cdb3}', '\u{1cdb4}', '\u{1cdb5}', '\u{1cdb6}', '\u{1cdb7}', '\u{1cdb8}', '\u{1cdb9}', '\u{1cdba}',
    '\u{1cdbb}', '\u{1cdbc}', '\u{1cdbd}', '\u{1cdbe}', '\u{1cdbf}', '\u{1cdc0}', '\u{1cdc1}', '\u{1cdc2}',
    '\u{1cdc3}', '\u{1cdc4}', '\u{1cdc5}', '\u{1cdc6}', '\u{1cdc7}', '\u{1cdc8}', '\u{1cdc9}', '\u{1cdca}',
    '\u{1cdcb}', '\u{1cdcc}', '\u{1cdcd}', '\u{1cdce}', '\u{1cdcf}', '\u{1cdd0}', '\u{1cdd1}', '\u{1cdd2}',
    '\u{1cdd3}', '\u{1cdd4}', '\u{1cdd5}', '\u{1cdd6}', '\u{1cdd7}', '\u{1cdd8}', '\u{1cdd9}', '\u{1cdda}',
    '\u{2584}', '\u{1cddb}', '\u{1cddc}', '\u{1cddd}', '\u{1cdde}', '\u{2599}', '\u{1cddf}', '\u{1cde0}',
    '\u{1cde1}', '\u{1cde2}', '\u{259f}', '\u{1cde3}', '\u{2586}', '\u{1cde4}', '\u{1cde5}', '\u{2588}',
];

/// A small tube's cells in octants: only its lit wires, from the shapes
/// alone (a pixel is lit or not), so a pulse or flash changes the color,
/// never the pattern. No glass, glow or unlit symbols: next to a wire they
/// need a third color, and at cell size glow and unlit symbols only smudge.
fn fine_cells(
    nx: &Layout,
    slot: &Slot,
    cath: Option<&Cathodes>,
    on: &Lit,
    colon_lit: bool,
    c: Colors,
) -> Vec<Option<Cell>> {
    let (field, style) = (&nx.field, &nx.style);
    // Within half a pixel: a centered wire lights one pixel, not two.
    let thr = (STROKE / 2.0).max(0.5 / field.s);
    let w = slot.w * 2;
    let lit = |x: usize, y: usize| match (slot.lamp, cath) {
        (Lamp::Colon, _) => colon_lit && field.colon_dist(style.separator, w, x, y) < thr,
        // Mid-fade the new symbol takes over (no blending in two colors).
        (_, Some(cath)) => {
            let bits = (0..11).filter(|&k| on[k] >= 0.5).fold(0u16, |b, k| b | 1 << k);
            cath.fine[y * field.w + x] & bits != 0
        }
        (_, None) => false,
    };
    let h = nx.rows * 4;
    let px: Vec<bool> = (0..w * h).map(|j| lit(j % w, j / w)).collect();
    let wire = c.wire.lerp(c.hot, 0.35);
    let mut cells = Vec::with_capacity(nx.rows * slot.w);
    for row in 0..nx.rows {
        for col in 0..slot.w {
            let bits = (0..8)
                .filter(|&k| px[(row * 4 + k / 2) * w + col * 2 + k % 2])
                .fold(0usize, |m, k| m | 1 << k);
            cells.push((bits != 0).then(|| Cell {
                ch: octant(bits),
                fg: wire,
                bg: None,
            }));
        }
    }
    cells
}

/// The pixel (column, row) that point `p` falls in.
fn pixel_of(p: Pt, s: f32, v0: f32) -> (isize, isize) {
    (((p.0 + PAD) * s).floor() as isize, ((p.1 + v0) * s).floor() as isize)
}

/// Whether wire `a`-`b` is a slanted straight line long enough to step
/// (3 pixels or more along it): in octants those are drawn as `stairs`.
fn slanted(a: Pt, b: Pt, s: f32, v0: f32) -> bool {
    let ((ax, ay), (bx, by)) = (pixel_of(a, s, v0), pixel_of(b, s, v0));
    ax != bx && ay != by && (bx - ax).abs().max((by - ay).abs()) >= 3
}

/// Steps of a line `n` pixels long across `r` columns (or rows), `n >= r`,
/// that pixel art calls clean: all the same length ("pixel art loves lines
/// that have the same stairs"), or strictly alternating (1,2,1,2).
fn even_steps(n: isize, r: isize) -> bool {
    r > 0 && (n % r == 0 || (2 * n) % r == 0 && (2 * n / r) % 2 == 1)
}

/// One stair (a slanted wire in octants): its end pixels, and whether it's
/// steep (one run a column) or not (one run a row). A corner's pixel is
/// both the bar's and the stairs': the eye counts it in the first step.
type Stair = ([(isize, isize); 2], bool);

/// Slanted wire `i` of `line` (to `i + 1`), if it's `slanted`, and for
/// each end whether it may move a pixel sideways: its line's own end, or a
/// corner with a bar across the stairs, which slides along the bar (the
/// 7's top, the 2's foot, the 4's crossbar).
fn stair(line: &[Pt], i: usize, s: f32, v0: f32) -> Option<(Stair, [bool; 2])> {
    let (a, b) = (line[i], line[i + 1]);
    if !slanted(a, b, s, v0) {
        return None;
    }
    let ends = [pixel_of(a, s, v0), pixel_of(b, s, v0)];
    let steep = (ends[1].1 - ends[0].1).abs() >= (ends[1].0 - ends[0].0).abs();
    let free = [(i, i.checked_sub(1)), (i + 1, Some(i + 2).filter(|&o| o < line.len()))].map(|(e, other)| {
        other.is_none_or(|o| {
            let (p, q) = (line[e], line[o]);
            if steep {
                (p.1 - q.1).abs() < 1e-4
            } else {
                (p.0 - q.0).abs() < 1e-4
            }
        })
    });
    Some(((ends, steep), free))
}

/// Length along and across stairs, both counted in pixels.
fn stair_size((ends, steep): Stair) -> (isize, isize) {
    let (dx, dy) = ((ends[1].0 - ends[0].0).abs(), (ends[1].1 - ends[0].1).abs());
    if steep { (dy + 1, dx + 1) } else { (dx + 1, dy + 1) }
}

/// Give the slanted wires of `line` steps all alike by moving a free end
/// (`stair`) a pixel sideways, unless they're clean already (`even_steps`), within the symbol's pixels
/// (`bounds`: its first and last column and row), and return them as
/// stairs. A corner with a bar along the stairs (an N's) would bend that
/// bar, so it stays; what a pixel can't fix keeps its steps (`stairs`
/// spreads them evenly).
fn even_slopes(line: &mut [Pt], bounds: [(isize, isize); 2], s: f32, v0: f32) -> Vec<Stair> {
    let mut out = Vec::new();
    for i in 0..line.len().saturating_sub(1) {
        let Some(((mut ends, steep), free)) = stair(line, i, s, v0) else {
            continue;
        };
        let (n, r) = stair_size((ends, steep));
        // Moving an end away from the other widens the stairs.
        let away = |end: usize| {
            let from = ends[1 - end];
            if steep {
                ends[end].0 - from.0
            } else {
                ends[end].1 - from.1
            }
            .signum()
        };
        let inside = |end: usize, dr: isize| {
            let (v, lo, hi) = if steep {
                (ends[end].0, bounds[0].0, bounds[1].0)
            } else {
                (ends[end].1, bounds[0].1, bounds[1].1)
            };
            (lo..=hi).contains(&(v + away(end) * dr))
        };
        let fix = (!even_steps(n, r))
            .then(|| {
                [(1, 1), (0, 1), (1, -1), (0, -1)].into_iter().find(|&(end, dr)| {
                    // Only for steps all alike: alternating ones change every step, and
                    // the spread `stairs` makes keeps the slope with one odd step.
                    free[end] && inside(end, dr) && r + dr >= 2 && n >= r + dr && n % (r + dr) == 0
                })
            })
            .flatten();
        if let Some((end, dr)) = fix {
            let shift = away(end) * dr;
            if steep {
                line[i + end].0 += shift as f32 / s;
                ends[end].0 += shift;
            } else {
                line[i + end].1 += shift as f32 / s;
                ends[end].1 += shift;
            }
        }
        out.push((ends, steep));
    }
    out
}

/// The pixels of stairs between `ends`: one run a column (a row, if not
/// `steep`), runs as even as the length allows, longer ones spread alike.
fn stairs((ends, steep): Stair) -> Vec<(isize, isize)> {
    let [(ax, ay), (bx, by)] = ends;
    let (along, across) = if steep { (by - ay, bx - ax) } else { (bx - ax, by - ay) };
    let (n, r) = (along.abs() + 1, across.abs() + 1);
    let (sa, sc) = (along.signum(), across.signum());
    let start = |c: isize| (2 * c * n + r) / (2 * r);
    (0..r)
        .flat_map(|c| {
            (start(c)..start(c + 1)).map(move |t| {
                let (u, v) = (sa * t, sc * c);
                if steep { (ax + v, ay + u) } else { (ax + u, ay + v) }
            })
        })
        .collect()
}

/// The pixels each cathode lights in an octant tube: within half a pixel
/// of its curves and bars, its slanted wires as `stairs`, then `thin`; or
/// with `drawn`, the digits as `DRAWN`.
fn fine_pixels(
    field: &Field,
    segs: &[Vec<(Pt, Pt)>],
    steps: &[Vec<Stair>],
    drawn: bool,
    dist: &[[f32; 11]],
) -> Vec<u16> {
    let (w, h, s, v0) = (field.w, field.h, field.s, field.v0);
    // Within half a pixel: a centered wire lights one pixel, not two.
    let thr = (STROKE / 2.0).max(0.5 / s);
    let mut out = vec![0u16; w * h];
    for k in 0..11 {
        if let Some(rows) = DRAWN.get(k).filter(|_| drawn) {
            for (y, row) in rows.iter().enumerate() {
                for (x, c) in row.bytes().enumerate() {
                    out[(DRAWN_AT.2 + y) * w + x] |= u16::from(c == b'#') << k;
                }
            }
            continue;
        }
        let lines = segs.get(k).map_or(&[][..], Vec::as_slice);
        let rest: Vec<_> = lines.iter().filter(|&&(a, b)| !slanted(a, b, s, v0)).collect();
        let mut px: Vec<bool> = (0..w * h)
            .map(|j| {
                let p = ((j % w) as f32 + 0.5) / s - PAD;
                let q = ((j / w) as f32 + 0.5) / s - v0;
                // The digits' comma: a dot, no wires (letters have a K there).
                if k == COMMA_I && segs.len() <= COMMA_I {
                    dist[j][k] < thr
                } else {
                    rest.iter().any(|&&(a, b)| seg_dist((p, q), a, b) < thr)
                }
            })
            .collect();
        for &(ends, steep) in steps.get(k).map_or(&[][..], Vec::as_slice) {
            for (x, y) in stairs((ends, steep)) {
                if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                    px[y as usize * w + x as usize] = true;
                }
            }
        }
        thin(&mut px, w, h, |x, y| dist[y * w + x][k]);
        for (o, &p) in out.iter_mut().zip(&px) {
            *o |= u16::from(p) << k;
        }
    }
    out
}

/// Thin one-pixel wires the pixel artist's way: where a line steps, the
/// pixel in the step's corner, lit beside and above (or below) it, is a
/// lump ("don't surround a row of pixels with bigger ones"). It goes if
/// it's farther off the wire (`dist`) than both, so a wire's own corner
/// (a 5's, an E's) stays, and only if the wire stays in one piece.
fn thin(px: &mut [bool], w: usize, h: usize, dist: impl Fn(usize, usize) -> f32) {
    // The eight neighbors in order around the pixel.
    const RING: [(isize, isize); 8] = [(-1, -1), (0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0)];
    let at = |px: &[bool], x: isize, y: isize| {
        x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && px[y as usize * w + x as usize]
    };
    // Until nothing changes: taking one pixel off can leave the next a lump.
    let mut changed = true;
    while changed {
        changed = false;
        for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
            if !px[y * w + x] {
                continue;
            }
            let (xi, yi) = (x as isize, y as isize);
            let d = dist(x, y);
            let corner = [-1, 1].iter().any(|&dx| {
                [-1, 1].iter().any(|&dy| {
                    at(px, xi + dx, yi)
                        && at(px, xi, yi + dy)
                        && d > dist((xi + dx) as usize, y)
                        && d > dist(x, (yi + dy) as usize)
                })
            });
            // Its lit neighbors must still touch each other without it: one
            // group, joined around the ring (a side and the next side touch
            // diagonally).
            let ring: Vec<bool> = RING.iter().map(|&(dx, dy)| at(px, xi + dx, yi + dy)).collect();
            let mut group = [usize::MAX; 8];
            let mut groups = 0;
            for start in (0..8).filter(|&i| ring[i]) {
                if group[start] != usize::MAX {
                    continue;
                }
                let mut todo = vec![start];
                group[start] = groups;
                while let Some(i) = todo.pop() {
                    let next = [(i + 1) % 8, (i + 7) % 8];
                    let diag = if i % 2 == 1 {
                        vec![(i + 2) % 8, (i + 6) % 8]
                    } else {
                        vec![]
                    };
                    for j in next.into_iter().chain(diag) {
                        if ring[j] && group[j] == usize::MAX {
                            group[j] = groups;
                            todo.push(j);
                        }
                    }
                }
                groups += 1;
            }
            // And the unlit ones around it one stretch reaching a side of it
            // (runs of unlit neighbors around the ring, those with a side), or
            // taking it off leaves a dark hole in the wire.
            let open = (0..8)
                .filter(|&i| !ring[i] && ring[(i + 7) % 8])
                .filter(|&i| (i..i + 8).take_while(|&j| !ring[j % 8]).any(|j| j % 2 == 1))
                .count();
            let open = if ring.iter().all(|&l| !l) { 1 } else { open };
            if corner && groups <= 1 && open == 1 {
                px[y * w + x] = false;
                changed = true;
            }
        }
    }
}

/// The octant character for pixels `bits`, widened by a pixel where that
/// pattern has none.
fn octant(mut bits: usize) -> char {
    let mut k = 0;
    while OCTANTS[bits] == '\0' {
        bits |= 1 << k;
        k += 1;
    }
    OCTANTS[bits]
}

/// Cached drawings kept per tube: every level of the done-text's pulse
/// (`scene::PULSE_LEVELS`), so it's drawn once per level, not each frame.
const CACHE_PER_TUBE: usize = crate::scene::PULSE_LEVELS as usize + 3;

/// Where a cached tube is: the layout's row, the slot, and whether it's lit.
type Place = (usize, usize, bool);

/// A tube's cells and what they were drawn from.
type Drawn = (SlotKey, Vec<Option<Cell>>);

/// What a tube's cells were drawn from (colors held still): the same key
/// gives the same cells.
#[derive(Clone, PartialEq)]
struct SlotKey {
    w: usize,
    /// The tube's symbols (`None`: a separator).
    group: Option<Group>,
    on: Lit,
    colon_lit: bool,
    colors: Colors,
    rest: Rgb,
    glow: f32,
    at: (usize, usize, usize),
    theme: String,
}

/// Each tube in turn runs through all its cathodes (ten digits, or its
/// letters: AM/PM, a done-text) and back to the time, like a nixie clock's
/// cathode poisoning prevention ("slot machine").
struct SlotMachine;

/// How long each digit shows, and the delay from one tube to the next.
const SLOT_STEP: f32 = 0.07;
const SLOT_STAGGER: f32 = 0.06;

/// How long `slotmachine` runs at most: ten steps plus the stagger across
/// the tubes (squeezed to fit many tubes).
pub const SLOT_MAX: f32 = 10.5 * SLOT_STEP + 0.45;

/// Delay between tubes, squeezed so many tubes still fit `SLOT_MAX`.
fn slot_stagger(tubes: usize) -> f32 {
    SLOT_STAGGER.min(0.45 / tubes.saturating_sub(1).max(1) as f32)
}

fn slot_duration(tubes: usize) -> f32 {
    // Half a step on the time, so the last tube shows it before the end.
    tubes.saturating_sub(1) as f32 * slot_stagger(tubes) + 10.5 * SLOT_STEP
}

/// The cathode a tube of `n` shows `t` seconds into its run: each in turn,
/// then `k`. Any group takes as long as the ten digits.
fn slot_digit(t: f32, k: u8, n: usize) -> u8 {
    let step = (t / SLOT_STEP * n as f32 / 10.0).floor();
    if (0.0..n as f32).contains(&step) { step as u8 } else { k }
}

pub fn slot_machine() -> Box<dyn Effect> {
    Box::new(SlotMachine)
}

impl Effect for SlotMachine {
    fn draw(&mut self, sc: &Scene, t: f32, f: &mut Frame) -> bool {
        let Some(nx) = &sc.t.nixie else {
            // Only the nixie font has digits to cycle.
            sc.draw_settled(f);
            return true;
        };
        let is_tube = |s: &Slot| matches!(s.lamp, Lamp::Tube { .. });
        let tubes = nx.slots.iter().filter(|s| is_tube(s)).count();
        let stagger = slot_stagger(tubes);
        let mut rank = vec![0; nx.slots.len()];
        let mut r = 0;
        for (n, s) in nx.slots.iter().enumerate() {
            rank[n] = r;
            r += usize::from(is_tube(s));
        }
        draw_lamps(sc, nx, f, true, |n, slot| {
            let mut on: Lit = [0.0; 11];
            if let Lamp::Tube { group, k, comma } = slot.lamp {
                let k = slot_digit(t - rank[n] as f32 * stagger, k, group.symbols().chars().count());
                lit_of(Some(Lamp::Tube { group, k, comma }), 1.0, &mut on);
            }
            on
        });
        sc.draw_title(f);
        t >= slot_duration(tubes)
    }

    fn draws_display(&self) -> bool {
        true
    }
}

impl Scene<'_> {
    /// Wire, core and glow colors of the tube at cell `i`, `flicker` dimmed.
    fn nixie_colors(&self, i: usize, flicker: f32) -> Colors {
        let base = self.wire_base(i);
        let hot = match self.t.nixie_look.map(|s| s.tint) {
            Some(Tint::Theme | Tint::ThemeHeavy | Tint::ThemeSolid) => base.lerp(Rgb(255, 255, 255), 0.6),
            _ => self.tint(NEON_HOT),
        };
        // The alert pulse (with this font, the tubes flare instead of the background).
        let k = self.brightness() * flicker * (1.0 + 0.5 * self.pulse);
        let wire = base.scale(k);
        let light = is_light(self.rest);
        Colors {
            wire,
            // A white-hot core would vanish on a light background: deepen it instead.
            hot: if light { wire.brightness(0.7) } else { hot.scale(k) },
            glow: wire.scale(0.55),
            glass: if light {
                self.rest.lerp(Rgb(40, 40, 48), 0.45)
            } else {
                GLASS
            },
            unlit: if light {
                self.rest.lerp(Rgb(70, 55, 48), 0.35)
            } else {
                UNLIT
            },
            light,
        }
    }

    /// A fully lit wire pixel at cell `i`, as `tube_pixel` draws it: what
    /// effects play the wires in and end on.
    pub fn lit_wire_color(&self, i: usize) -> Rgb {
        let c = self.nixie_colors(i, 1.0);
        c.wire.lerp(c.hot, 0.7)
    }

    /// The color of lit wire at cell `i` (also the tubes' color in other fonts).
    pub fn wire_color(&self, i: usize) -> Rgb {
        self.wire_base(i).scale(self.brightness())
    }

    /// Lit wire before --brightness.
    fn wire_base(&self, i: usize) -> Rgb {
        match self.t.nixie_look.map(|s| s.tint) {
            Some(Tint::Neon) => self.tint(NEON),
            Some(Tint::Theme) => self.gradient_color(i, false),
            Some(Tint::ThemeSolid) => self.tint(self.theme.gradient.first().copied().unwrap_or(self.theme.flash)),
            _ => self.gradient_color(i, true),
        }
    }

    fn brightness(&self) -> f32 {
        self.t.nixie_look.map_or(1.0, |s| s.brightness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    fn digit(k: u8, comma: bool) -> Lamp {
        Lamp::Tube {
            group: Group::Digits,
            k,
            comma,
        }
    }

    #[test]
    fn lays_out_tubes_and_wires() {
        let g = glyphs("12:34.5", 200, 60, Style::default(), false).expect("fits");
        let nx = g.nixie.as_ref().expect("nixie layout");
        let digits: Vec<_> = nx.slots.iter().map(|s| s.lamp).collect();
        assert_eq!(digits.len(), 6, "five tubes and a colon: {digits:?}");
        assert_eq!(digits[2], Lamp::Colon);
        // The '.' lights the comma of the tube before it.
        assert_eq!(digits[4], digit(4, true));
        assert!(g.chars.iter().any(|&c| c != ' '), "wires drawn");
        // Tubes don't overlap.
        assert!(nx.slots.windows(2).all(|p| p[0].x + p[0].w < p[1].x));
        // Nothing fits in a tiny space, and some characters have no tube.
        assert!(glyphs("12:34", 20, 5, Style::default(), false).is_none());
        // A character no tube has gets a blank one.
        let g = glyphs("50€", 200, 60, Style::default(), false).expect("fits");
        assert_eq!(g.nixie.expect("nixie layout").slots[2].lamp, Lamp::Blank);
        // No colon: a gap instead.
        let g = glyphs(
            "12:34",
            200,
            60,
            Style {
                separator: Separator::Off,
                ..Style::default()
            },
            false,
        )
        .expect("fits");
        assert_eq!(g.nixie.expect("nixie layout").slots.len(), 4);
        // One dot: a lamp low between the tubes, lit only near the bottom.
        let g = glyphs(
            "12:34",
            200,
            60,
            Style {
                separator: Separator::Dot,
                ..Style::default()
            },
            false,
        )
        .expect("fits");
        let nx = g.nixie.as_ref().expect("nixie layout");
        let dot = nx.slots[2];
        assert_eq!(dot.lamp, Lamp::Colon);
        let rows: Vec<usize> = (0..g.h)
            .filter(|r| (dot.x..dot.x + dot.w).any(|c| g.chars[r * g.w + c] != ' '))
            .collect();
        assert!(
            !rows.is_empty() && rows.iter().all(|&r| r >= g.h * 3 / 4),
            "dot rows {rows:?} of {}",
            g.h
        );
    }

    #[test]
    fn letters_go_in_symbol_tubes() {
        let lamps = |t: &str| -> Vec<(Group, char)> {
            let g = glyphs(t, 400, 60, Style::default(), false).expect("fits");
            g.nixie
                .expect("nixie layout")
                .slots
                .iter()
                .filter_map(|s| match s.lamp {
                    Lamp::Tube { group, k, .. } => Some((group, group.symbols().chars().nth(usize::from(k))?)),
                    Lamp::Colon | Lamp::Blank => None,
                })
                .collect()
        };
        // Units after a number; the same letters elsewhere are capitals.
        assert_eq!(
            lamps("2d 1h"),
            [
                (Group::Digits, '2'),
                (Group::Units, 'd'),
                (Group::Digits, '1'),
                (Group::Units, 'h')
            ]
        );
        assert_eq!(
            lamps("dam!"),
            [
                (Group::Letters(0), 'D'),
                (Group::Letters(0), 'A'),
                (Group::Letters(1), 'M'),
                (Group::Signs, '!')
            ]
        );
        assert_eq!(lamps("ZOO")[0], (Group::Letters(2), 'Z'));
        // Every symbol has a wire, and each group fits a tube's eleven cathodes.
        for g in [
            Group::Letters(0),
            Group::Letters(1),
            Group::Letters(2),
            Group::Units,
            Group::Signs,
        ] {
            assert!(g.symbols().len() <= 11);
            for k in 0..g.symbols().len() as u8 {
                assert!(!g.strokes(k).is_empty(), "{g:?} {k}");
            }
        }
    }

    #[test]
    fn long_text_wraps_into_bigger_tubes() {
        let text = "break time, now, get coffee!";
        let style = Style::default();
        // On one line it only fits in small tubes, if at all.
        let one = glyphs(text, 279, 70, style, false);
        let wrapped = glyphs(text, 279, 70, style, true).expect("fits wrapped");
        let nx = wrapped.nixie.as_ref().expect("nixie layout");
        let lines: std::collections::BTreeSet<usize> = nx.slots.iter().map(|s| s.y).collect();
        assert!(lines.len() > 1, "wrapped onto {} lines", lines.len());
        let tube = |g: &Glyphs| g.nixie.as_ref().map_or(0, |n| n.slots[0].w);
        assert!(
            one.as_ref().is_none_or(|g| tube(g) < tube(&wrapped)),
            "bigger tubes when wrapped"
        );
        assert!(wrapped.w <= 279 && wrapped.h <= 70);
        // Each line starts at the left.
        for y in &lines {
            assert_eq!(nx.slots.iter().filter(|s| s.y == *y).map(|s| s.x).min(), Some(0));
        }
        // A hyphen stays at the end of a line; a period after a digit takes no room.
        let ways = wrappings("ONE-TWO", Separator::Colon);
        assert_eq!(ways[1], [(0, "ONE-".to_string()), (4, "TWO".to_string())]);
        assert_eq!(
            wrappings("1.5 AB", Separator::Colon)[1],
            [(0, "1.5".to_string()), (4, "AB".to_string())]
        );
        // Commas and a period after a word are signs; after a digit, the comma cathode.
        let signs = |t: &str| {
            glyphs(t, 400, 60, style, false)
                .expect("fits")
                .nixie
                .expect("nixie layout")
                .slots
                .iter()
                .filter(|s| {
                    matches!(
                        s.lamp,
                        Lamp::Tube {
                            group: Group::Signs,
                            ..
                        }
                    )
                })
                .count()
        };
        assert_eq!(signs("NOW, GO."), 2);
        assert_eq!(signs("12.5"), 0);
        // The clock itself never wraps.
        let clock = glyphs("2d 03:04:05", 279, 70, style, false).expect("fits");
        assert!(clock.nixie.expect("nixie layout").slots.iter().all(|s| s.y == 0));
    }

    #[test]
    fn a_fallback_font_keeps_the_tube_color() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        target.update(crate::font::block("WAIT", 1), 0.0, usize::MAX);
        target.nixie_look = Some(Style::default());
        let sc = Scene {
            t: &target,
            ox: 0,
            oy: 0,
            sw: 80,
            sh: 24,
            theme: &themes[0],
            now: 0.0,
            paused: false,
            done: false,
            tick_fx: false,
            urgency: 0.0,
            rest: themes[0].bg,
            rest_k: 1.0,
            blink_dark: false,
            pulse: 0.0,
        };
        let i = (0..sc.len()).find(|&i| sc.ch(i) != ' ').expect("a lit cell");
        assert_eq!(sc.settled(i).expect("drawn").fg, NEON);
        // Done, the tubes flare in their own color, never fade toward the flash color.
        for now in [0.0, 0.1, 0.2, 0.3] {
            let done = Scene { done: true, now, ..sc };
            let Rgb(r, g, b) = done.settled(i).expect("drawn").fg;
            // Scaled (a flare clips red, nudging it a little toward yellow),
            // but still saturated orange: a pale flash color would lift blue.
            assert!(r > 180 && g < 170 && b < 40, "orange at {now}: {r},{g},{b}");
        }
    }

    #[test]
    fn title_tubes_sit_under_the_clock() {
        let clock = glyphs("12:34", 200, 40, Style::default(), false).expect("fits");
        assert!(title("deep work", 136, Style::default()).is_some(), "a two-word title");
        let small = title("focus", 200, Style::default()).expect("fits");
        let (g, by) = crate::font::stack(&clock, 1, &small);
        let nt = g.nixie_title.expect("title tubes");
        assert_eq!(nt.dy, by);
        assert_eq!(nt.slots.len(), 5);
        assert!(title("a much too long title for this", 40, Style::default()).is_none());
    }

    /// Sizes a long title is too wide for don't push the clock's tubes out of the cache.
    #[test]
    fn a_long_title_keeps_the_clocks_tubes_cached() {
        let style = Style::default();
        let clock = || {
            glyphs("24:59", 198, 40, style, false)
                .and_then(|g| g.nixie)
                .expect("fits")
        };
        let before = clock();
        let title = title("Write the report", 196, style).expect("fits");
        assert!(title.w <= 196 && title.nixie.expect("tubes").slots[0].w < TITLE_TUBE_W - 3);
        assert!(Rc::ptr_eq(&before.field, &clock().field));
    }

    #[test]
    fn every_digit_has_its_own_wire() {
        let field = Field::new(14, 10, false, 1);
        for a in 0..10 {
            let on = |d: usize| {
                field
                    .cathodes(Group::Digits)
                    .dist
                    .iter()
                    .filter(|p| p[d] < STROKE)
                    .count()
            };
            assert!(on(a) > 10, "digit {a} barely drawn");
            for b in 0..a {
                let differ = field
                    .cathodes(Group::Digits)
                    .dist
                    .iter()
                    .filter(|p| (p[a] < STROKE) != (p[b] < STROKE))
                    .count();
                assert!(differ > 10, "digits {a} and {b} look alike");
            }
        }
    }

    #[test]
    fn curves_turn_on_pixels() {
        // Where a curve runs flat (a 0's top, bottom and sides, the 2's top,
        // the 3's, 6's and 8's bottoms), a cross-section through it peaks
        // on a full-strength pixel with the same soft edge on both sides,
        // like a straight wire, at every size, also in octants.
        let mut bad = Vec::new();
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                let c = f.cathodes(Group::Digits);
                let lines = |d: u8| {
                    let at = |u: f32| (u * f.s) as usize;
                    // A column (or row, `upright` false) across the wire, and the part of it to search.
                    let (x, y) = (at(0.5 + PAD), at(0.8 + f.v0));
                    match d {
                        0 => vec![(x, 0..y, true), (x, y..f.h, true), (y, 0..x, false), (y, x..f.w, false)],
                        2 => vec![(x, 0..at(0.3 + f.v0), true)],
                        _ => vec![(x, at(1.3 + f.v0)..f.h, true)],
                    }
                };
                for d in [0, 2, 3, 6, 8] {
                    for (mid, range, upright) in lines(d) {
                        // The line beside it too: a 0 an even number of pixels wide has a flat top two pixels long.
                        let best = (mid - 1..=mid + 1)
                            .map(|across| {
                                let core = |i: usize| {
                                    let j = if upright { i * f.w + across } else { across * f.w + i };
                                    c.shade[j].core[usize::from(d)]
                                };
                                let peak = range
                                    .clone()
                                    .max_by(|&a, &b| core(a).total_cmp(&core(b)))
                                    .expect("pixels");
                                (core(peak), core(peak - 1), core(peak + 1))
                            })
                            .max_by(|a, b| (a.0 - (a.1 - a.2).abs()).total_cmp(&(b.0 - (b.1 - b.2).abs())))
                            .expect("lines");
                        let (top, lo, hi) = best;
                        if !(top > 0.9 && (lo - hi).abs() < 0.2) {
                            bad.push(format!(
                                "tube {tube_w} (x{m}): the {d}'s curve in {range:?} peaks at {top} ({lo} {hi})"
                            ));
                        }
                    }
                }
            }
        }
        assert!(
            bad.is_empty(),
            "{} curves off the pixels:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    #[test]
    fn octant_wires_have_no_lumps() {
        // In octants a pixel is lit or not, picked within half a pixel of the
        // wire: where a line steps, that can light the corner pixel too.
        // `thin` takes those off, and only those: no wire breaks apart and
        // no loop opens (the same pieces and holes).
        let regions = |px: &[bool], w: usize, h: usize, lit: bool| {
            // Lit pixels join corner to corner, unlit ones only side to side.
            let steps: &[(isize, isize)] = if lit {
                &[(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]
            } else {
                &[(0, -1), (-1, 0), (1, 0), (0, 1)]
            };
            let mut seen = vec![false; px.len()];
            let mut n = 0;
            for j in (0..px.len()).filter(|&j| px[j] == lit) {
                if seen[j] {
                    continue;
                }
                n += 1;
                let mut todo = vec![j];
                seen[j] = true;
                while let Some(i) = todo.pop() {
                    let (x, y) = ((i % w) as isize, (i / w) as isize);
                    for (dx, dy) in steps {
                        let (nx, ny) = (x + dx, y + dy);
                        if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                            let k = ny as usize * w + nx as usize;
                            if px[k] == lit && !seen[k] {
                                seen[k] = true;
                                todo.push(k);
                            }
                        }
                    }
                }
            }
            n
        };
        let shape = |px: &[bool], w: usize, h: usize| (regions(px, w, h, true), regions(px, w, h, false));
        let mut lumps_before = 0;
        for tube_w in MIN_FINE_TUBE_W..SMALL_TUBE_W {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 2);
            let thr = (STROKE / 2.0).max(0.5 / f.s);
            let (w, h) = (f.w, f.h);
            for group in [Group::Digits, Group::Letters(0), Group::Letters(1), Group::Letters(2)] {
                let c = f.cathodes(group);
                for (k, name) in group.symbols().chars().enumerate() {
                    let dist = |x: usize, y: usize| c.dist[y * w + x][k];
                    let lumps = |px: &[bool]| {
                        (0..w * h)
                            .filter(|&j| px[j])
                            .filter(|&j| {
                                let (x, y) = (j % w, j / w);
                                [(x.wrapping_sub(1), x > 0), (x + 1, x + 1 < w)]
                                    .iter()
                                    .any(|&(ax, okx)| {
                                        [(y.wrapping_sub(1), y > 0), (y + 1, y + 1 < h)]
                                            .iter()
                                            .any(|&(by, oky)| {
                                                okx && oky
                                                    && px[y * w + ax]
                                                    && px[by * w + x]
                                                    && !px[by * w + ax]
                                                    && dist(x, y) > dist(ax, y)
                                                    && dist(x, y) > dist(x, by)
                                            })
                                    })
                            })
                            // One that joins two parts of the wire (a Q's tail to its ring) or closes a loop stays.
                            .filter(|&j| {
                                let mut without = px.to_vec();
                                without[j] = false;
                                shape(&without, w, h) == shape(px, w, h)
                            })
                            .count()
                    };
                    let mut px: Vec<bool> = (0..w * h).map(|j| dist(j % w, j / w) < thr).collect();
                    let before = shape(&px, w, h);
                    lumps_before += lumps(&px);
                    thin(&mut px, w, h, dist);
                    assert_eq!(shape(&px, w, h), before, "tube {tube_w}: {name} broke apart");
                    assert_eq!(lumps(&px), 0, "tube {tube_w}: {name} keeps lumps");
                    // What the tube shows: thinned, with stairs for the slanted wires.
                    let shown: Vec<bool> = c.fine.iter().map(|b| b >> k & 1 == 1).collect();
                    assert_eq!(shape(&shown, w, h), before, "tube {tube_w}: {name} shows broken");
                    // Drawn digits (`DRAWN`) have square corners where the wires
                    // round off: what the wire calls a lump there is a corner.
                    let drawn = group == Group::Digits && (w, h) == (DRAWN_AT.0, DRAWN_AT.1);
                    if !drawn {
                        assert_eq!(lumps(&shown), 0, "tube {tube_w}: {name} shows lumps");
                    }
                }
            }
        }
        assert!(lumps_before > 0, "nothing to thin: the test looks at the wrong pixels");
    }

    #[test]
    fn octant_slants_step_evenly() {
        // The 7's slanted wire in octants: steps all the same length, or
        // strictly alternating, at every size (its foot and its corner with
        // the top bar may move a pixel for that).
        for tube_w in MIN_FINE_TUBE_W..SMALL_TUBE_W {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 2);
            let c = f.cathodes(Group::Digits);
            let lit = |x: usize, y: usize| c.fine[y * f.w + x] >> 7 & 1 == 1;
            let rows: Vec<Vec<usize>> = (0..f.h).map(|y| (0..f.w).filter(|&x| lit(x, y)).collect()).collect();
            // Below the top bar (the first row with more than one pixel lit).
            let bar = rows.iter().position(|r| r.len() > 1).expect("a top bar");
            // From the bar's last pixel, where the stairs start (the eye
            // counts it in the first step), down its slanted wire.
            let last = *rows[bar].last().expect("a pixel");
            let xs: Vec<usize> = std::iter::once(last)
                .chain(rows[bar + 1..].iter().filter(|r| !r.is_empty()).map(|r| r[0]))
                .collect();
            let mut runs: Vec<usize> = Vec::new();
            for (i, x) in xs.iter().enumerate() {
                if i > 0 && xs[i - 1] == *x {
                    *runs.last_mut().expect("a run") += 1;
                } else {
                    runs.push(1);
                }
            }
            let same = |runs: &[usize]| runs.iter().all(|&r| r == runs[0]);
            let alternating =
                runs.windows(2).all(|w| w[0].abs_diff(w[1]) == 1) && runs.windows(3).all(|w| w[0] == w[2]);
            // A length no pixel's move makes even (17 is prime) keeps one odd
            // step, in the very middle, where it shows least.
            let mid = runs.len() / 2;
            let odd_middle = runs.len() % 2 == 1
                && same(&[&runs[..mid], &runs[mid + 1..]].concat())
                && runs[mid].abs_diff(runs[0]) == 1;
            assert!(
                same(&runs) || alternating || odd_middle,
                "tube {tube_w}: the 7 steps {runs:?}"
            );
        }
    }

    #[test]
    fn an_eights_loops_meet_on_one_row() {
        // Down the middle of an 8: its top, its waist and its bottom, each
        // one pixel (or one bright core) tall, in octants and half blocks.
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                let c = f.cathodes(Group::Digits);
                let lit = |x: usize, y: usize| {
                    let j = y * f.w + x;
                    if m == 2 {
                        c.fine[j] >> 8 & 1 == 1
                    } else {
                        c.shade[j].core[8] > 0.75
                    }
                };
                // The middle column, or both middle ones in an even width.
                let middle = if f.w % 2 == 1 {
                    f.w / 2..f.w / 2 + 1
                } else {
                    f.w / 2 - 1..f.w / 2 + 1
                };
                for x in middle {
                    let col: Vec<bool> = (0..f.h).map(|y| lit(x, y)).collect();
                    let runs: Vec<usize> = col.split(|&l| !l).map(<[bool]>::len).filter(|&n| n > 0).collect();
                    assert_eq!(
                        runs,
                        [1, 1, 1],
                        "tube {tube_w} (x{m}), column {x}: the 8 crosses it as {runs:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_smallest_tubes_show_the_drawn_digits() {
        // 10 pixels a row, and the 9 is the 6 turned around.
        assert!(DRAWN.iter().flatten().all(|r| r.len() == DRAWN_AT.0));
        let turned: Vec<String> = DRAWN[6].iter().rev().map(|r| r.chars().rev().collect()).collect();
        assert_eq!(turned, DRAWN[9]);
        // The tube shows them where they go, and nothing else.
        let f = Field::new(MIN_FINE_TUBE_W, tube_rows(MIN_FINE_TUBE_W), false, 2);
        assert_eq!((f.w, f.h), (DRAWN_AT.0, DRAWN_AT.1));
        let c = f.cathodes(Group::Digits);
        for (k, rows) in DRAWN.iter().enumerate() {
            for y in 0..f.h {
                let shown: String = (0..f.w)
                    .map(|x| if c.fine[y * f.w + x] >> k & 1 == 1 { '#' } else { '.' })
                    .collect();
                let want = y
                    .checked_sub(DRAWN_AT.2)
                    .and_then(|i| rows.get(i))
                    .map_or(".".repeat(f.w), |r| (*r).to_string());
                assert_eq!(shown, want, "the {k}, row {y}");
            }
        }
        // The next size draws from the wires again.
        let f = Field::new(MIN_FINE_TUBE_W + 1, tube_rows(MIN_FINE_TUBE_W + 1), false, 2);
        assert_ne!((f.w, f.h), (DRAWN_AT.0, DRAWN_AT.1));
    }

    #[test]
    fn hinting_keeps_every_symbol_its_size() {
        // Hinting moves wires by under a pixel each, so a symbol's width and
        // height stay within a pixel of the drawing's: no part of it may be
        // squeezed away (marks close together once took a fifth off an A).
        let mut bad = Vec::new();
        let size = |lines: &[Vec<Pt>]| {
            let pts = || lines.iter().flatten();
            let span =
                |at: fn(&Pt) -> f32| pts().map(at).fold(f32::MIN, f32::max) - pts().map(at).fold(f32::MAX, f32::min);
            (span(|p| p.0), span(|p| p.1))
        };
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                for group in [
                    Group::Digits,
                    Group::Letters(0),
                    Group::Letters(1),
                    Group::Letters(2),
                    Group::Units,
                    Group::Signs,
                ] {
                    for (k, name) in group.symbols().chars().enumerate() {
                        let lines = f.lines(group, k as u8);
                        let ((w0, h0), (w1, h1)) = (size(&lines), size(&hint(&lines, f.s, f.v0)));
                        let off = ((w1 - w0).abs().max((h1 - h0).abs())) * f.s;
                        if off > 1.0 {
                            bad.push(format!("tube {tube_w} (x{m}): {name} off by {off:.2} px"));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} symbols resized:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn the_fives_tail_ends_under_its_upright() {
        // The 5's upright and the end of its bowl's tail line up, at every
        // size: else the tail stops a column off where the upright starts.
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                let lines = hint(&f.lines(Group::Digits, 5), f.s, f.v0);
                let (foot, tail) = (lines[0][2], lines[0][lines[0].len() - 1]);
                assert!(
                    (foot.0 - tail.0).abs() < 1e-4,
                    "tube {tube_w} (x{m}): the 5's upright at {}, its tail at {}",
                    foot.0 * f.s,
                    tail.0 * f.s
                );
            }
        }
    }

    #[test]
    fn near_marks_share_a_pixel() {
        // Two marks under half a pixel apart go on one pixel center, also
        // with a pixel's edge between them: else they came out a whole pixel
        // apart at some sizes (a dot two rows tall, a 2's base sticking out).
        let mut bad = Vec::new();
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                for group in [
                    Group::Digits,
                    Group::Letters(0),
                    Group::Letters(1),
                    Group::Letters(2),
                    Group::Units,
                    Group::Signs,
                ] {
                    for (k, name) in group.symbols().chars().enumerate() {
                        let lines = f.lines(group, k as u8);
                        for (axis, off) in [('x', PAD), ('y', f.v0)] {
                            let at = |p: Pt| if axis == 'x' { p.0 } else { p.1 };
                            let anchors = anchors(&lines, at, f.s, off);
                            let to = |u: f32| warp(&anchors, u);
                            let mut marks: Vec<f32> = lines.iter().flat_map(|l| turns_at(l, at)).collect();
                            marks.sort_by(f32::total_cmp);
                            for p in marks.windows(2) {
                                let (gap, got) = ((p[1] - p[0]) * f.s, (to(p[1]) - to(p[0])) * f.s);
                                if gap < 0.49 && got > 0.01 {
                                    bad.push(format!(
                                        "tube {tube_w} (x{m}): {name} {axis} {gap:.2} px apart, drawn {got:.2}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} split:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn tails_end_under_what_is_above() {
        // The 3's tail ends under its bar's left end, the S's under its upper
        // bowl's left side, at every size (the 5: `the_fives_tail_ends_under_its_upright`).
        let mut bad = Vec::new();
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                for (name, group) in [('3', Group::Digits), ('S', Group::Letters(1))] {
                    let k = group.symbols().find(name).expect("a symbol") as u8;
                    let lines = hint(&f.lines(group, k), f.s, f.v0);
                    let above = lines[0].iter().map(|p| p.0).fold(f32::MAX, f32::min);
                    let above = if name == '3' { lines[0][0].0 } else { above };
                    let tail = lines[lines.len() - 1].last().expect("a point").0;
                    if (above - tail).abs() * f.s > 0.01 {
                        bad.push(format!(
                            "tube {tube_w} (x{m}): {name} {:.2} px off",
                            (tail - above) * f.s
                        ));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} off:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn the_s_is_one_wire() {
        // Its two curves meet in the middle, also in big tubes: ends a hair
        // apart in the drawing came out a pixel apart there.
        for tube_w in MIN_TUBE_W..100 {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let k = Group::Letters(1).symbols().find('S').expect("an S") as u8;
            let lines = hint(&f.lines(Group::Letters(1), k), f.s, f.v0);
            let (upper, lower) = (lines[0][lines[0].len() - 1], lines[1][0]);
            let gap = (upper.0 - lower.0).hypot(upper.1 - lower.1) * f.s;
            assert!(gap < 0.01, "tube {tube_w}: the S's curves end {gap:.2} px apart");
        }
    }

    #[test]
    fn bowls_stay_round() {
        // Only a bowl's outermost point is on its rightmost column. With the
        // 5's bar ending just short of its bowl, or a B's upper bowl just
        // short of the lower one, hinting both onto one pixel put all of the
        // curve between them there too, a straight wall.
        let mut bad = Vec::new();
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                for (name, group, line, from) in [
                    ('5', Group::Digits, 0, 3),
                    ('B', Group::Letters(0), 1, 0),
                    ('B', Group::Letters(0), 2, 0),
                ] {
                    let k = group.symbols().find(name).expect("a symbol") as u8;
                    let lines = hint(&f.lines(group, k), f.s, f.v0);
                    let bowl = &lines[line][from..];
                    let right = bowl.iter().map(|p| p.0).fold(f32::MIN, f32::max);
                    let on_it = bowl.iter().filter(|p| (right - p.0) * f.s < 1e-3).count();
                    if on_it != 1 {
                        bad.push(format!("tube {tube_w} (x{m}): {name} (wire {line}), {on_it} points"));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} flat:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn symmetric_symbols_stay_symmetric() {
        // The 0, the 8, O, H and the like are their own mirror images, and
        // the tube is too: hinting must not shift one side and not the other.
        let mut bad = Vec::new();
        for (m, sizes) in [(1, MIN_TUBE_W..40), (2, MIN_FINE_TUBE_W..SMALL_TUBE_W)] {
            for tube_w in sizes {
                let f = Field::new(tube_w, tube_rows(tube_w), false, m);
                for (group, k) in [
                    (Group::Digits, 0_u8),
                    (Group::Digits, 8),
                    (Group::Letters(0), 7),
                    (Group::Letters(1), 3),
                ] {
                    let c = f.cathodes(group);
                    let core = |x: usize, y: usize| c.shade[y * f.w + x].core[usize::from(k)];
                    let off = (0..f.h)
                        .flat_map(|y| (0..f.w / 2).map(move |x| (x, y)))
                        .map(|(x, y)| (core(x, y) - core(f.w - 1 - x, y)).abs())
                        .fold(0.0, f32::max);
                    if off > 0.05 {
                        bad.push(format!(
                            "tube {tube_w} (x{m}): {} off by {off}",
                            group.symbols().chars().nth(usize::from(k)).expect("a symbol")
                        ));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} lopsided:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn straight_wires_sit_on_pixels() {
        // The 4's upright and crossbar get full-strength pixels at any size.
        for tube_w in MIN_TUBE_W..40 {
            let rows = ((H + 2.0 * PAD) * tube_w as f32 / (1.0 + 2.0 * PAD) / 2.0).ceil() as usize;
            let f = Field::new(tube_w, rows, false, 1);
            let full = f.cathodes(Group::Digits).dist.iter().filter(|p| p[4] < 1e-3).count();
            assert!(
                full as f32 > 1.5 * f.s,
                "tube {tube_w}: only {full} pixels on the 4's wires"
            );
        }
    }

    #[test]
    fn straight_wires_are_soft_alike_on_both_sides() {
        // At every size, a cross-section of each straight wire (the 4's
        // upright and crossbar, the 1's upright, the 7's top): the same soft
        // edge on both sides, and all alike, so they look equally thick.
        let near = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01);
        for tube_w in MIN_TUBE_W..40 {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let c = f.cathodes(Group::Digits);
            let px = |u: f32| ((u + PAD) * f.s) as usize;
            let py = |u: f32| ((u + f.v0) * f.s) as usize;
            // The crossbar just left of the upright, past the pixels the upright
            // lights (`cover`), where the diagonal is still far above.
            let reach = STROKE.max(1.0 / f.s) / 2.0 * f.s + 0.5;
            let beside = px(0.75) - (reach - 1e-3).ceil() as usize;
            // Digit, the wire's position, the pixel row or column across it, and whether it's upright.
            let wires = [
                (4, 0.75, py(1.4), true),
                (4, 1.1, beside, false),
                (1, 0.5, py(0.8), true),
                (7, 0.0, px(0.6), false),
            ];
            let mut first: Option<Vec<f32>> = None;
            for (d, at, across, upright) in wires {
                let pixel = |i: usize| if upright { across * f.w + i } else { i * f.w + across };
                let n = if upright { f.w } else { f.h };
                let core = |i: usize| c.shade[pixel(i)].core[d];
                // The wire's own pixel (`hint` puts it on one).
                let mid = if upright { px(at) } else { py(at) };
                // Out to the first unlit pixel on each side.
                let lo = (0..mid).rev().find(|&i| core(i) < 1e-3).expect("an edge");
                let hi = (mid..n).find(|&i| core(i) < 1e-3).expect("an edge");
                let cut: Vec<f32> = (lo..=hi).map(core).collect();
                let back: Vec<f32> = cut.iter().rev().copied().collect();
                assert!(
                    near(&cut, &back),
                    "tube {tube_w}: the {d}'s wire at {at} lopsided: {cut:?}"
                );
                let c0 = first.get_or_insert_with(|| cut.clone());
                assert!(
                    near(&cut, c0),
                    "tube {tube_w}: the {d}'s wire at {at} {cut:?} unlike {c0:?}"
                );
            }
        }
    }

    #[test]
    fn a_lone_wire_glows_alike_on_both_sides() {
        // The 1's upright is the only wire in its tube: its glow is the same
        // on both sides at every size, also where the wide blur runs at
        // reduced resolution (`soft`, from about 45 cells).
        for tube_w in (MIN_TUBE_W..40).chain((40..=120).step_by(5)) {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let c = f.cathodes(Group::Digits);
            let (x, y) = (((0.5 + PAD) * f.s) as usize, ((0.8 + f.v0) * f.s) as usize);
            let glow = |i: usize| c.shade[y * f.w + i].halo[1];
            for d in 1..=x.min(f.w - 1 - x) {
                let (l, r) = (glow(x - d), glow(x + d));
                assert!(
                    (l - r).abs() < 0.005,
                    "tube {tube_w}: glow {d} px out {l} on the left, {r} on the right"
                );
            }
        }
    }

    #[test]
    fn wire_ends_glow_like_their_sides() {
        // The glow wraps around a wire's end like a sleeve: past the 1's
        // top and bottom about as strong as beside it, not cut off (a blur
        // alone gives an end half its light). And the wire ends on a full
        // pixel, with the same soft edge past it as beside it (else the end
        // falls between two pixels, neither lit full).
        for tube_w in MIN_TUBE_W..40 {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let c = f.cathodes(Group::Digits);
            let at = |x: usize, y: usize| c.shade[y * f.w + x];
            let mid = f.h / 2;
            let x = (0..f.w)
                .max_by(|&a, &b| at(a, mid).core[1].total_cmp(&at(b, mid).core[1]))
                .expect("pixels");
            let full: Vec<usize> = (0..f.h).filter(|&y| at(x, y).core[1] > 0.95).collect();
            for (end, step) in [(full[0], -1_isize), (full[full.len() - 1], 1)] {
                let past = |d: usize| end.checked_add_signed(step * d as isize).filter(|&y| y < f.h);
                let edge = past(1).map_or(0.0, |y| at(x, y).core[1]);
                assert!(
                    (edge - at(x + 1, mid).core[1]).abs() < 0.15,
                    "tube {tube_w}: the 1's end has {edge} past it, its side {}",
                    at(x + 1, mid).core[1]
                );
                for d in 1..=3 {
                    let Some(y) = past(d) else { break };
                    let (glow, beside) = (at(x, y).halo[1], at(x + d, mid).halo[1]);
                    assert!(
                        glow > 0.85 * beside,
                        "tube {tube_w}: glow {d} px past the 1's end {glow}, beside it {beside}"
                    );
                }
            }
        }
    }

    #[test]
    fn reduced_blurs_keep_the_light_where_it_was() {
        // A lone line through `soft`'s shortcut (each reduction, the line at
        // each place in its box): about as even on both sides, and as wide,
        // as at full resolution; within 0.01, under a level of the glow.
        let (w, h) = (240, 4);
        for (s, sigma) in [
            (27.5, 1.237 * GLOW_R),
            (45.0, 1.237 * GLOW_R),
            (60.0, 1.237 * GLOW_R),
            (27.5, NEAR_R),
        ] {
            let f = (sigma * s / 1.5).floor() as usize;
            assert!(f > 1, "s {s}: not reduced");
            for x in 120..120 + f {
                let core: Vec<[f32; 1]> = (0..w * h).map(|j| [f32::from(u8::from(j % w == x))]).collect();
                let (got, want) = (soft(&core, w, h, s, sigma, false), soft(&core, w, h, s, sigma, true));
                let at = |v: &[[f32; 1]], i: usize| v[2 * w + i][0];
                for d in 0..(4.0 * sigma * s) as usize {
                    let (l, r) = (at(&got, x - d), at(&got, x + d));
                    assert!(
                        (l - r).abs() < 0.01,
                        "s {s} f {f}, x {x}: {d} px out {l} left, {r} right"
                    );
                    assert!(
                        (l - at(&want, x - d)).abs() < 0.01,
                        "s {s} f {f}, x {x}: {d} px out {l}, full res {}",
                        at(&want, x - d)
                    );
                }
            }
        }
    }

    /// A 120 x 36 screen showing `target`, at rest.
    fn scene<'a>(target: &'a crate::scene::Target, themes: &'a [crate::theme::Theme]) -> Scene<'a> {
        Scene {
            t: target,
            ox: 1,
            oy: 1,
            sw: 120,
            sh: 36,
            theme: &themes[0],
            now: 10.0,
            paused: false,
            done: false,
            tick_fx: true,
            urgency: 0.0,
            rest: themes[0].bg,
            rest_k: 1.0,
            blink_dark: false,
            pulse: 0.0,
        }
    }

    #[test]
    fn separators_come_up_with_the_digits() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        target.update(
            glyphs("24:59", 118, 32, Style::default(), false).expect("fits"),
            0.0,
            usize::MAX,
        );
        let sc = scene(&target, &themes);
        let nx = target.nixie.as_ref().unwrap();
        let (mut rest, mut base, mut lit) = (Frame::new(120, 36), Frame::new(120, 36), Frame::new(120, 36));
        sc.draw_settled(&mut rest);
        draw(&sc, nx, &mut base, false);
        // How an effect ends: the settled wires, the separators' dots included.
        under_effect(&sc, &mut lit, |f| sc.draw_cells(f, 0));
        // As far as the digits look, no further (from unlit to rest; the
        // crossfade after the effect does the rest of both).
        let part = |colon: bool| {
            let cells: Vec<CellAt> = slot_cells(&sc, nx)
                .filter(|(slot, _)| (slot.lamp == Lamp::Colon) == colon)
                .flat_map(|(_, cells)| cells)
                .collect();
            look(&sc, cells.iter(), &lit, &base, &rest)
        };
        let (seps, digits) = (part(true), part(false));
        assert!(digits < 0.99, "digits already at rest ({digits})");
        assert!((seps - digits).abs() < 0.05, "separators {seps} digits {digits}");
    }

    #[test]
    fn an_effect_ends_close_to_the_tubes_at_rest() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        target.update(
            glyphs("24:59", 118, 32, Style::default(), false).expect("fits"),
            0.0,
            usize::MAX,
        );
        let mut sc = scene(&target, &themes);
        let frame = |draw: &dyn Fn(&mut Frame)| {
            let mut f = Frame::new(120, 36);
            draw(&mut f);
            f
        };
        let rest = frame(&|f| sc.draw_settled(f));
        // How effects end: the settled wires over the unlit tubes, lit by them or not.
        let lit = frame(&|f| {
            under_effect(&sc, f, |f| sc.draw_cells(f, 0));
        });
        let unlit = frame(&|f| {
            draw(&sc, target.nixie.as_ref().unwrap(), f, false);
            sc.draw_cells(f, 0);
        });
        // Off the wires (a grid of blocks in effects, smooth at rest; the
        // crossfade takes those over), the light on the glass matches.
        let wires = frame(&|f| sc.draw_cells(f, 0));
        let lum = |c: Option<Rgb>| c.map_or(0.0, lum);
        let off = |a: &Frame| -> f32 {
            let (mut sum, mut n) = (0.0, 0.0);
            for y in 0..36 {
                for x in 0..120 {
                    let pixels = halves(a.get(x, y)).into_iter().zip(halves(rest.get(x, y)));
                    for ((p, q), w) in pixels.zip(halves(wires.get(x, y))) {
                        if w.is_none() && lum(q) > 30.0 {
                            sum += lum(p) - lum(q);
                            n += 1.0;
                        }
                    }
                }
            }
            sum / n
        };
        assert!(off(&lit).abs() < 3.0, "{} levels off", off(&lit));
        assert!(off(&unlit) < -10.0, "unlit only {} darker", off(&unlit));
        // With --no-effect-glow, effects leave the glass unlit.
        let mut plain = crate::scene::Target::empty();
        let style = Style {
            effect_glow: false,
            ..Style::default()
        };
        plain.update(glyphs("24:59", 118, 32, style, false).expect("fits"), 0.0, usize::MAX);
        let plain_sc = Scene { t: &plain, ..sc };
        let dark = frame(&|f| {
            under_effect(&plain_sc, f, |f| plain_sc.draw_cells(f, 0));
        });
        assert!(off(&dark) < -10.0, "glass lit by {} without effect glow", off(&dark));
        // The crossfade after an effect starts from its last frame, symbols
        // and all (one cut short in the middle, say).
        let mut fx = crate::effects::make(
            crate::effects::Kind::Decrypt,
            &sc,
            &mut rand::rngs::StdRng::seed_from_u64(1),
        );
        let mut last = Frame::new(120, 36);
        under_effect(&sc, &mut last, |f| fx.draw(&sc, 0.8, f));
        assert!(
            last.chars().chars().any(|c| !"▀▄█ ".contains(c)),
            "decrypt shows symbols then"
        );
        sc.rest_k = 0.0;
        let start = frame(&|f| {
            sc.draw_settled(f);
            crate::pixels::crossfade(&sc, &last, f);
        });
        assert!(start == last, "the crossfade starts where the effect ended");
    }

    #[test]
    fn glow_falls_off_like_light_from_a_wire() {
        // A straight wire, 40 pixels down the middle of a 41 x 60 field.
        let (w, h, s) = (41, 60, 30.0);
        let mut core = vec![[0.0]; w * h];
        for y in 10..50 {
            for x in 0..w {
                core[y * w + x] = [cover(x.abs_diff(20) as f32 / s, STROKE, 1.0 / s)];
            }
        }
        let g = halo(&core, w, h, s, GLOW_R, false);
        let at = |x: usize, y: usize| g[y * w + x][0];
        assert!((at(20, 30) - 1.0).abs() < 0.05, "middle {}", at(20, 30));
        // Like exp(-d / GLOW_R) beside it...
        let px = (2.0 * GLOW_R * s).round() as usize;
        let beside = at(20 + px, 30);
        assert!((beside - (-2.0f32).exp()).abs() < 0.07, "beside {beside}");
        // ...and fading at its ends, where less wire lights a pixel.
        assert!(at(20, 10) < 0.7 && at(20, 10) > 0.3, "end {}", at(20, 10));
        // Linear light and back.
        for v in [0.0, 12.0, 128.0, 255.0] {
            assert!((from_linear(to_linear(v)) - v).abs() < 1.0, "{v}");
        }
    }

    #[test]
    fn small_tubes_keep_bright_wires() {
        // A sub-pixel wire spreads over half-lit pixels (down to 0.58 at 8
        // cells); a curve between pixel centers still loses a little.
        for tube_w in MIN_TUBE_W..40 {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let cath = f.cathodes(Group::Digits);
            for k in 0..10 {
                let peak = cath.shade.iter().map(|s| s.core[k]).fold(0.0, f32::max);
                assert!(peak > 0.85, "tube {tube_w}: digit {k} peaks at {peak}");
            }
        }
    }

    #[test]
    fn slot_machine_runs_every_tube_through_all_its_cathodes() {
        // Digits, a letter tube of 11 (AM/PM), the units, the 4 of W-Z.
        for n in [10, 11, 3, 4] {
            for tubes in 1..=12 {
                let (stagger, end) = (slot_stagger(tubes), slot_duration(tubes));
                assert!(end <= SLOT_MAX, "{tubes} tubes take {end}s");
                for rank in 0..tubes {
                    let mut seen = [false; 11];
                    let mut t = 0.0;
                    while t < end {
                        seen[slot_digit(t - rank as f32 * stagger, 2, n) as usize] = true;
                        t += 1.0 / 120.0;
                    }
                    assert!(
                        seen[..n].iter().all(|&s| s),
                        "tube {rank} of {tubes} skipped a cathode of {n}"
                    );
                    assert_eq!(slot_digit(end - rank as f32 * stagger, 2, n), 2, "back to the time");
                }
            }
        }
    }

    #[test]
    fn a_shared_cathode_stays_lit_through_the_fade() {
        let (old, new) = (digit(8, true), digit(7, true));
        for k in [0.0, 0.3, 0.5, 0.8, 1.0] {
            let mut lit: Lit = [0.0; 11];
            lit_of(Some(new), k, &mut lit);
            lit_of(Some(old), 1.0 - k, &mut lit);
            assert!(
                (lit[COMMA_I] - 1.0).abs() < 1e-6,
                "comma at {} with k = {k}",
                lit[COMMA_I]
            );
            assert!((lit[7] - k).abs() < 1e-6 && (lit[8] - (1.0 - k)).abs() < 1e-6);
        }
    }

    #[test]
    fn cached_tubes_draw_the_same_and_follow_changes() {
        for tint in [Tint::Neon, Tint::Theme, Tint::ThemeSolid] {
            cache_follows_changes(tint);
        }
    }

    fn cache_follows_changes(tint: Tint) {
        let themes = crate::theme::builtin();
        let style = Style {
            blink: true,
            tint,
            ..Style::default()
        };
        let mut target = crate::scene::Target::empty();
        target.update(glyphs("12:34", 120, 36, style, false).expect("fits"), 0.0, usize::MAX);
        let mut sc = Scene {
            t: &target,
            ox: 2,
            oy: 2,
            sw: 120,
            sh: 36,
            theme: &themes[0],
            now: 10.0,
            paused: false,
            done: false,
            tick_fx: true,
            urgency: 0.0,
            rest: themes[0].bg,
            rest_k: 1.0,
            blink_dark: false,
            pulse: 0.0,
        };
        let frame = |sc: &Scene| {
            let mut f = Frame::new(120, 36);
            sc.draw_settled(&mut f);
            f
        };
        let first = frame(&sc);
        assert!(first == frame(&sc), "drawn again from the cache");
        sc.blink_dark = true;
        let dark = frame(&sc);
        assert!(dark != first, "the colon went dark");
        sc.blink_dark = false;
        sc.ox = 3;
        let moved = frame(&sc);
        assert!(moved != first && moved != dark, "drawn where the clock is now");
        sc.paused = true;
        let paused = frame(&sc);
        assert!(paused != moved, "dimmed while paused");
        sc.paused = false;
        sc.theme = &themes[1];
        if tint != Tint::Neon {
            assert!(frame(&sc) != moved, "another theme's colors");
        }
    }

    #[test]
    fn colors_suit_light_and_dark_backgrounds() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        target.update(
            glyphs("12:34", 120, 36, Style::default(), false).expect("fits"),
            0.0,
            usize::MAX,
        );
        for (rest, light) in [(Rgb(12, 12, 12), false), (Rgb(250, 248, 240), true)] {
            let sc = Scene {
                t: &target,
                ox: 0,
                oy: 0,
                sw: 120,
                sh: 36,
                theme: &themes[0],
                now: 0.0,
                paused: false,
                done: false,
                tick_fx: true,
                urgency: 0.0,
                rest,
                rest_k: 1.0,
                blink_dark: false,
                pulse: 0.0,
            };
            let c = sc.nixie_colors(0, 1.0);
            assert_eq!(c.light, light);
            // The glass stands out from the background either way, and the
            // core stays visible: brighter than the wire on dark, deeper on light.
            assert_eq!(lum(c.glass) < lum(rest), light, "glass {:?} on {rest:?}", c.glass);
            assert_eq!(lum(c.hot) < lum(c.wire), light, "core {:?}, wire {:?}", c.hot, c.wire);
        }
    }

    #[test]
    fn flicker_is_rare_and_brief() {
        // A minute at 60 fps for 8 tubes: steady nearly all the time, with a
        // few bursts, each over in a fraction of a second.
        let mut dim = 0;
        let mut bursts = 0;
        for n in 0..8 {
            let mut was = 1.0;
            for f in 0..3600 {
                let b = flicker(n, 100.0 + f64::from(f) / 60.0);
                assert!((0.78..=1.0).contains(&b));
                if b < 1.0 {
                    dim += 1;
                    bursts += usize::from(was >= 1.0);
                }
                was = b;
            }
        }
        assert!((5..60).contains(&bursts), "{bursts} bursts in 8 tube-minutes");
        assert!(dim < 8 * 3600 / 50, "dim in {dim} of {} frames", 8 * 3600);
    }

    #[test]
    fn small_tubes_in_octants_keep_their_pattern() {
        let style = Style {
            octants: true,
            ..Style::default()
        };
        // In a small window the tubes are small, so in octants; big ones aren't.
        let g = glyphs("00:14", 50, 20, style, false).expect("fits");
        assert_eq!(g.nixie.as_ref().expect("nixie layout").field.m, 2);
        let big = glyphs("00:14", 200, 60, style, false).expect("fits");
        assert_eq!(big.nixie.expect("nixie layout").field.m, 1);
        // Same pixel size, other pixels per cell: not the same field.
        let fine = Field::get(7, tube_rows(7), false, 2);
        let half = Field::get(14, tube_rows(14), false, 1);
        assert_eq!((fine.w, fine.h), (half.w, half.h));
        assert_eq!((fine.m, half.m), (2, 1));
        // A title fits a 66-column window in small tubes.
        assert!(title("deep work", 62, style).is_some(), "the title fits in small tubes");
        assert!(
            title("deep work", 62, Style::default()).is_none(),
            "but not in half-block ones"
        );
        // A pulse changes the colors, never which characters are drawn.
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        target.update(g, 0.0, usize::MAX);
        let frame = |pulse: f32| {
            let sc = Scene {
                t: &target,
                ox: 0,
                oy: 0,
                sw: 66,
                sh: 38,
                theme: &themes[0],
                now: 10.0,
                paused: false,
                done: false,
                tick_fx: true,
                urgency: 0.6,
                rest: themes[0].bg,
                rest_k: 1.0,
                blink_dark: false,
                pulse,
            };
            let mut f = Frame::new(66, 38);
            sc.draw_settled(&mut f);
            f
        };
        let (calm, flare) = (frame(0.0), frame(1.0));
        assert!(calm != flare, "the flare shows");
        assert_eq!(calm.chars(), flare.chars(), "the same pattern");
    }

    #[test]
    fn a_change_fades_over() {
        let old = glyphs("12", 200, 60, Style::default(), false)
            .and_then(|g| g.nixie)
            .expect("fits");
        let mut new = glyphs("13", 200, 60, Style::default(), false)
            .and_then(|g| g.nixie)
            .expect("fits");
        new.follow(&old, 5.0, usize::MAX);
        assert_eq!(new.slots[0].prev, None);
        assert_eq!(new.slots[1].prev, Some(digit(2, false)));
        assert!((new.slots[1].changed - 5.0).abs() < f64::EPSILON);
        // Past `fx_until` (fractions): no fade.
        let mut new = glyphs("13", 200, 60, Style::default(), false)
            .and_then(|g| g.nixie)
            .expect("fits");
        new.follow(&old, 5.0, 1);
        assert_eq!(new.slots[1].prev, None);
    }

    #[test]
    fn small_tubes_fade_in_their_glow() {
        // Small half-block tubes get less glow and fainter unlit cathodes,
        // fading in tube by tube to the full look; octant tubes keep theirs.
        let style = Style::default();
        let mut was = (0.0, 0.0);
        for tube_w in MIN_TUBE_W..FULL_LOOK_W + 3 {
            let s = style.sized(tube_w);
            assert!(
                s.glow >= was.0 && s.unlit >= was.1,
                "tube {tube_w} fainter than the one before"
            );
            assert!(
                s.glow - was.0 < style.glow / 5.0 || tube_w == MIN_TUBE_W,
                "tube {tube_w} jumps"
            );
            if tube_w >= FULL_LOOK_W {
                assert_eq!(s, style, "tube {tube_w}");
            }
            was = (s.glow, s.unlit);
        }
        assert!(style.sized(MIN_TUBE_W).glow < style.glow / 2.0);
        let octants = Style { octants: true, ..style };
        assert_eq!(octants.sized(MIN_FINE_TUBE_W), octants);
    }

    #[test]
    fn small_tubes_keep_their_separators() {
        // Small tubes get the faded look, and their separator's dots, under
        // a pixel there, must still show (the colon's two and the single dot).
        let themes = crate::theme::builtin();
        let mut bad = Vec::new();
        for separator in [Separator::Colon, Separator::Dot] {
            let style = Style {
                separator,
                ..Style::default()
            };
            let mut seen = Vec::new();
            for max_w in (40..118).step_by(2) {
                let mut target = crate::scene::Target::empty();
                target.update(glyphs("12:34", max_w, 30, style, false).expect("fits"), 0.0, usize::MAX);
                let nx = target.nixie.as_ref().unwrap();
                let tube_w = nx.slots[0].w;
                if tube_w >= FULL_LOOK_W || seen.contains(&tube_w) {
                    continue;
                }
                seen.push(tube_w);
                assert_eq!(nx.style, style.sized(tube_w), "tube {tube_w}");
                let sc = scene(&target, &themes);
                let mut f = Frame::new(120, 36);
                sc.draw_settled(&mut f);
                let brightest = |colon: bool| {
                    slot_cells(&sc, nx)
                        .filter(|(slot, _)| (slot.lamp == Lamp::Colon) == colon)
                        .flat_map(|(_, cells)| cells)
                        .flat_map(|(_, (x, y))| halves(f.get(x, y)))
                        .map(|c| lum(c.unwrap_or(sc.rest)))
                        .fold(0.0, f32::max)
                };
                let (dots, digits, bg) = (brightest(true), brightest(false), lum(sc.rest));
                if dots - bg <= (digits - bg) / 2.0 {
                    bad.push(format!(
                        "tube {tube_w}, {separator:?}: dots {dots}, digits {digits}, background {bg}"
                    ));
                }
            }
            assert_eq!(seen.len(), FULL_LOOK_W - MIN_TUBE_W, "{separator:?}: sizes {seen:?}");
        }
        assert!(bad.is_empty(), "{} dim:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn digits_are_centered() {
        // Each digit's hinted wire as centered as the 0's (so as many
        // columns left of it as right); the 1, a pixel wide, may be half a
        // pixel off in an even tube. Octants: as many pixel columns each side.
        let mut bad = Vec::new();
        for tube_w in MIN_TUBE_W..40 {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 1);
            let middle = |k: u8| {
                let xs = hint(&f.lines(Group::Digits, k), f.s, f.v0).concat();
                let (l, r) = xs
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(l, r), p| (l.min(p.0), r.max(p.0)));
                l.midpoint(r) * f.s
            };
            for k in 1..10 {
                let off = (middle(k) - middle(0)).abs();
                if off > if k == 1 { 0.5 } else { 0.0 } + 1e-3 {
                    bad.push(format!("tube {tube_w}: {k} is {off} pixels off"));
                }
            }
        }
        for tube_w in MIN_FINE_TUBE_W..SMALL_TUBE_W {
            let f = Field::new(tube_w, tube_rows(tube_w), false, 2);
            let c = f.cathodes(Group::Digits);
            for k in 0..10 {
                let cols: Vec<usize> = (0..f.w)
                    .filter(|&x| (0..f.h).any(|y| c.fine[y * f.w + x] >> k & 1 == 1))
                    .collect();
                let (l, r) = (cols[0], f.w - 1 - cols[cols.len() - 1]);
                if l.abs_diff(r) > usize::from(k == 1) {
                    bad.push(format!("tube {tube_w} (octants): {k} has {l} columns left, {r} right"));
                }
            }
        }
        assert!(bad.is_empty(), "{} off center:\n{}", bad.len(), bad.join("\n"));
    }
}
