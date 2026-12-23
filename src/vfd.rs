//! `--font vfd`: a vacuum fluorescent display, like the front panel of an AV
//! receiver. Blue-green phosphor characters (`Look`: a 5x7 dot matrix, 16
//! segments, or 7-segment digits with dot-matrix letters), the unlit dots
//! and segments faintly visible behind them, a soft glow, the grid mesh and
//! the filament wires in front, status indicators (`Icons`) under the
//! digits, and optionally the dark glass panel around it all.
//!
//! Drawn like the nixie tubes: a true-color image in half blocks (`▀`, a
//! cell's upper pixel as fg and lower as bg), blended over `Scene::rest`.
//! Each character is a set of shapes (dots or segment polygons) rasterized
//! once per size (`Slot`, cached); a layout puts them side by side
//! (`Area`). `Target.chars` hold the lit pixels as `▀▄█`, which effects
//! animate over the display drawn unlit (`under_effect`). Too small for
//! that, it is drawn in braille, a braille dot to a display dot, which
//! shows the lit dots only (one color a cell: no ghosts, glow or mesh).

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::{
    font::{Glyphs, NO_OWNER},
    glow::{add_light, blur, is_light, mix, rgbf, to_linear, to_rgb},
    pixels::{block, blocks, encode, halves},
    scene::Scene,
    term::{Cell, Frame},
    theme::Rgb,
};

/// How the characters are built.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, clap::ValueEnum)]
pub enum Look {
    /// A 5x7 dot matrix, like a receiver's text line
    Matrix,
    /// 16 segments (starbursts), like older receivers and car stereos
    Segment,
    /// 7-segment digits, dot-matrix letters
    Mixed,
}

/// The color of the lit display.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Tint {
    /// The blue-green of real VFD phosphor
    Phosphor,
    /// The theme's colors, held still
    Theme,
    /// One theme color (its first) for the whole display, no gradient
    ThemeSolid,
    /// The theme's colors drifting across the display like the other fonts
    ThemeHeavy,
}

/// The parts of the look that can be switched (from the command line).
#[derive(Clone, Copy, PartialEq, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "independent on/off CLI flags")]
pub struct Style {
    pub look: Look,
    pub tint: Tint,
    /// How strongly the unlit dots and segments show, 0..=1.
    pub unlit: f32,
    /// Glow strength, 0..=1.
    pub glow: f32,
    /// Brightness of the lit display, 0..=1.
    pub brightness: f32,
    /// The grid mesh and filament wires in front of the phosphor.
    pub grid: bool,
    /// The dark glass window behind the display.
    pub panel: bool,
    /// Status indicators under the digits.
    pub icons: bool,
    /// Their icons from a Nerd Font, else plain Unicode symbols.
    pub nerd: bool,
    /// The colon lit only every other second.
    pub blink: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            look: Look::Matrix,
            tint: Tint::Phosphor,
            unlit: 0.3,
            glow: 0.6,
            brightness: 1.0,
            grid: true,
            panel: false,
            icons: true,
            nerd: true,
            blink: false,
        }
    }
}

/// Which status indicators are lit (`LABELS`, in order).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "one lamp each")]
pub struct Icons {
    pub play: bool,
    pub pause: bool,
    /// A sequence of several segments.
    pub seq: bool,
    /// The final seconds.
    pub alert: bool,
    pub end: bool,
    /// Attached as a viewer of another timer (`t- ctl attach`).
    pub remote: bool,
}

/// Each indicator's icon and name, in Unicode symbols one column wide that
/// terminals draw as text, not emoji, and that common monospace fonts
/// (`JetBrains` Mono, Noto Sans Mono) have themselves: `❚`, `↻`, `⇄` and `⚠`
/// were missing from one or the other (`icons_are_narrow`).
const LABELS: [&str; 6] = ["▶ PLAY", "‖ PAUSE", "» SEQ", "▲ ALERT", "■ END", "↔ REMOTE"];

/// The same with Nerd Font icons: Font Awesome's play, pause, repeat,
/// warning, stop and wifi, at code points Nerd Fonts v2 and v3 share.
const NERD_LABELS: [&str; 6] = [
    "\u{f04b} PLAY",
    "\u{f04c} PAUSE",
    "\u{f01e} SEQ",
    "\u{f071} ALERT",
    "\u{f04d} END",
    "\u{f1eb} REMOTE",
];

/// The indicators' labels, with Nerd Font icons or without.
fn labels(nerd: bool) -> [&'static str; 6] {
    if nerd { NERD_LABELS } else { LABELS }
}

/// A label as shown: whole, or `short`, only its icon.
fn shown(label: &str, short: bool) -> &str {
    if short {
        label.split(' ').next().unwrap_or(label)
    } else {
        label
    }
}

/// Columns `label` takes.
fn label_w(label: &str) -> usize {
    crate::term::str_width(label) as usize
}

impl Icons {
    fn lit(self) -> [bool; 6] {
        [self.play, self.pause, self.seq, self.alert, self.end, self.remote]
    }
}

const PHOSPHOR: Rgb = Rgb::hex("#3cf0c8");
/// What the brightest phosphor looks like: nearly white.
const HOT: Rgb = Rgb::hex("#dcfff6");
/// Metal (mesh, filaments) and the glass window.
const FILAMENT: Rgb = Rgb::hex("#8a6a5c");
const PANEL: Rgb = Rgb::hex("#0a1316");
const RIM: Rgb = Rgb::hex("#16242a");

/// A character's box, in dot pitches: 5x7 dots, and a dot's gap around it.
const GLYPH_W: usize = 5;
const BOX_H: usize = 8;
/// A matrix dot's size, of its pitch.
const DOT: f32 = 0.72;
/// Segment thickness, and the gap where segments meet.
const SEG7_T: f32 = 0.72;
const SEG16_T: f32 = 0.62;
const SEG_GAP: f32 = 0.14;
/// Horizontal width of the 16-segment diagonals.
const DIAG_W: f32 = 0.55;
/// The glow's blur, in dot pitches.
const GLOW_SIGMA: f32 = 0.5;
/// Where the filament wires run, in dot pitches down the box: between dot
/// rows, so they don't cut dots in half.
const FILAMENTS: [f32; 2] = [2.5, 5.5];
/// How much a mesh wire darkens the lit phosphor behind it (twice that the unlit).
const MESH_SHADE: f32 = 0.14;
/// Filaments from this many pixels a pitch: a wire is a whole pixel, which
/// at fewer is a heavy line across the display.
const MIN_FILAMENT_S: usize = 5;
/// Pixels per dot pitch: below this, braille. Segments blur at 2.
const MIN_S: usize = 2;
const MIN_SEGMENT_S: usize = 3;
/// Up to this many pixels a pitch (and in braille), a 7-segment digit's
/// side bars meet in the middle with flat ends: two pointed ends left a dark
/// notch across a `0` there.
const JOINED_SEG7_S: usize = 4;
/// The seam between those flat ends, in pixels: a dimmer row, never a gap.
const JOIN_SEAM: f32 = 0.5;
/// Supersampling per pixel side, for smooth edges.
const SS: usize = 4;
/// Columns between indicators, at least and at most.
const ICON_GAP: (usize, usize) = (2, 8);

/// One character position of the display.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Face {
    /// Dot-matrix rows, the leftmost dot in bit 4.
    Matrix([u8; 7]),
    /// 16-segment mask (`SEG16` bit order).
    Seg16(u16),
    /// 7-segment mask, `a` in bit 0 to `g` in bit 6.
    Seg7(u8),
    /// The clock's colon: two dots in a narrow position of its own.
    Colon,
    /// A decimal point, likewise.
    Point,
}

impl Face {
    /// Width in dot pitches.
    fn width(self) -> usize {
        match self {
            Face::Colon | Face::Point => 1,
            _ => GLYPH_W,
        }
    }

    fn of(c: char, look: Look) -> Face {
        match c {
            ':' => Face::Colon,
            '.' => Face::Point,
            _ => match look {
                Look::Matrix => Face::Matrix(matrix(c).unwrap_or_default()),
                Look::Segment => Face::Seg16(seg16(c).unwrap_or(0)),
                Look::Mixed => match c.to_digit(10) {
                    Some(d) => Face::Seg7(SEG7[d as usize]),
                    None => Face::Matrix(matrix(c).unwrap_or_default()),
                },
            },
        }
    }
}

/// 5x7 dot-matrix glyphs for printable ASCII (after the HD44780's).
#[rustfmt::skip]
fn matrix_rows(c: char) -> Option<[&'static str; 7]> {
    Some(match c {
        ' ' => [".....", ".....", ".....", ".....", ".....", ".....", "....."],
        '!' => ["..#..", "..#..", "..#..", "..#..", "..#..", ".....", "..#.."],
        '"' => [".#.#.", ".#.#.", ".#.#.", ".....", ".....", ".....", "....."],
        '#' => [".#.#.", ".#.#.", "#####", ".#.#.", "#####", ".#.#.", ".#.#."],
        '$' => ["..#..", ".####", "#.#..", ".###.", "..#.#", "####.", "..#.."],
        '%' => ["##...", "##..#", "...#.", "..#..", ".#...", "#..##", "...##"],
        '&' => [".##..", "#..#.", "#.#..", ".#...", "#.#.#", "#..#.", ".##.#"],
        '\'' => [".##..", "..#..", ".#...", ".....", ".....", ".....", "....."],
        '(' => ["...#.", "..#..", ".#...", ".#...", ".#...", "..#..", "...#."],
        ')' => [".#...", "..#..", "...#.", "...#.", "...#.", "..#..", ".#..."],
        '*' => [".....", "..#..", "#.#.#", ".###.", "#.#.#", "..#..", "....."],
        '+' => [".....", "..#..", "..#..", "#####", "..#..", "..#..", "....."],
        ',' => [".....", ".....", ".....", ".....", ".##..", "..#..", ".#..."],
        '-' => [".....", ".....", ".....", "#####", ".....", ".....", "....."],
        '/' => [".....", "....#", "...#.", "..#..", ".#...", "#....", "....."],
        '0' => [".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###."],
        '1' => ["..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."],
        '2' => [".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####"],
        '3' => ["#####", "...#.", "..#..", "...#.", "....#", "#...#", ".###."],
        '4' => ["...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."],
        '5' => ["#####", "#....", "####.", "....#", "....#", "#...#", ".###."],
        '6' => ["..##.", ".#...", "#....", "####.", "#...#", "#...#", ".###."],
        '7' => ["#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."],
        '8' => [".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."],
        '9' => [".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##.."],
        ';' => [".....", ".##..", ".##..", ".....", ".##..", "..#..", ".#..."],
        '<' => ["...#.", "..#..", ".#...", "#....", ".#...", "..#..", "...#."],
        '=' => [".....", ".....", "#####", ".....", "#####", ".....", "....."],
        '>' => [".#...", "..#..", "...#.", "....#", "...#.", "..#..", ".#..."],
        '?' => [".###.", "#...#", "....#", "...#.", "..#..", ".....", "..#.."],
        '@' => [".###.", "#...#", "....#", ".##.#", "#.#.#", "#.#.#", ".###."],
        'A' => [".###.", "#...#", "#...#", "#...#", "#####", "#...#", "#...#"],
        'B' => ["####.", "#...#", "#...#", "####.", "#...#", "#...#", "####."],
        'C' => [".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."],
        'D' => ["###..", "#..#.", "#...#", "#...#", "#...#", "#..#.", "###.."],
        'E' => ["#####", "#....", "#....", "####.", "#....", "#....", "#####"],
        'F' => ["#####", "#....", "#....", "####.", "#....", "#....", "#...."],
        'G' => [".###.", "#...#", "#....", "#.###", "#...#", "#...#", ".####"],
        'H' => ["#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
        'I' => [".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."],
        'J' => ["..###", "...#.", "...#.", "...#.", "...#.", "#..#.", ".##.."],
        'K' => ["#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#"],
        'L' => ["#....", "#....", "#....", "#....", "#....", "#....", "#####"],
        'M' => ["#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#"],
        'N' => ["#...#", "#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#"],
        'O' => [".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        'P' => ["####.", "#...#", "#...#", "####.", "#....", "#....", "#...."],
        'Q' => [".###.", "#...#", "#...#", "#...#", "#.#.#", "#..#.", ".##.#"],
        'R' => ["####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#"],
        'S' => [".####", "#....", "#....", ".###.", "....#", "....#", "####."],
        'T' => ["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        'U' => ["#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        'V' => ["#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#.."],
        'W' => ["#...#", "#...#", "#...#", "#.#.#", "#.#.#", "#.#.#", ".#.#."],
        'X' => ["#...#", "#...#", ".#.#.", "..#..", ".#.#.", "#...#", "#...#"],
        'Y' => ["#...#", "#...#", "#...#", ".#.#.", "..#..", "..#..", "..#.."],
        'Z' => ["#####", "....#", "...#.", "..#..", ".#...", "#....", "#####"],
        '[' => [".###.", ".#...", ".#...", ".#...", ".#...", ".#...", ".###."],
        '\\' => [".....", "#....", ".#...", "..#..", "...#.", "....#", "....."],
        ']' => [".###.", "...#.", "...#.", "...#.", "...#.", "...#.", ".###."],
        '^' => ["..#..", ".#.#.", "#...#", ".....", ".....", ".....", "....."],
        '_' => [".....", ".....", ".....", ".....", ".....", ".....", "#####"],
        '`' => [".#...", "..#..", "...#.", ".....", ".....", ".....", "....."],
        'a' => [".....", ".....", ".###.", "....#", ".####", "#...#", ".####"],
        'b' => ["#....", "#....", "#.##.", "##..#", "#...#", "#...#", "####."],
        'c' => [".....", ".....", ".###.", "#....", "#....", "#...#", ".###."],
        'd' => ["....#", "....#", ".##.#", "#..##", "#...#", "#...#", ".####"],
        'e' => [".....", ".....", ".###.", "#...#", "#####", "#....", ".###."],
        'f' => ["..##.", ".#..#", ".#...", "###..", ".#...", ".#...", ".#..."],
        'g' => [".....", ".####", "#...#", "#...#", ".####", "....#", ".###."],
        'h' => ["#....", "#....", "#.##.", "##..#", "#...#", "#...#", "#...#"],
        'i' => ["..#..", ".....", ".##..", "..#..", "..#..", "..#..", ".###."],
        'j' => ["...#.", ".....", "..##.", "...#.", "...#.", "#..#.", ".##.."],
        'k' => ["#....", "#....", "#..#.", "#.#..", "##...", "#.#..", "#..#."],
        'l' => [".##..", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."],
        'm' => [".....", ".....", "##.#.", "#.#.#", "#.#.#", "#...#", "#...#"],
        'n' => [".....", ".....", "#.##.", "##..#", "#...#", "#...#", "#...#"],
        'o' => [".....", ".....", ".###.", "#...#", "#...#", "#...#", ".###."],
        'p' => [".....", ".....", "####.", "#...#", "####.", "#....", "#...."],
        'q' => [".....", ".....", ".##.#", "#..##", ".####", "....#", "....#"],
        'r' => [".....", ".....", "#.##.", "##..#", "#....", "#....", "#...."],
        's' => [".....", ".....", ".###.", "#....", ".###.", "....#", "####."],
        't' => [".#...", ".#...", "###..", ".#...", ".#...", ".#..#", "..##."],
        'u' => [".....", ".....", "#...#", "#...#", "#...#", "#..##", ".##.#"],
        'v' => [".....", ".....", "#...#", "#...#", "#...#", ".#.#.", "..#.."],
        'w' => [".....", ".....", "#...#", "#...#", "#.#.#", "#.#.#", ".#.#."],
        'x' => [".....", ".....", "#...#", ".#.#.", "..#..", ".#.#.", "#...#"],
        'y' => [".....", ".....", "#...#", "#...#", ".####", "....#", ".###."],
        'z' => [".....", ".....", "#####", "...#.", "..#..", ".#...", "#####"],
        '{' => ["...#.", "..#..", "..#..", ".#...", "..#..", "..#..", "...#."],
        '|' => ["..#..", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        '}' => [".#...", "..#..", "..#..", "...#.", "..#..", "..#..", ".#..."],
        '~' => [".....", ".....", ".#...", "#.#.#", "...#.", ".....", "....."],
        '°' => [".##..", "#..#.", "#..#.", ".##..", ".....", ".....", "....."],
        _ => return None,
    })
}

fn matrix(c: char) -> Option<[u8; 7]> {
    matrix_rows(c).map(|rows| rows.map(|r| r.bytes().fold(0, |a, b| a << 1 | u8::from(b == b'#'))))
}

/// The 16 segments: top and bottom bars in halves (`a1 a2`, `d1 d2`, left
/// to right), the sides (`b c` right, `e f` left, upper and lower), the
/// middle bar in halves (`g1 g2`), the center verticals (`i` upper, `l`
/// lower) and the diagonals (`h j` upper left and right, `k m` lower).
const SEG16: [&str; 16] = [
    "a1", "a2", "b", "c", "d1", "d2", "e", "f", "g1", "g2", "h", "i", "j", "k", "l", "m",
];

/// The segments lit for `c`, letters in capitals (a 16-segment display has no others).
#[rustfmt::skip]
fn seg16(c: char) -> Option<u16> {
    let names = match c.to_ascii_uppercase() {
        ' ' => return Some(0),
        '0' => "a1 a2 b c d1 d2 e f j k",
        '1' => "b c j",
        '2' => "a1 a2 b g1 g2 e d1 d2",
        '3' => "a1 a2 b c d1 d2 g2",
        '4' => "f g1 g2 b c",
        '5' | 'S' => "a1 a2 f g1 g2 c d1 d2",
        '6' => "a1 a2 f e d1 d2 c g1 g2",
        '7' => "a1 a2 b c",
        '8' => "a1 a2 b c d1 d2 e f g1 g2",
        '9' => "a1 a2 b c d1 d2 f g1 g2",
        'A' => "a1 a2 b c e f g1 g2",
        'B' => "a1 a2 b c d1 d2 i l g2",
        'C' => "a1 a2 f e d1 d2",
        'D' => "a1 a2 b c d1 d2 i l",
        'E' => "a1 a2 d1 d2 e f g1",
        'F' => "a1 a2 e f g1",
        'G' => "a1 a2 f e d1 d2 c g2",
        'H' => "f e b c g1 g2",
        'I' => "a1 a2 i l d1 d2",
        'J' => "b c d1 d2 e",
        'K' => "f e g1 j m",
        'L' => "f e d1 d2",
        'M' => "f e b c h j",
        'N' => "f e b c h m",
        'O' => "a1 a2 b c d1 d2 e f",
        'P' => "a1 a2 b f e g1 g2",
        'Q' => "a1 a2 b c d1 d2 e f m",
        'R' => "a1 a2 b f e g1 g2 m",
        'T' => "a1 a2 i l",
        'U' => "f e d1 d2 c b",
        'V' => "f e k j",
        'W' => "f e b c k m",
        'X' => "h j k m",
        'Y' => "h j l",
        'Z' => "a1 a2 j k d1 d2",
        '-' => "g1 g2",
        '+' => "g1 g2 i l",
        '*' => "g1 g2 h i j k l m",
        '/' => "j k",
        '\\' => "h m",
        '_' => "d1 d2",
        '=' => "g1 g2 d1 d2",
        '\'' | '`' => "i",
        '"' => "f i",
        '(' | '<' => "j m",
        ')' | '>' => "h k",
        '[' => "a1 d1 e f",
        ']' => "a2 d2 b c",
        '!' | '|' => "i l",
        '?' => "a1 a2 b g2 l",
        '%' => "a1 f g1 i j k l g2 c d2",
        '$' => "a1 a2 f g1 g2 c d1 d2 i l",
        '&' => "a1 h i g1 e d1 d2 m",
        '#' => "b c g1 g2 i l d1 d2",
        '@' => "a1 a2 b e f d1 d2 i g2",
        '^' => "k m",
        ',' | ';' => "k",
        '°' => "a1 f g1 i",
        _ => return None,
    };
    Some(
        names
            .split(' ')
            .filter_map(|n| SEG16.iter().position(|s| *s == n))
            .fold(0, |m, k| m | 1 << k),
    )
}

/// 7-segment digits.
const SEG7: [u8; 10] = [0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x07, 0x7F, 0x6F];

type Pt = (f32, f32);

/// A dot (a rounded square of `DOT`, at its center) or a convex polygon,
/// in dot pitches from the character's top left.
enum Form {
    Dot(Pt),
    Poly(Vec<Pt>),
}

struct Shape {
    form: Form,
    lit: bool,
}

/// A horizontal bar from `x0` to `x1` with pointed ends, and a vertical one.
fn hbar(x0: f32, x1: f32, y: f32, t: f32) -> Vec<Pt> {
    let h = t / 2.0;
    vec![
        (x0, y),
        (x0 + h, y - h),
        (x1 - h, y - h),
        (x1, y),
        (x1 - h, y + h),
        (x0 + h, y + h),
    ]
}

fn vbar(x: f32, y0: f32, y1: f32, t: f32) -> Vec<Pt> {
    let h = t / 2.0;
    vec![
        (x, y0),
        (x + h, y0 + h),
        (x + h, y1 - h),
        (x, y1),
        (x - h, y1 - h),
        (x - h, y0 + h),
    ]
}

/// A diagonal from (`x0`, `y0`) down to (`x1`, `y1`), `DIAG_W` across.
fn diag(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Pt> {
    let w = DIAG_W;
    if x1 > x0 {
        vec![(x0, y0), (x0 + w, y0), (x1, y1), (x1 - w, y1)]
    } else {
        vec![(x0 - w, y0), (x0, y0), (x1 + w, y1), (x1, y1)]
    }
}

/// The 16 segments, in `SEG16` order, every bar on `grid` alike (`on_grid`).
fn seg16_polys(grid: Grid) -> Vec<Vec<Pt>> {
    let (t, g) = (SEG16_T, SEG_GAP);
    let center = on_grid(t, grid);
    let (xl, xc, xr) = (
        center(t / 2.0),
        center(GLYPH_W as f32 / 2.0),
        center(GLYPH_W as f32 - t / 2.0),
    );
    let (yt, ym, yb) = (center(t / 2.0), center(3.5), center(7.0 - t / 2.0));
    // The open areas the diagonals cross.
    let (lx, rx) = (
        (xl + t / 2.0 + g, xc - t / 2.0 - g),
        (xc + t / 2.0 + g, xr - t / 2.0 - g),
    );
    let (uy, ly) = (
        (yt + t / 2.0 + g, ym - t / 2.0 - g),
        (ym + t / 2.0 + g, yb - t / 2.0 - g),
    );
    vec![
        hbar(xl + g, xc - g, yt, t),
        hbar(xc + g, xr - g, yt, t),
        vbar(xr, yt + g, ym - g, t),
        vbar(xr, ym + g, yb - g, t),
        hbar(xl + g, xc - g, yb, t),
        hbar(xc + g, xr - g, yb, t),
        vbar(xl, ym + g, yb - g, t),
        vbar(xl, yt + g, ym - g, t),
        hbar(xl + g, xc - g, ym, t),
        hbar(xc + g, xr - g, ym, t),
        diag(lx.0, uy.0, lx.1, uy.1),
        vbar(xc, yt + g, ym - g, t),
        diag(rx.1, uy.0, rx.0, uy.1),
        diag(lx.1, ly.0, lx.0, ly.1),
        vbar(xc, ym + g, yb - g, t),
        diag(rx.0, ly.0, rx.1, ly.1),
    ]
}

/// What segment bars are placed on: half-block pixels or braille dots, so
/// many a pitch.
#[derive(Clone, Copy)]
enum Grid {
    Pixels(usize),
    Dots(usize),
}

/// Where bars `t` pitches thick go on `grid`: each moved by under a pixel
/// (or dot) so its center is on an edge, or on a middle, the same for all
/// of them, so every bar is as thick as the others.
///
/// In pixels each bar then lights its rows (or columns) alike, its soft
/// edge the same on both sides, so the glow is even around all of them;
/// otherwise one bar ended exactly on a pixel (crisp there) where another
/// straddled two rows (both half lit). Of the two, the one with a full row
/// whose soft edges come nearest half lit.
///
/// A braille dot is lit or not (lit where a bar covers its center): of the
/// two, the one that lights a number of dots across nearest the bar's
/// thickness, at least one. Unplaced, at 2 dots a pitch a middle bar lit 2
/// rows next to 1-row bars.
fn on_grid(t: f32, grid: Grid) -> impl Fn(f32) -> f32 {
    let (n, shift, off) = match grid {
        Grid::Pixels(s) => {
            // The soft edge and the full rows: centered on an edge, or a middle.
            let w = t * s as f32;
            let edge = ((w / 2.0).fract(), 2.0 * (w / 2.0).floor());
            let middle = (((w - 1.0) / 2.0).fract(), 1.0 + 2.0 * ((w - 1.0) / 2.0).floor());
            let score = |(soft, full): (f32, f32)| {
                if full < 1.0 { f32::MAX } else { (soft - 0.5).abs() }
            };
            (s, 0.5, if score(middle) < score(edge) { 0.5 } else { 0.0 })
        }
        Grid::Dots(b) => {
            // Dots lit across: centered on a dot, or between two.
            let w = t * b as f32;
            let (middle, edge) = (1.0 + 2.0 * (w / 2.0).floor(), 2.0 * (w / 2.0 + 0.5).floor());
            let on_edge = edge >= 1.0 && (edge - w).abs() < (middle - w).abs();
            (b, 0.0, if on_edge { 0.0 } else { 0.5 })
        }
    };
    let nf = n as f32;
    move |v: f32| (((v + shift) * nf - off).round() + off) / nf - shift
}

/// The 7 segments, `a` to `g`; with `joined`, the side bars end flat in the
/// middle and meet there. Every bar on `grid` alike (`on_grid`). Their
/// centerlines fall on the middle of dots 0, 3 and 6 down and 0 and 4
/// across, so in braille a dot to a pitch they come out as a dot-matrix
/// 7-segment digit.
fn seg7_polys(joined: bool, grid: Grid) -> Vec<Vec<Pt>> {
    let (t, g) = (SEG7_T, SEG_GAP);
    let center = on_grid(t, grid);
    let (xl, xr) = (center(t / 2.0), center(GLYPH_W as f32 - t / 2.0));
    let (yt, ym, yb) = (center(t / 2.0), center(3.5), center(7.0 - t / 2.0));
    let small = match grid {
        Grid::Pixels(s) if s <= JOINED_SEG7_S => Some(s),
        _ => None,
    };
    // Where the joined side bars meet: the lower one starts on a pixel edge,
    // the upper one ends `JOIN_SEAM` before it, so the seam dims one row
    // (a pixel shows the most any one shape covers of it, not their sum).
    // In braille they touch.
    let (upper_end, lower_start) = small.map_or((ym, ym), |s| {
        let sf = s as f32;
        let edge = ((ym + 0.5) * sf).ceil();
        ((edge - JOIN_SEAM) / sf - 0.5, edge / sf - 0.5)
    });
    let side = |x: f32, upper: bool| {
        if !joined {
            return if upper {
                vbar(x, yt + g, ym - g, t)
            } else {
                vbar(x, ym + g, yb - g, t)
            };
        }
        let h = t / 2.0;
        if upper {
            vec![
                (x, yt + g),
                (x + h, yt + g + h),
                (x + h, upper_end),
                (x - h, upper_end),
                (x - h, yt + g + h),
            ]
        } else {
            vec![
                (x - h, lower_start),
                (x + h, lower_start),
                (x + h, yb - g - h),
                (x, yb - g),
                (x - h, yb - g - h),
            ]
        }
    };
    vec![
        hbar(xl + g, xr - g, yt, t),
        side(xr, true),
        side(xr, false),
        hbar(xl + g, xr - g, yb, t),
        side(xl, false),
        side(xl, true),
        hbar(xl + g, xr - g, ym, t),
    ]
}

/// The shapes of `face`; `joined` and `grid` as `seg7_polys` takes them.
fn shapes(face: Face, joined: bool, grid: Grid) -> Vec<Shape> {
    let polys = |polys: Vec<Vec<Pt>>, mask: u16| {
        polys
            .into_iter()
            .enumerate()
            .map(|(k, p)| Shape {
                form: Form::Poly(p),
                lit: mask >> k & 1 == 1,
            })
            .collect()
    };
    let dot = |x: f32, y: f32| Shape {
        form: Form::Dot((x, y)),
        lit: true,
    };
    match face {
        Face::Matrix(rows) => (0..35)
            .map(|k| {
                let (i, j) = (k % GLYPH_W, k / GLYPH_W);
                Shape {
                    form: Form::Dot((i as f32 + 0.5, j as f32 + 0.5)),
                    lit: rows[j] >> (GLYPH_W - 1 - i) & 1 == 1,
                }
            })
            .collect(),
        Face::Seg16(m) => polys(seg16_polys(grid), m),
        Face::Seg7(m) => polys(seg7_polys(joined, grid), u16::from(m)),
        Face::Colon => vec![dot(0.5, 2.5), dot(0.5, 4.5)],
        Face::Point => vec![dot(0.5, 6.5)],
    }
}

/// Whether `p` is inside the convex polygon `poly` (either winding).
fn inside(p: Pt, poly: &[Pt]) -> bool {
    let (mut pos, mut neg) = (false, false);
    for (k, &a) in poly.iter().enumerate() {
        let b = poly[(k + 1) % poly.len()];
        let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        pos |= cross > 0.0;
        neg |= cross < 0.0;
    }
    !(pos && neg)
}

fn contains(form: &Form, p: Pt) -> bool {
    match form {
        Form::Dot((x, y)) => (p.0 - x).abs() <= DOT / 2.0 && (p.1 - y).abs() <= DOT / 2.0,
        Form::Poly(poly) => inside(p, poly),
    }
}

/// How a layout is drawn: half blocks at `s` pixels a dot pitch, or braille
/// at `b` braille dots a pitch.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Mode {
    Half(usize),
    Braille(usize),
}

/// A character rasterized: its box (with half a pitch around it in half
/// blocks; the gap right and below in braille) in pixels or braille dots.
struct Slot {
    w: usize,
    h: usize,
    /// How much of each pixel lit shapes cover, and all shapes (unlit included).
    lit: Vec<f32>,
    ghost: Vec<f32>,
    /// The grid mesh over the character, 0 or 1.
    mesh: Vec<f32>,
    /// The glow: `lit` blurred, over the box plus `m` pixels all around.
    glow: Vec<f32>,
    m: usize,
}

/// Pixels the glow spreads at `s` pixels a pitch.
fn glow_margin(s: usize) -> usize {
    (3.0 * GLOW_SIGMA * s as f32).ceil() as usize
}

/// Distance between mesh wires at `s` pixels a pitch: at least 3 pixels,
/// a divisor of `s` if there is one so every dot gets the same pattern;
/// `None` when the dots are too small for a mesh to show.
fn mesh_pitch(s: usize) -> Option<usize> {
    (s >= 6).then(|| (3..=s / 2).find(|&p| s.is_multiple_of(p)).unwrap_or(s / 2))
}

/// How much of a `d`-pixel dot with corner radius `r` covers its pixel (`x`, `y`).
fn dot_cover(x: usize, y: usize, d: usize, r: f32) -> f32 {
    if r == 0.0 {
        return 1.0;
    }
    let d = d as f32;
    let mut n = 0;
    for k in 0..SS * SS {
        let px = x as f32 + ((k % SS) as f32 + 0.5) / SS as f32;
        let py = y as f32 + ((k / SS) as f32 + 0.5) / SS as f32;
        let (qx, qy) = (px - px.clamp(r, d - r), py - py.clamp(r, d - r));
        n += usize::from(qx * qx + qy * qy <= r * r);
    }
    n as f32 / (SS * SS) as f32
}

fn raster_half(face: Face, s: usize) -> Slot {
    let wu = face.width();
    let (w, h, sf) = ((wu + 1) * s, BOX_H * s, s as f32);
    let (mut lit, mut ghost) = (vec![0.0; w * h], vec![0.0; w * h]);
    let small = s <= JOINED_SEG7_S;
    for shape in shapes(face, small, Grid::Pixels(s)) {
        let mut cover = |x: usize, y: usize, c: f32| {
            if x < w && y < h && c > 0.0 {
                let p = y * w + x;
                ghost[p] = f32::max(ghost[p], c);
                if shape.lit {
                    lit[p] = f32::max(lit[p], c);
                }
            }
        };
        match &shape.form {
            Form::Dot((cx, cy)) => {
                // On whole pixels, so every dot looks the same.
                let d = (DOT * sf).round().max(1.0) as usize;
                let x0 = ((cx + 0.5) * sf - d as f32 / 2.0).round() as usize;
                let y0 = ((cy + 0.5) * sf - d as f32 / 2.0).round() as usize;
                let r = if d >= 4 { d as f32 * 0.3 } else { 0.0 };
                for (y, x) in (0..d).flat_map(|y| (0..d).map(move |x| (y, x))) {
                    cover(x0 + x, y0 + y, dot_cover(x, y, d, r));
                }
            }
            Form::Poly(poly) => {
                let poly: Vec<Pt> = poly.iter().map(|&(x, y)| ((x + 0.5) * sf, (y + 0.5) * sf)).collect();
                let (x0, x1) = poly
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
                let (y0, y1) = poly
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
                for y in y0.floor() as usize..=(y1.ceil() as usize).min(h) {
                    for x in x0.floor() as usize..=(x1.ceil() as usize).min(w) {
                        let n = (0..SS * SS)
                            .filter(|k| {
                                let p = (
                                    x as f32 + ((k % SS) as f32 + 0.5) / SS as f32,
                                    y as f32 + ((k / SS) as f32 + 0.5) / SS as f32,
                                );
                                inside(p, &poly)
                            })
                            .count();
                        cover(x, y, n as f32 / (SS * SS) as f32);
                    }
                }
            }
        }
    }
    // At a pixel a dot (titles) the unlit dots touch: a box, not dots.
    if s < MIN_S {
        ghost.fill(0.0);
    }
    // The grid electrode covers the character, half a pitch in from its box.
    let mut mesh = vec![0.0; w * h];
    if let Some(pitch) = mesh_pitch(s) {
        let (x0, y0) = (s / 2, s / 2);
        for y in y0..y0 + 7 * s {
            for x in x0..x0 + wu * s {
                if x % pitch == 0 || y % pitch == 0 {
                    mesh[y * w + x] = 1.0;
                }
            }
        }
    }
    let m = glow_margin(s);
    let (gw, gh) = (w + 2 * m, h + 2 * m);
    let mut padded = vec![[0.0]; gw * gh];
    for (p, &v) in lit.iter().enumerate() {
        padded[(p / w + m) * gw + p % w + m] = [v];
    }
    let glow = blur(&padded, gw, gh, GLOW_SIGMA * sf)
        .into_iter()
        .map(|[v]| v)
        .collect();
    Slot {
        w,
        h,
        lit,
        ghost,
        mesh,
        glow,
        m,
    }
}

/// In braille: a dot lit wherever a lit shape covers its center.
fn raster_braille(face: Face, b: usize) -> Slot {
    let (w, h) = ((face.width() + 1) * b, BOX_H * b);
    let shapes = shapes(face, true, Grid::Dots(b));
    let lit = (0..w * h)
        .map(|p| {
            let at = (((p % w) as f32 + 0.5) / b as f32, ((p / w) as f32 + 0.5) / b as f32);
            f32::from(u8::from(shapes.iter().any(|s| s.lit && contains(&s.form, at))))
        })
        .collect();
    Slot {
        w,
        h,
        lit,
        ghost: vec![],
        mesh: vec![],
        glow: vec![],
        m: 0,
    }
}

thread_local! {
    static SLOTS: RefCell<HashMap<(Face, Mode), Rc<Slot>>> = RefCell::new(HashMap::new());
}

/// `face` rasterized for `mode`, from the cache.
fn slot(face: Face, mode: Mode) -> Rc<Slot> {
    SLOTS.with_borrow_mut(|cache| {
        if cache.len() > 512 {
            cache.clear();
        }
        cache
            .entry((face, mode))
            .or_insert_with(|| {
                Rc::new(match mode {
                    Mode::Half(s) => raster_half(face, s),
                    Mode::Braille(b) => raster_braille(face, b),
                })
            })
            .clone()
    })
}

/// The characters of a layout, side by side: in half blocks a layer per
/// pixel (`w` x `h`), in braille the pattern of each cell.
struct Area {
    w: usize,
    lit: Vec<f32>,
    /// Lit separators (the colon), apart so they can blink.
    sep: Vec<f32>,
    ghost: Vec<f32>,
    mesh: Vec<f32>,
    glow: Vec<f32>,
    sep_glow: Vec<f32>,
    /// Filament wire coverage of each pixel row.
    fil: Vec<f32>,
    /// Braille: each cell's dots and whether they belong to a separator.
    cells: Vec<(u8, bool)>,
    /// The character each cell (of the area, by rows) is part of.
    owners: Vec<usize>,
}

/// The display for a clock face or title, part of its `Glyphs`.
#[derive(Clone)]
pub struct Layout {
    /// Columns and rows before it in the canvas (set when stacked).
    pub dx: usize,
    pub dy: usize,
    pub w: usize,
    pub h: usize,
    pub style: Style,
    mode: Mode,
    /// Where the characters are, in cells.
    ax: usize,
    ay: usize,
    aw: usize,
    ah: usize,
    area: Rc<Area>,
    /// The indicators' row, and each one's column.
    icons: Option<(usize, [usize; 6], bool)>,
}

impl Layout {
    /// True if both are half blocks or both braille: side by side, pixels of
    /// two sizes look wrong.
    pub fn same_pixels(&self, other: &Layout) -> bool {
        matches!(self.mode, Mode::Half(_)) == matches!(other.mode, Mode::Half(_))
    }
}

/// The sizes of a layout (`build` without the drawing).
struct Geometry {
    w: usize,
    h: usize,
    ax: usize,
    ay: usize,
    aw: usize,
    ah: usize,
    /// Pixel (or braille dot) margin around the characters.
    m: usize,
    icons: Option<(usize, [usize; 6], bool)>,
}

/// A line of characters: the index of its first in the whole text, and its faces.
type Row = (usize, Vec<Face>);

/// Width of `row` in dot pitches.
fn units(row: &[Face]) -> usize {
    row.iter().map(|f| f.width() + 1).sum()
}

/// Dot pitches to pixels (or braille dots).
fn scale(mode: Mode) -> usize {
    match mode {
        Mode::Half(s) => s,
        Mode::Braille(b) => b,
    }
}

fn geometry(rows: &[Row], mode: Mode, style: Style) -> Geometry {
    let units = rows.iter().map(|(_, r)| units(r)).max().unwrap_or(0);
    let n = rows.len();
    let (aw, ah, m) = match mode {
        Mode::Half(s) => {
            let m = glow_margin(s);
            (units * s + 2 * m, (n * BOX_H * s + 2 * m).div_ceil(2), m)
        }
        Mode::Braille(b) => (units * b / 2, n * BOX_H * b / 4, 0),
    };
    // Half blocks have the glow's margin all around, inside the panel. A
    // braille display has none (only its gap right and below): the panel
    // gets padding so nothing touches its rim, and the indicators a row of
    // their own under the dots, inset a column more.
    let braille = matches!(mode, Mode::Braille(_));
    let (px, pt) = if braille && style.panel { (2, 1) } else { (0, 0) };
    let inset = usize::from(braille && style.panel);
    let gap_above = usize::from(braille);
    let (ax, ay) = (px, pt);
    let span = (aw - 2 * m).saturating_sub(2 * inset);
    // With their names if they fit, else only the icons.
    let gaps = ICON_GAP.0 * (LABELS.len() - 1);
    let fits = |short: bool| {
        let total: usize = labels(style.nerd).iter().map(|l| label_w(shown(l, short))).sum();
        total + gaps <= span
    };
    let short = !fits(false);
    let icons = (style.icons && fits(short)).then(|| {
        let names = labels(style.nerd).map(|l| shown(l, short));
        let labels: usize = names.iter().map(|l| label_w(l)).sum();
        let gap = ((span - labels) / (LABELS.len() - 1)).min(ICON_GAP.1);
        let total = labels + gap * (LABELS.len() - 1);
        let mut x = ax + (aw - total) / 2;
        let at = names.map(|l| {
            let here = x;
            x += label_w(l) + gap;
            here
        });
        (ay + ah + gap_above, at, short)
    });
    // Below: the indicators, and a row of panel under them or under braille.
    let pb = usize::from(style.panel && (icons.is_some() || braille));
    let below = icons.map_or(0, |_| 1 + gap_above) + pb;
    Geometry {
        w: aw + 2 * px,
        h: pt + ah + below,
        ax,
        ay,
        aw,
        ah,
        m,
        icons,
    }
}

/// Braille dot bits, by column and row in a cell.
const BRAILLE: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// The characters side by side, a line under another, each from the left
/// (a single line is as wide as the area); and the character each cell
/// shows, and whether it's a separator's. A shorter line is filled out with
/// `blank` positions on the right, as far as whole ones go: a real display
/// has them all, unlit.
fn assemble(rows: &[Row], mode: Mode, g: &Geometry, blank: Face) -> (Area, Vec<usize>, Vec<bool>) {
    let mut owners = vec![NO_OWNER; g.aw * g.ah];
    let mut seps = vec![false; g.aw * g.ah];
    let (pw, ph, cw, ch) = match mode {
        Mode::Half(_) => (g.aw, 2 * g.ah, 1, 2),
        Mode::Braille(_) => (g.aw * 2, g.ah * 4, 2, 4),
    };
    let zero = || vec![0.0; pw * ph];
    let mut area = Area {
        w: pw,
        lit: zero(),
        sep: zero(),
        ghost: zero(),
        mesh: zero(),
        glow: zero(),
        sep_glow: zero(),
        fil: vec![0.0; ph],
        cells: vec![],
        owners: vec![],
    };
    let k = scale(mode);
    let widest = rows.iter().map(|(_, r)| units(r)).max().unwrap_or(0);
    for (line, (first, faces)) in rows.iter().enumerate() {
        let spare = (widest - units(faces)) / (blank.width() + 1);
        let pad = |n: usize| std::iter::repeat_n((blank, None), n);
        let faces: Vec<(Face, Option<usize>)> = faces
            .iter()
            .enumerate()
            .map(|(n, &f)| (f, Some(first + n)))
            .chain(pad(spare))
            .collect();
        let mut x = g.m;
        let top = g.m + line * BOX_H * k;
        for &(face, owner) in &faces {
            let sl = slot(face, mode);
            let is_sep = face == Face::Colon;
            for y in 0..sl.h {
                for sx in 0..sl.w {
                    let (p, q) = ((y + top) * pw + x + sx, y * sl.w + sx);
                    if is_sep {
                        area.sep[p] = sl.lit[q];
                    } else {
                        area.lit[p] = sl.lit[q];
                    }
                    if let Mode::Half(_) = mode {
                        area.ghost[p] = sl.ghost[q];
                        area.mesh[p] = sl.mesh[q];
                    }
                }
            }
            // The glow spills over into the neighbors: added up.
            let (gw, gh) = (sl.w + 2 * sl.m, sl.h + 2 * sl.m);
            for y in (0..gh).filter(|_| !sl.glow.is_empty()) {
                for gx in 0..gw {
                    let (ax, ay) = (x + gx - sl.m, top + y - sl.m);
                    if ax < pw && ay < ph {
                        let v = sl.glow[y * gw + gx];
                        let to = if is_sep { &mut area.sep_glow } else { &mut area.glow };
                        to[ay * pw + ax] += v;
                    }
                }
            }
            for cy in top / ch..(top + sl.h).div_ceil(ch).min(g.ah) {
                for cx in x / cw..(x + sl.w) / cw {
                    owners[cy * g.aw + cx] = owner.unwrap_or(NO_OWNER);
                    seps[cy * g.aw + cx] = is_sep;
                }
            }
            x += sl.w;
        }
        if let Mode::Half(s) = mode
            && s >= MIN_FILAMENT_S
        {
            for f in FILAMENTS {
                area.fil[top + (f * s as f32) as usize] = 1.0;
            }
        }
    }
    if let Mode::Braille(_) = mode {
        let on = |p: usize| area.lit[p] + area.sep[p] >= 0.5;
        area.cells = (0..g.aw * g.ah)
            .map(|k| {
                let (cx, cy) = (k % g.aw, k / g.aw);
                let mut bits = 0;
                for (dx, col) in BRAILLE.iter().enumerate() {
                    for (dy, bit) in col.iter().enumerate() {
                        if on((cy * 4 + dy) * pw + cx * 2 + dx) {
                            bits |= bit;
                        }
                    }
                }
                (bits, seps[k])
            })
            .collect();
    }
    (area, owners, seps)
}

fn build(rows: &[Row], mode: Mode, style: Style) -> Glyphs {
    let g = geometry(rows, mode, style);
    let (mut area, owners, _) = assemble(rows, mode, &g, Face::of(' ', style.look));
    area.owners.clone_from(&owners);
    let pw = area.w;
    let on = |p: usize| area.lit[p] + area.sep[p] >= 0.5;
    let (w, h) = (g.w, g.h);
    let mut chars = vec![' '; w * h];
    let mut owner = vec![NO_OWNER; w * h];
    for cy in 0..g.ah {
        for cx in 0..g.aw {
            let ch = match mode {
                Mode::Half(_) => block(on(2 * cy * pw + cx), on((2 * cy + 1) * pw + cx)),
                Mode::Braille(_) => match area.cells[cy * g.aw + cx].0 {
                    0 => ' ',
                    bits => char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' '),
                },
            };
            let i = (g.ay + cy) * w + g.ax + cx;
            chars[i] = ch;
            owner[i] = owners[cy * g.aw + cx];
        }
    }
    Glyphs {
        w,
        h,
        chars,
        owner,
        nixie: None,
        nixie_title: None,
        vfd: Some(Layout {
            dx: 0,
            dy: 0,
            w,
            h,
            style,
            mode,
            ax: g.ax,
            ay: g.ay,
            aw: g.aw,
            ah: g.ah,
            area: Rc::new(area),
            icons: g.icons,
        }),
        vfd_title: None,
    }
}

/// True if `text` can go on the display (a character it has no glyph for
/// shows as an unlit position).
pub fn supports(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| !c.is_control())
}

/// The smallest braille scale that keeps the look readable: segments need
/// two braille dots a pitch.
fn min_braille(look: Look) -> usize {
    if look == Look::Segment { 2 } else { 1 }
}

/// The display for `text`, as large as fits (like the block font, a good
/// chunk of `max_w` x `max_h`), or `None` if even braille doesn't fit.
pub fn glyphs(text: &str, max_w: usize, max_h: usize, style: Style, wrap: bool) -> Option<Glyphs> {
    if !supports(text) {
        return None;
    }
    let faces = |line: &str| line.chars().map(|c| Face::of(c, style.look)).collect();
    // With `wrap` (a done-text), the best way to break it into 1, 2, 3 and 4 lines.
    let ways: Vec<Vec<Row>> = if wrap {
        wrappings(text, style.look)
    } else {
        vec![vec![(0, faces(text))]]
    };
    let min_s = if style.look == Look::Segment {
        MIN_SEGMENT_S
    } else {
        MIN_S
    };
    // Biggest first; each size with the indicators, then without them, so
    // they never cost the characters a size.
    let without = Style { icons: false, ..style };
    let sizes: Vec<(Mode, Style)> = (min_s..=(max_h / 4).max(min_s))
        .rev()
        .map(Mode::Half)
        .chain((min_braille(style.look)..=3).rev().map(Mode::Braille))
        .flat_map(|m| [(m, style), (m, without)])
        .collect();
    // Within `w_max` x `h_max`, the indicators' rows not counted (they're
    // under the characters, not what the room is for), and within the
    // window with them.
    let fits = |rows: &[Row], (m, st): (Mode, Style), w_max: usize, h_max: usize| {
        let (g, core) = (geometry(rows, m, st), geometry(rows, m, Style { icons: false, ..st }));
        g.w <= w_max && core.h <= h_max && g.h <= max_h
    };
    // The biggest characters over all ways to break the lines (fewer lines on
    // a tie), in tiers: half blocks in 4/5 x 3/5 of the room (several lines
    // may take 4/5 of the height: they're all there is), then half blocks
    // that fit at all, and only then braille, likewise. Braille loses the
    // glow, the unlit segments and the mesh: worth more than the margin.
    let half = |&(m, _): &(Mode, Style)| matches!(m, Mode::Half(_));
    let tiers = [(true, true), (true, false), (false, true), (false, false)];
    let (k, rows) = tiers.iter().find_map(|&(want_half, roomy)| {
        ways.iter()
            .filter_map(|rows| {
                let (w, h) = match (roomy, rows.len()) {
                    (false, _) => (max_w, max_h),
                    (true, 1) => (max_w * 4 / 5, max_h * 3 / 5),
                    (true, _) => (max_w * 4 / 5, max_h * 4 / 5),
                };
                sizes
                    .iter()
                    .position(|z| half(z) == want_half && fits(rows, *z, w, h))
                    .map(|k| (k, rows.as_slice()))
            })
            .min_by_key(|&(k, _)| k)
    })?;
    let (mode, style) = sizes[k];
    Some(build(rows, mode, style))
}

/// For 1 to 4 lines, the best way to break `text` into that many
/// (`font::wrappings`).
fn wrappings(text: &str, look: Look) -> Vec<Vec<Row>> {
    let chars: Vec<char> = text.chars().collect();
    let width: Vec<f32> = chars.iter().map(|&c| (Face::of(c, look).width() + 1) as f32).collect();
    crate::font::wrappings(&chars, &width)
        .into_iter()
        .map(|lines| {
            lines
                .into_iter()
                .map(|r| (r.start, chars[r].iter().map(|&c| Face::of(c, look)).collect()))
                .collect()
        })
        .collect()
}

/// A large title: a line of small dot-matrix characters (a receiver's text
/// line; no indicators), in half blocks and in braille, as far as they fit
/// `max_w`. The one to show has the clock's pixels (`Layout::same_pixels`).
/// Half blocks take a pixel a dot; braille a dot, or two where that takes at
/// most a third of `max_w`.
pub fn titles(text: &str, max_w: usize, style: Style) -> Vec<Glyphs> {
    if !supports(text) {
        return vec![];
    }
    let style = Style {
        icons: false,
        look: Look::Matrix,
        ..style
    };
    let rows = [(0, text.chars().map(|c| Face::of(c, style.look)).collect())];
    let width = |mode| geometry(&rows, mode, style).w;
    let b = if width(Mode::Braille(2)) <= max_w / 3 { 2 } else { 1 };
    [Mode::Half(1), Mode::Braille(b)]
        .into_iter()
        .filter(|&mode| width(mode) <= max_w)
        .map(|mode| build(&rows, mode, style))
        .collect()
}

/// Run `play` (an effect) over the display drawn unlit: it plays the lit
/// pixels over the unlit dots, mesh and filaments.
pub fn under_effect<R>(sc: &Scene, f: &mut Frame, play: impl FnOnce(&mut Frame) -> R) -> R {
    let layouts = || sc.t.vfd.iter().chain(&sc.t.vfd_title);
    for l in layouts() {
        draw(sc, l, f, false);
    }
    let base = f.clone();
    let done = play(f);
    for l in layouts() {
        bloom(sc, l, &base, f);
    }
    done
}

/// Which characters show nothing out of place: every cell of theirs the
/// effect drew on shows what ends up there (cells it hasn't drawn yet, as
/// a wipe reveals them, are fine; so is anything but blocks). Only those
/// get the display's look; over the rest something is on the move, and
/// stays solid, or its pixels would take the coverage of whatever they pass
/// over (half soft, half blocks: a moving `█` often matches the cell it's on).
fn in_place(sc: &Scene, l: &Layout, base: &Frame, f: &Frame) -> Vec<bool> {
    let a = &l.area;
    let owners = a.owners.iter().filter(|&&o| o != NO_OWNER).max().map_or(0, |&o| o + 1);
    let mut whole = vec![true; owners];
    let at = |ac: usize, ar: usize| sc.pos((l.dy + l.ay + ar) * sc.tw() + l.dx + l.ax + ac);
    for (ar, ac) in (0..l.ah).flat_map(|r| (0..l.aw).map(move |c| (r, c))) {
        let o = a.owners[ar * l.aw + ac];
        if o == NO_OWNER {
            continue;
        }
        let (x, y) = at(ac, ar);
        let i = (l.dy + l.ay + ar) * sc.tw() + l.dx + l.ax + ac;
        let want = if i < sc.len() { sc.ch(i) } else { ' ' };
        let now = f.get(x, y);
        // Only blocks count: what else it draws (`print`'s head, text) sits
        // on top and doesn't move the character.
        let ch = now.map_or(' ', |c| c.ch);
        let shows = now == base.get(x, y) || ch == want || !"▀▄█".contains(ch);
        whole[o] &= shows;
    }
    whole
}

/// What an effect lights on a half-block display, made to look like the
/// display: where it lit a segment or dot's pixel, that pixel shows with the
/// display's own coverage (soft edges, and the edge pixels around it lit
/// too), and all it lit glows like the display at rest (blurred the same,
/// added in linear light). So it ends on the display's look, not on hard
/// blocks that the crossfade then softens. Pixels lit away from the
/// characters (blocks on the move) stay solid; text it draws stays as is.
fn bloom(sc: &Scene, l: &Layout, base: &Frame, f: &mut Frame) {
    let Mode::Half(s) = l.mode else { return };
    let a = &l.area;
    let (pw, ph) = (a.w, 2 * l.ah);
    let at = |ac: usize, ar: usize| sc.pos((l.dy + l.ay + ar) * sc.tw() + l.dx + l.ax + ac);
    let cells = || (0..l.ah).flat_map(|r| (0..l.aw).map(move |c| (r, c)));
    let whole = in_place(sc, l, base, f);
    // What the effect drew: its color on each pixel it lit, and whether its
    // character is whole and in place.
    let mut drawn: Vec<Option<Rgb>> = vec![None; pw * ph];
    let mut placed = vec![false; pw * ph];
    for (ar, ac) in cells() {
        let (x, y) = at(ac, ar);
        let now = f.get(x, y);
        if now == base.get(x, y) {
            continue;
        }
        if let Some(c) = now
            && let Some([top, bottom]) = blocks(c.ch)
        {
            let o = a.owners[ar * l.aw + ac];
            let home = o != NO_OWNER && whole[o];
            let p = 2 * ar * pw + ac;
            drawn[p] = top.then_some(c.fg);
            drawn[p + pw] = bottom.then_some(c.fg);
            placed[p] = home;
            placed[p + pw] = home;
        }
    }
    if drawn.iter().all(Option::is_none) {
        return;
    }
    let cover = |p: usize| (a.lit[p] + a.sep[p]).min(1.0);
    // Each pixel's light: a color and how much of the pixel it covers.
    let mut light: Vec<Option<(Rgb, f32)>> = vec![None; pw * ph];
    for p in 0..pw * ph {
        light[p] = match drawn[p] {
            Some(c) => Some((c, if placed[p] && cover(p) >= 0.5 { cover(p) } else { 1.0 })),
            // A soft edge pixel takes the light of a lit neighbor on the character.
            None if cover(p) > 0.0 => {
                let (x, y) = (p % pw, p / pw);
                [(0, -1), (0, 1), (-1, 0), (1, 0)]
                    .iter()
                    .find_map(|&(dx, dy)| {
                        let q = x.checked_add_signed(dx).filter(|&x| x < pw)?
                            + y.checked_add_signed(dy).filter(|&y| y < ph)? * pw;
                        drawn[q].filter(|_| placed[q] && cover(q) >= 0.5)
                    })
                    .map(|c| (c, cover(p)))
            }
            None => None,
        };
    }
    // The glow: that light blurred like the display's own.
    let st = l.style;
    let glowing = st.glow > 0.0 && !is_light(sc.rest);
    let glow = glowing.then(|| {
        let src: Vec<[f32; 3]> = light
            .iter()
            .map(|l| l.map_or([0.0; 3], |(c, k)| rgbf(c).map(|v| to_linear(v) * k)))
            .collect();
        blur(&src, pw, ph, GLOW_SIGMA * s as f32)
    });
    let strength = st.glow * 0.5;
    let shade = |p: usize, before: Option<Rgb>| -> Option<Rgb> {
        let g = glow.as_ref().map_or([0.0; 3], |g| g[p]);
        let k = light[p].map_or(0.0, |(_, k)| k);
        let g = g.map(|v| v * strength * (1.0 - k));
        // Too faint to see (linear light, 0..1).
        if light[p].is_none() && g.iter().all(|&v| v < 1e-3) {
            return before;
        }
        let mut col = rgbf(before.unwrap_or(sc.rest));
        if let Some((c, k)) = light[p] {
            col = mix(col, c, k);
        }
        let col = add_light(col, g);
        if before.is_none() && light[p].is_none() && col.iter().zip(rgbf(sc.rest)).all(|(a, b)| (a - b).abs() < 4.0) {
            return None;
        }
        Some(to_rgb(col))
    };
    for (ar, ac) in cells() {
        let (x, y) = at(ac, ar);
        let (now, was) = (f.get(x, y), base.get(x, y));
        // Text the effect drew stays on top.
        if now != was && now.is_some_and(|c| !"▀▄█ ".contains(c.ch)) {
            continue;
        }
        let p = 2 * ar * pw + ac;
        // Under what it drew: the unlit display.
        let [t, b] = halves(was);
        let cell = encode(shade(p, t), shade(p + pw, b));
        if cell != now {
            f.set(x, y, cell);
        }
    }
}

/// The colors of the display at a cell, over `rest`.
struct Colors {
    lit: Rgb,
    ghost: Rgb,
    /// The glow's light (linear), times its strength.
    glow: [f32; 3],
    unlit: f32,
    light: bool,
}

impl Scene<'_> {
    fn vfd_style(&self) -> Style {
        self.t.vfd_look.unwrap_or_default()
    }

    /// The phosphor's color at cell `i`, as the timer's state tints it
    /// (also the display's color in other fonts).
    pub fn vfd_color(&self, i: usize) -> Rgb {
        let st = self.vfd_style();
        let base = match st.tint {
            Tint::Phosphor => self.tint(PHOSPHOR),
            Tint::Theme => self.gradient_color(i, false),
            Tint::ThemeSolid => self.tint(self.theme.gradient.first().copied().unwrap_or(self.theme.flash)),
            Tint::ThemeHeavy => self.gradient_color(i, true),
        };
        base.scale(st.brightness)
    }

    /// A fully lit pixel at cell `i`: what effects play the display in and end on.
    pub fn vfd_lit_color(&self, i: usize) -> Rgb {
        let rest = if self.vfd_style().panel { PANEL } else { self.rest };
        self.vfd_colors(i, rest).lit
    }

    fn vfd_colors(&self, i: usize, rest: Rgb) -> Colors {
        let st = self.vfd_style();
        // The alert pulse: with this font, the display flares instead of the background.
        let p = self.vfd_color(i).scale(1.0 + 0.5 * self.pulse);
        let light = is_light(rest);
        let lin = |c: u8| to_linear(f32::from(c)) * st.glow * 0.5;
        Colors {
            // A white-hot core would vanish on a light background: deepen it instead.
            lit: if light { p.brightness(0.6) } else { p.lerp(HOT, 0.2) },
            ghost: if light {
                rest.lerp(Rgb(60, 70, 70), 0.6)
            } else {
                p.lerp(Rgb(128, 128, 128), 0.45).scale(0.4)
            },
            glow: [lin(p.0), lin(p.1), lin(p.2)],
            unlit: (st.unlit * 1.6).min(1.0),
            light,
        }
    }
}

/// What a pixel shows.
#[derive(Clone, Copy)]
struct On {
    digits: bool,
    sep: bool,
    grid: bool,
}

/// One pixel of the display over `rest`, `None` where nothing shows (no
/// `base` drawn there either: the panel).
fn pixel(a: &Area, p: usize, c: &Colors, on: On, base: Option<Rgb>, rest: Rgb) -> Option<Rgb> {
    let lit = if on.digits { a.lit[p] } else { 0.0 } + if on.sep { a.sep[p] } else { 0.0 };
    let glow = if on.digits { a.glow[p] } else { 0.0 } + if on.sep { a.sep_glow[p] } else { 0.0 };
    let (mesh, fil) = if on.grid {
        (a.mesh[p], a.fil[p / a.w])
    } else {
        (0.0, 0.0)
    };
    let before = rgbf(rest);
    // The mesh and filaments sit in front: they shade what's behind them.
    let shade = (1.0 - MESH_SHADE * mesh) * (1.0 - 0.4 * fil);
    let mut col = mix(before, c.ghost, a.ghost[p] * c.unlit * (1.0 - 2.0 * MESH_SHADE * mesh));
    col = mix(col, c.lit, lit.min(1.0) * shade);
    let glow = glow.min(1.0) * (1.0 - lit.min(1.0));
    if glow > 0.0 {
        col = if c.light {
            mix(col, c.lit, glow * 0.5)
        } else {
            add_light(col, c.glow.map(|v| v * glow))
        };
    }
    // Filaments glow faintly dull red where nothing lit is behind them.
    col = mix(col, FILAMENT, fil * 0.15 * (1.0 - lit.min(1.0)));
    // A faint tail is left out where nothing else is drawn: in a
    // transparent terminal it would be an opaque patch.
    if base.is_none() && col.iter().zip(before).all(|(a, b)| (a - b).abs() < 4.0) {
        return None;
    }
    Some(to_rgb(col))
}

/// The panel's pixel (`x`, `y`) of a layout `w` x `h` cells (`None` without one).
fn panel(l: &Layout, x: usize, y: usize) -> Option<Rgb> {
    l.style.panel.then(|| {
        if x == 0 || x + 1 == l.w || y == 0 || y + 1 == 2 * l.h {
            RIM
        } else {
            PANEL
        }
    })
}

/// Draw the display. Without `lit`, only what stays while an effect plays
/// the lit pixels: the unlit dots, mesh, filaments, panel and indicators.
pub fn draw(sc: &Scene, l: &Layout, f: &mut Frame, lit: bool) {
    let st = l.style;
    let on = On {
        digits: lit,
        sep: lit && !(st.blink && sc.blink_dark),
        grid: st.grid,
    };
    let uniform = matches!(st.tint, Tint::Phosphor | Tint::ThemeSolid);
    let first = l.dy * sc.tw() + l.dx;
    let one = sc.vfd_colors(first, if st.panel { PANEL } else { sc.rest });
    // Unless its colors drift, the display is drawn once per look (a pulse
    // level, a flare, unlit under an effect) and taken from the cache after.
    let flare = |c: Rgb| c.scale(1.0 + 0.5 * sc.pulse);
    let key = (st.tint != Tint::ThemeHeavy).then(|| DrawKey {
        area: Rc::clone(&l.area),
        size: (l.w, l.h),
        style: st,
        look: sc.vfd_style(),
        phosphor: flare(sc.vfd_color(first)),
        // The state's tint is the same per channel affine map for every
        // color (`Scene::tint`): two colors pin it down.
        tint: [Rgb(0, 0, 0), Rgb(128, 128, 128)].map(|c| flare(sc.tint(c))),
        gradient: if st.tint == Tint::Theme {
            sc.theme.gradient.clone()
        } else {
            Vec::new()
        },
        canvas: (sc.tw(), sc.th(), sc.t.title_row),
        rest: sc.rest,
        on: (on.digits, on.sep),
    });
    let cached = key.as_ref().and_then(|key| {
        DRAWN.with_borrow_mut(|cache| {
            let k = cache.iter().position(|(have, _)| have == key)?;
            let hit = cache.remove(k);
            let cells = Rc::clone(&hit.1);
            cache.push(hit);
            Some(cells)
        })
    });
    let cells = cached.unwrap_or_else(|| {
        let cells: Drawn = render(sc, l, &one, uniform, on).into();
        if let Some(key) = key {
            DRAWN.with_borrow_mut(|cache| {
                // Drawings of displays no layout shows any more (the last second's).
                cache.retain(|(k, _)| Rc::strong_count(&k.area) > 1);
                if cache.len() >= DRAWN_KEPT {
                    cache.remove(0);
                }
                cache.push((key, Rc::clone(&cells)));
            });
        }
        cells
    });
    for cy in 0..l.h {
        for cx in 0..l.w {
            let (x, y) = sc.pos((l.dy + cy) * sc.tw() + l.dx + cx);
            f.set(x, y, cells[cy * l.w + cx]);
        }
    }
    draw_icons(sc, l, f);
}

/// What a drawing of the display depends on (colors that don't drift).
struct DrawKey {
    /// Held, so its address can't be reused by another layout.
    area: Rc<Area>,
    size: (usize, usize),
    style: Style,
    look: Style,
    phosphor: Rgb,
    tint: [Rgb; 2],
    /// With `--vfd-color theme`, held still: then where a cell is.
    gradient: Vec<Rgb>,
    canvas: (usize, usize, usize),
    rest: Rgb,
    on: (bool, bool),
}

impl PartialEq for DrawKey {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.area, &o.area)
            && (
                self.size,
                self.style,
                self.look,
                self.phosphor,
                self.tint,
                self.canvas,
                self.rest,
                self.on,
            ) == (o.size, o.style, o.look, o.phosphor, o.tint, o.canvas, o.rest, o.on)
            && self.gradient == o.gradient
    }
}

/// Drawings kept: every pulse level (`scene::PULSE_LEVELS`), plus a few
/// for the display at rest and unlit, least recently used first.
const DRAWN_KEPT: usize = crate::scene::PULSE_LEVELS as usize + 4;

/// A drawing of the display's cells, row by row.
type Drawn = Rc<[Option<Cell>]>;

thread_local! {
    static DRAWN: RefCell<Vec<(DrawKey, Drawn)>> = const { RefCell::new(Vec::new()) };
}

/// The display's cells, row by row (`l.w` x `l.h`).
fn render(sc: &Scene, l: &Layout, one: &Colors, uniform: bool, on: On) -> Vec<Option<Cell>> {
    let a = &l.area;
    let mut out = Vec::with_capacity(l.w * l.h);
    for cy in 0..l.h {
        for cx in 0..l.w {
            let i = (l.dy + cy) * sc.tw() + l.dx + cx;
            let px = [panel(l, cx, 2 * cy), panel(l, cx, 2 * cy + 1)];
            let rest = px[1].unwrap_or(sc.rest);
            let (ac, ar) = (cx.wrapping_sub(l.ax), cy.wrapping_sub(l.ay));
            if ac >= l.aw || ar >= l.ah {
                out.push(encode(px[0], px[1]));
                continue;
            }
            let own;
            let c = if uniform {
                one
            } else {
                own = sc.vfd_colors(i, rest);
                &own
            };
            let cell = match l.mode {
                Mode::Half(_) => {
                    let at = |k: usize| {
                        // The rim is in front of everything (filaments run up to it).
                        if px[k] == Some(RIM) {
                            return px[k];
                        }
                        let p = (2 * ar + k) * a.w + ac;
                        pixel(a, p, c, on, px[k], px[k].unwrap_or(sc.rest))
                    };
                    encode(at(0), at(1))
                }
                Mode::Braille(_) => {
                    let (bits, is_sep) = a.cells[ar * l.aw + ac];
                    let show = if is_sep { on.sep } else { on.digits };
                    match bits {
                        0 => encode(px[0], px[1]),
                        _ if !show => encode(px[0], px[1]),
                        _ => Some(Cell {
                            ch: char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' '),
                            fg: c.lit,
                            bg: px[1],
                        }),
                    }
                }
            };
            out.push(cell);
        }
    }
    out
}

/// The indicators, lit or not.
fn draw_icons(sc: &Scene, l: &Layout, f: &mut Frame) {
    let st = l.style;
    if let Some((row, cols, short)) = l.icons {
        let lamps = sc.t.icons.get().lit();
        for (k, label) in labels(st.nerd).iter().map(|l| shown(l, short)).enumerate() {
            let i = (l.dy + row) * sc.tw() + l.dx + cols[k];
            let (x, y) = sc.pos(i);
            let bg = panel(l, cols[k], 2 * row + 1);
            let rest = bg.unwrap_or(sc.rest);
            let c = sc.vfd_colors(i, rest);
            let fg = if lamps[k] {
                c.lit
            } else if c.unlit > 0.0 {
                rest.lerp(c.ghost, c.unlit.max(0.5))
            } else {
                continue;
            };
            let mut x = x;
            for ch in label.chars() {
                f.set(x, y, Some(Cell { ch, fg, bg }));
                x += crate::term::str_width(ch.encode_utf8(&mut [0; 4]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(look: Look) -> Style {
        Style {
            look,
            ..Style::default()
        }
    }

    #[test]
    fn every_printable_character_has_a_matrix_glyph() {
        for c in ' '..='~' {
            if c != ':' && c != '.' {
                assert!(matrix(c).is_some(), "{c:?}");
            }
        }
        for c in ('0'..='9').chain('A'..='Z') {
            assert!(seg16(c).is_some_and(|m| m != 0), "{c:?}");
        }
        // Every name in the 16-segment table is a segment.
        assert_eq!(seg16('8').map(u16::count_ones), Some(10));
        assert_eq!(seg16('*').map(u16::count_ones), Some(8));
    }

    #[test]
    fn digits_light_their_dots() {
        // Braille, a dot a pitch: the dot pattern shows as it is.
        let g = glyphs(
            "8",
            4,
            2,
            Style {
                icons: false,
                ..style(Look::Matrix)
            },
            false,
        )
        .expect("fits");
        assert_eq!((g.w, g.h), (3, 2));
        let rows = [".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."];
        let l = g.vfd.as_ref().expect("vfd");
        for (y, row) in rows.iter().enumerate() {
            for (x, c) in row.chars().enumerate() {
                let (bits, _) = l.area.cells[y / 4 * l.aw + x / 2];
                assert_eq!(bits & BRAILLE[x % 2][y % 4] != 0, c == '#', "{x},{y}");
            }
        }
        // 7 segments in braille come out as dots too, corners left out.
        let g = glyphs(
            "8",
            4,
            2,
            Style {
                icons: false,
                ..style(Look::Mixed)
            },
            false,
        )
        .expect("fits");
        let l = g.vfd.as_ref().expect("vfd");
        let corner = l.area.cells[0].0 & BRAILLE[0][0];
        let side = l.area.cells[0].0 & BRAILLE[0][1];
        assert_eq!((corner, side != 0), (0, true));
    }

    #[test]
    fn half_blocks_hold_the_lit_pixels_and_the_glow() {
        let g = glyphs("12:34", 120, 40, style(Look::Segment), false).expect("fits");
        let l = g.vfd.as_ref().expect("vfd");
        assert!(matches!(l.mode, Mode::Half(s) if s >= 3), "{:?}", l.mode);
        assert_eq!(g.chars.len(), g.w * g.h);
        assert!(g.chars.contains(&'█'));
        // Owners: digits and colon, left to right (on a row through them).
        let y = l.ay + l.ah / 2;
        let row = &g.owner[y * g.w..(y + 1) * g.w];
        let owners: Vec<usize> = row.iter().copied().filter(|&o| o != NO_OWNER).collect();
        assert!(owners.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(owners.last(), Some(&4));
        // Glow falls off away from the lit pixels and spills past them.
        let a = &l.area;
        let glow_only = (0..a.lit.len())
            .filter(|&p| a.lit[p] == 0.0 && a.glow[p] > 0.01)
            .count();
        assert!(glow_only > 0);
        assert!(a.sep.iter().any(|&v| v > 0.0), "the colon is a separator");
        let wires = match l.mode {
            Mode::Half(s) if s >= MIN_FILAMENT_S => FILAMENTS.len(),
            _ => 0,
        };
        assert_eq!(a.fil.iter().filter(|&&v| v > 0.0).count(), wires);
        // Indicators fit under it.
        assert!(l.icons.is_some());
    }

    #[test]
    fn digits_keep_their_width() {
        for look in [Look::Matrix, Look::Segment, Look::Mixed] {
            let w = |t| glyphs(t, 200, 60, style(look), false).expect("fits").w;
            assert_eq!(w("11:11"), w("00:00"), "{look:?}");
        }
    }

    #[test]
    fn a_long_done_text_wraps() {
        let text = "done didy-done, done, done, long text";
        // One line needs ~110 columns even in braille; wrapped it fits 95.
        assert!(glyphs(text, 95, 30, Style::default(), false).is_none());
        let g = glyphs(text, 95, 30, Style::default(), true).expect("fits wrapped");
        let l = g.vfd.as_ref().expect("vfd");
        assert!(g.w <= 95 && g.h <= 30);
        // Several lines of characters, each line's owners in text order.
        let lines = l.ah / scale_rows(l.mode);
        assert!(lines >= 2, "{lines} lines");
        let mut seen = vec![];
        for y in l.ay..l.ay + l.ah {
            let row: Vec<usize> = g.owner[y * g.w..(y + 1) * g.w]
                .iter()
                .copied()
                .filter(|&o| o != NO_OWNER)
                .collect();
            assert!(row.windows(2).all(|w| w[0] <= w[1]), "row {y}: {row:?}");
            seen.extend(row);
        }
        // Every non-space character is on the display.
        for (n, c) in text.chars().enumerate() {
            assert!(c == ' ' || seen.contains(&n), "{c:?} at {n}");
        }
        // The clock never wraps, and a short text stays on one line.
        assert!(glyphs("1:24:59", 12, 30, Style::default(), false).is_none());
        let one = glyphs("BREAK", 120, 40, Style::default(), true).expect("fits");
        let l = one.vfd.as_ref().expect("vfd");
        assert_eq!(l.ah / scale_rows(l.mode), 1);
    }

    #[test]
    fn wrapped_lines_drop_spaces_and_break_after_hyphens() {
        let text = "done didy-done, done,  done, long text";
        for rows in wrappings(text, Look::Matrix) {
            let chars: Vec<char> = text.chars().collect();
            for (first, faces) in &rows {
                assert_ne!(chars[*first], ' ', "a line starts with a space");
                assert_ne!(chars[first + faces.len() - 1], ' ', "a line ends with a space");
            }
        }
        // A word with a hyphen breaks after it, keeping it on the first line.
        let two = &wrappings("didy-done", Look::Matrix)[1];
        assert_eq!(
            two.iter().map(|(at, f)| (*at, f.len())).collect::<Vec<_>>(),
            [(0, 5), (5, 4)]
        );
    }

    /// Rows of cells one line of characters takes.
    fn scale_rows(mode: Mode) -> usize {
        match mode {
            Mode::Half(s) => BOX_H * s / 2,
            Mode::Braille(b) => BOX_H * b / 4,
        }
    }

    /// The runs of lit pixels along `line`: each bar it crosses.
    fn runs(line: &[f32]) -> Vec<Vec<f32>> {
        line.split(|&v| v == 0.0)
            .filter(|r| !r.is_empty())
            .map(<[f32]>::to_vec)
            .collect()
    }

    #[test]
    fn every_bar_is_soft_alike_on_both_sides() {
        // At every size, the bars a column (horizontal ones) and a row (the
        // side bars) cross: all lit alike across, the same on both sides, so
        // the glow is even around them.
        let near = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01);
        // An `8`, and the 16 segments without the diagonals.
        for (face, across) in [(Face::Seg7(SEG7[8]), 2.5), (Face::Seg16(0x4BFF), 1.4)] {
            for s in MIN_S..=30 {
                let sl = raster_half(face, s);
                let x = ((across + 0.5) * s as f32) as usize;
                let y = ((1.9 + 0.5) * s as f32) as usize;
                let column: Vec<f32> = (0..sl.h).map(|y| sl.lit[y * sl.w + x]).collect();
                let row = &sl.lit[y * sl.w..(y + 1) * sl.w];
                let (hs, vs) = (runs(&column), runs(row));
                assert_eq!(hs.len(), 3, "{face:?} s {s}: {column:?}");
                assert!(vs.len() >= 2, "{face:?} s {s}: {row:?}");
                for bar in hs.iter().chain(&vs) {
                    let back: Vec<f32> = bar.iter().rev().copied().collect();
                    assert!(near(bar, &back), "{face:?} s {s}: {bar:?} lopsided");
                    assert!(near(bar, &hs[0]), "{face:?} s {s}: {bar:?} unlike {:?}", hs[0]);
                }
            }
        }
    }

    #[test]
    fn braille_bars_are_alike() {
        // In braille, every bar a column (horizontal ones) and a row (the
        // side bars) cross is as many dots thick as the others.
        for (face, across) in [(Face::Seg7(SEG7[8]), 2.5), (Face::Seg16(0x4BFF), 1.4)] {
            for b in 1..=3 {
                let sl = raster_braille(face, b);
                let x = (across * b as f32) as usize;
                let y = (1.9 * b as f32) as usize;
                let column: Vec<f32> = (0..sl.h).map(|y| sl.lit[y * sl.w + x]).collect();
                let row = &sl.lit[y * sl.w..(y + 1) * sl.w];
                let (hs, vs) = (runs(&column), runs(row));
                assert_eq!(hs.len(), 3, "{face:?} b {b}: {column:?}");
                assert!(vs.len() >= 2, "{face:?} b {b}: {row:?}");
                for bar in hs.iter().chain(&vs) {
                    assert_eq!(bar.len(), hs[0].len(), "{face:?} b {b}: {column:?} / {row:?}");
                }
            }
        }
    }

    #[test]
    fn a_small_zeros_sides_have_no_gap() {
        // Down the middle of each side bar of a `0`, lit all the way from the
        // top bar to the bottom one at small sizes; with a gap at big ones.
        for s in [MIN_S, JOINED_SEG7_S, JOINED_SEG7_S + 2] {
            let sl = raster_half(Face::Seg7(SEG7[0]), s);
            let x = ((SEG7_T / 2.0 + 0.5) * s as f32) as usize;
            let column: Vec<f32> = (0..sl.h).map(|y| sl.lit[y * sl.w + x]).collect();
            let first = column.iter().position(|&v| v >= 0.5).expect("lit");
            let last = column.iter().rposition(|&v| v >= 0.5).expect("lit");
            let dark = column[first..=last].iter().filter(|&&v| v < 0.4).count();
            assert_eq!(dark == 0, s <= JOINED_SEG7_S, "s {s}: {column:?}");
        }
    }

    #[test]
    fn half_blocks_that_fit_beat_roomy_braille() {
        // 101x63: the segment look's smallest half blocks take 88 columns,
        // more than 4/5 of the width, where braille would fit; still half blocks.
        let g = glyphs("00:06", 101, 63, style(Look::Segment), false).expect("fits");
        let l = g.vfd.as_ref().expect("vfd");
        assert_eq!(l.mode, Mode::Half(MIN_SEGMENT_S));
        assert!(g.w <= 101);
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
    fn the_cache_draws_what_a_fresh_drawing_does() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        let st = Style {
            panel: true,
            tint: Tint::Theme,
            ..style(Look::Segment)
        };
        target.update(glyphs("24:59", 118, 32, st, false).expect("fits"), 0.0, usize::MAX);
        let l = target.vfd.as_ref().expect("vfd");
        // Each pulse level and lit or not: first drawn, then from the cache.
        for pulse in [0.0, 0.5, 1.0] {
            for lit in [true, false] {
                let sc = Scene {
                    pulse,
                    ..scene(&target, &themes)
                };
                let [mut a, mut b] = [Frame::new(120, 36), Frame::new(120, 36)];
                DRAWN.with_borrow_mut(Vec::clear);
                draw(&sc, l, &mut a, lit);
                draw(&sc, l, &mut b, lit);
                assert!(a == b, "pulse {pulse}, lit {lit}");
            }
        }
        // Another pulse level is another drawing.
        let [mut a, mut b] = [Frame::new(120, 36), Frame::new(120, 36)];
        draw(
            &Scene {
                pulse: 0.0,
                ..scene(&target, &themes)
            },
            l,
            &mut a,
            true,
        );
        draw(
            &Scene {
                pulse: 1.0,
                ..scene(&target, &themes)
            },
            l,
            &mut b,
            true,
        );
        assert!(a != b);
    }

    #[test]
    fn print_keeps_off_the_indicators() {
        let themes = crate::theme::builtin();
        let mut target = crate::scene::Target::empty();
        let st = Style {
            panel: true,
            ..style(Look::Matrix)
        };
        target.update(glyphs("24:59", 118, 32, st, false).expect("fits"), 0.0, usize::MAX);
        let sc = scene(&target, &themes);
        let l = target.vfd.as_ref().expect("vfd");
        let (row, ..) = l.icons.expect("indicators");
        let mut fx = crate::effects::make_seeded(crate::effects::Kind::Print, &sc, 1);
        let mut base = Frame::new(120, 36);
        draw(&sc, l, &mut base, false);
        // From the indicators' row down, nothing it draws, at any time.
        for k in 0..60 {
            let mut f = base.clone();
            fx.draw(&sc, k as f32 * 0.05, &mut f);
            for y in sc.oy + (l.dy + row) as i32..36 {
                for x in 0..120 {
                    assert_eq!(f.get(x, y), base.get(x, y), "drawn at {x},{y} at {k}");
                }
            }
        }
    }

    #[test]
    fn an_effect_ends_close_to_the_display_at_rest() {
        let themes = crate::theme::builtin();
        for look in [Look::Segment, Look::Matrix] {
            let mut target = crate::scene::Target::empty();
            let g = glyphs("24:59", 118, 32, style(look), false).expect("fits");
            target.update(g, 0.0, usize::MAX);
            let sc = scene(&target, &themes);
            let frame = |draw: &dyn Fn(&mut Frame)| {
                let mut f = Frame::new(120, 36);
                draw(&mut f);
                f
            };
            let rest = frame(&|f| sc.draw_settled(f));
            // How effects end: every lit pixel in place, as blocks, with the
            // bloom pass or without it.
            let bloomed = frame(&|f| {
                under_effect(&sc, f, |f| sc.draw_cells(f, 0));
            });
            let blocks = frame(&|f| {
                if let Some(l) = &target.vfd {
                    draw(&sc, l, f, false);
                }
                sc.draw_cells(f, 0);
            });
            let off = |a: &Frame| -> f32 {
                let lum = |c: Option<Rgb>| c.map_or(0.0, |c| rgbf(c).iter().sum::<f32>());
                let mut sum = 0.0;
                for y in 0..36 {
                    for x in 0..120 {
                        for (p, q) in halves(a.get(x, y)).into_iter().zip(halves(rest.get(x, y))) {
                            sum += (lum(p) - lum(q)).abs();
                        }
                    }
                }
                sum
            };
            let (with, without) = (off(&bloomed), off(&blocks));
            assert!(
                with < without / 4.0,
                "{look:?}: {with} off rest with the bloom pass, {without} without"
            );
        }
    }

    #[test]
    fn a_titles_unlit_dots_make_no_boxes() {
        let titles = titles("a b", 60, style(Look::Matrix));
        let l = titles[0].vfd.as_ref().expect("vfd");
        assert_eq!(l.mode, Mode::Half(1));
        assert!(l.area.lit.iter().any(|&v| v > 0.0));
        assert!(l.area.ghost.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn small_screens_get_braille() {
        let g = glyphs("25:00", 40, 10, style(Look::Matrix), false).expect("fits");
        let l = g.vfd.as_ref().expect("vfd");
        assert!(matches!(l.mode, Mode::Braille(_)), "{:?}", l.mode);
        assert!(g.chars.iter().any(|c| ('\u{2801}'..='\u{28ff}').contains(c)));
        assert!(glyphs("25:00", 6, 2, style(Look::Matrix), false).is_none());
        // Segments need two braille dots a pitch.
        let g = glyphs("25", 12, 4, style(Look::Segment), false).expect("fits");
        assert_eq!(g.vfd.as_ref().map(|l| l.mode), Some(Mode::Braille(2)));
    }

    #[test]
    fn icons_are_narrow() {
        // One column a character, so the labels line up as laid out.
        for label in LABELS.into_iter().chain(NERD_LABELS) {
            assert_eq!(label_w(label), label.chars().count(), "{label}");
            assert!(!label.contains('\u{fe0f}'), "{label}: no emoji presentation");
        }
        // Only symbols checked to be in common monospace fonts.
        for label in LABELS {
            let icon = label.chars().next().expect("icon");
            assert!("▶‖»▲■↔".contains(icon), "{label}");
        }
    }

    #[test]
    fn nothing_touches_the_panel_rim() {
        // Braille (the two small screens) and half blocks, with the
        // indicators just fitting or roomy.
        for (w, h) in [(48, 14), (56, 16), (64, 20), (80, 16), (100, 30), (120, 40), (250, 70)] {
            let g = glyphs(
                "25:00",
                w,
                h,
                Style {
                    panel: true,
                    ..style(Look::Matrix)
                },
                false,
            )
            .expect("fits");
            let l = g.vfd.as_ref().expect("vfd");
            // The characters keep off the rim.
            let lit = |x: usize| (0..l.h).any(|y| g.chars[y * l.w + x] != ' ');
            assert!(!lit(0) && !lit(1) && !lit(l.w - 1) && !lit(l.w - 2), "{w}x{h}");
            // Braille on the small screens, half blocks from 64 columns.
            assert_eq!(matches!(l.mode, Mode::Half(_)), w >= 64, "{w}x{h}: {:?}", l.mode);
            // Indicators everywhere: only their icons on the small screens.
            let Some((row, cols, short)) = l.icons else {
                panic!("{w}x{h}: no indicators")
            };
            assert_eq!(short, w < 64, "{w}x{h}");
            // A blank column between the rim (column 0 and w - 1) and the labels.
            assert!(cols[0] >= 2, "{w}x{h}: {cols:?}");
            let last = label_w(shown(LABELS[5], short));
            assert!(cols[5] + last + 2 <= l.w, "{w}x{h}: {cols:?} in {}", l.w);
            // Under the characters, above the bottom rim's row.
            assert!(row >= l.ay + l.ah && row + 1 < l.h, "{w}x{h}: row {row} of {}", l.h);
        }
    }

    #[test]
    fn the_panel_frames_the_display() {
        let bare = glyphs("12:34", 120, 40, style(Look::Matrix), false).expect("fits");
        let framed = glyphs(
            "12:34",
            120,
            40,
            Style {
                panel: true,
                ..style(Look::Matrix)
            },
            false,
        )
        .expect("fits");
        assert_eq!(bare.w, framed.w);
        let l = framed.vfd.as_ref().expect("vfd");
        assert_eq!(panel(l, 0, 0), Some(RIM));
        assert_eq!(panel(l, 3, 3), Some(PANEL));
        assert_eq!(panel(bare.vfd.as_ref().expect("vfd"), 3, 3), None);
    }
}
