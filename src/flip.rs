//! `--font flip-segment`: an electromechanical flip-segment display. Each bar
//! of a character is a small vane, fluorescent paint on one side and black on
//! the other; a magnet turns it to show or hide, and it stays there. Nothing
//! lights up: bars only show paint, or faintly their dark backs. When a digit
//! changes, the bars that differ turn (`Turns`), a few at a time.
//!
//! Drawn like the nixie tubes: a true-color image in half blocks (`▀`, a
//! cell's upper pixel as fg and lower as bg), blended over `Scene::rest`. A
//! bar is rasterized once per size and turn step (`Shapes`, cached), shared by
//! every character; a character's cells are kept until its bars, colors or
//! background change (`DRAWN`), so a tick redraws only the digits that
//! changed. `Target.chars` hold the painted pixels as `▀▄█`, which effects
//! animate over the board of hidden bars (`under_effect`).

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};

use crate::{
    effects::Effect,
    font::{Glyphs, NO_OWNER},
    glow::{is_light, mix, rgbf, to_rgb},
    pixels::{block, blocks, encode, halves},
    scene::{Scene, TICK_FX},
    segments::{Bars, GLYPH_W, Grid, JOINED_SEG7_S, Pt, SEG7, coverage, seg7_polys, seg16, seg16_polys},
    term::{Cell, Frame},
    theme::Rgb,
};

/// How the characters are built.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Look {
    /// 16 segments for every character
    Segment,
    /// 7-segment digits, 16-segment letters
    Mixed,
}

/// The color of the painted bars.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Tint {
    /// Fluorescent yellow-green, like on real signs
    Paint,
    /// The theme's colors, held still
    Theme,
    /// One theme color (its first) for the whole display, no gradient
    ThemeSolid,
    /// The theme's colors drifting like the other fonts (more CPU and output)
    ThemeHeavy,
}

/// The flip display's options.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    pub look: Look,
    pub tint: Tint,
    /// 0..1: how strongly hidden bars show.
    pub unlit: f32,
    pub brightness: f32,
    /// A black housing around the characters.
    pub panel: bool,
    /// Hide the colon every other second.
    pub blink: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            look: Look::Segment,
            tint: Tint::Paint,
            unlit: 0.3,
            brightness: 1.0,
            panel: false,
            blink: false,
        }
    }
}

const PAINT: Rgb = Rgb::hex("#cdf526");
const PANEL: Rgb = Rgb::hex("#0c0d0d");
const RIM: Rgb = Rgb::hex("#232626");

/// The bars, `t` rounded to an even number of pixels (`whole`): painted, not
/// lit, they have hard edges, so effects, which play whole pixels, end on
/// just what shows at rest.
const SEG16_BARS: Bars = Bars {
    t: 0.62,
    gap: 0.12,
    diag: 0.6,
};
const SEG7_BARS: Bars = Bars { t: 0.9, ..SEG16_BARS };

/// A character's box, in pitches: 7 high, and half a pitch around it.
const BOX_H: usize = 8;
/// Pixels per pitch: below this segments blur, and another font is used.
const MIN_S: usize = 3;

/// Steps of half a turn, from the back (0) to the paint (`STEPS`). Frames
/// between two steps are the same, so cached and not resent.
const STEPS: u8 = 8;
/// Steps the last bars of a character start after the first.
const STAGGER: u8 = 4;
/// A bar's paint as it turns away from the light, by steps from flat.
const SHADE: [f32; 4] = [1.0, 0.94, 0.82, 0.66];
/// How long a character takes to change: a bit under `TICK_FX`, as after
/// that the screen isn't redrawn at the full rate.
const TURN: f64 = TICK_FX * 0.9;

/// What a position can show.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Face {
    Seg16,
    Seg7,
    /// Two dots, and one: narrow positions of their own.
    Colon,
    Point,
}

impl Face {
    /// Width in pitches, without the gap.
    fn width(self) -> usize {
        match self {
            Face::Seg16 | Face::Seg7 => GLYPH_W,
            Face::Colon | Face::Point => 1,
        }
    }

    /// The position for `c` and the bars it shows (none if it has no shape).
    fn of(c: char, look: Look) -> (Face, u16) {
        match (c, look) {
            (':', _) => (Face::Colon, 0b11),
            ('.', _) => (Face::Point, 0b1),
            ('0'..='9', Look::Mixed) => (Face::Seg7, u16::from(SEG7[c as usize - '0' as usize])),
            _ => (Face::Seg16, seg16(c).unwrap_or(0)),
        }
    }

    /// Its bars at `s` pixels a pitch, in pixels.
    fn polys(self, s: usize) -> Vec<Vec<Pt>> {
        let sf = s as f32;
        let grid = Grid::Crisp(s);
        let whole = |b: Bars| Bars {
            t: 2.0 * half(b.t, s) / sf,
            ..b
        };
        let polys = match self {
            Face::Seg16 => seg16_polys(whole(SEG16_BARS), grid),
            Face::Seg7 => seg7_polys(whole(SEG7_BARS), s <= JOINED_SEG7_S, grid),
            Face::Colon => return vec![dot(s, 3 * s), dot(s, 5 * s)],
            Face::Point => return vec![dot(s, 7 * s)],
        };
        polys
            .into_iter()
            .map(|p| p.into_iter().map(|(x, y)| ((x + 0.5) * sf, (y + 0.5) * sf)).collect())
            .collect()
    }
}

/// Half the thickness of something `t` pitches thick, in whole pixels at `s` a pitch.
fn half(t: f32, s: usize) -> f32 {
    (t / 2.0 * s as f32).round().max(1.0)
}

/// A separator's dot around pixel edge (`x`, `y`), on whole pixels; its
/// corners are cut once it's big enough.
fn dot(x: usize, y: usize) -> Vec<Pt> {
    // `x` is a pitch in: the pixels a pitch.
    let r = half(SEG7_BARS.t, x);
    let c = if r >= 2.0 { r * 0.4 } else { 0.0 };
    let (x, y) = (x as f32, y as f32);
    vec![
        (x - r + c, y - r),
        (x + r - c, y - r),
        (x + r, y - r + c),
        (x + r, y + r - c),
        (x + r - c, y + r),
        (x - r + c, y + r),
        (x - r, y + r - c),
        (x - r, y - r + c),
    ]
}

/// `poly` turned about its long axis until it looks `k` times as thick.
fn turned(poly: &[Pt], k: f32) -> Vec<Pt> {
    let n = poly.len() as f32;
    let (cx, cy) = poly.iter().fold((0.0, 0.0), |(a, b), p| (a + p.0 / n, b + p.1 / n));
    // The axis runs along the principal direction of its corners.
    let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
    for &(x, y) in poly {
        let (dx, dy) = (x - cx, y - cy);
        xx += dx * dx;
        yy += dy * dy;
        xy += dx * dy;
    }
    let (sin, cos) = (0.5 * f32::atan2(2.0 * xy, xx - yy)).sin_cos();
    poly.iter()
        .map(|&(x, y)| {
            let (dx, dy) = (x - cx, y - cy);
            let (along, across) = (dx * cos + dy * sin, (dy * cos - dx * sin) * k);
            (cx + along * cos - across * sin, cy + along * sin + across * cos)
        })
        .collect()
}

/// The pixels a bar covers, by index in its character's box, and how much of each.
type Cover = Vec<(usize, f32)>;

/// A position's bars rasterized at one size.
struct Shapes {
    /// Each bar flat, and 1, 2 and 3 steps turned (edge-on it covers nothing).
    bars: Vec<[Cover; STEPS as usize / 2]>,
}

thread_local! {
    static SHAPES: RefCell<HashMap<(Face, usize), Rc<Shapes>>> = RefCell::new(HashMap::new());
}

/// `face` at `s` pixels a pitch, from the cache.
fn shapes(face: Face, s: usize) -> Rc<Shapes> {
    SHAPES.with_borrow_mut(|cache| {
        // A terminal being resized goes through many sizes.
        if cache.len() > 64 {
            cache.clear();
        }
        cache
            .entry((face, s))
            .or_insert_with(|| {
                let (w, h) = ((face.width() + 1) * s, BOX_H * s);
                let cover = |poly: &[Pt], k: usize| {
                    let angle = std::f32::consts::PI * k as f32 / f32::from(STEPS);
                    let mut out = Cover::new();
                    coverage(&turned(poly, angle.cos()), w, h, |x, y, c| out.push((y * w + x, c)));
                    out
                };
                let bars = face.polys(s);
                Rc::new(Shapes {
                    bars: bars.iter().map(|p| std::array::from_fn(|k| cover(p, k))).collect(),
                })
            })
            .clone()
    })
}

/// How far each bar of a character is turned, 0 (hidden) to `STEPS` (its
/// paint shows).
type Turns = [u8; 16];

/// One position of the display.
#[derive(Clone, Copy, Debug)]
struct Slot {
    /// Its box in cells, from the layout's top left.
    x: usize,
    y: usize,
    w: usize,
    face: Face,
    /// The bars it shows, those before the last change, and when that was.
    mask: u16,
    prev: u16,
    changed: f64,
    /// The input character it was made from.
    owner: usize,
}

impl Slot {
    /// Its bars at time `now`, turning from `prev` to `mask`.
    fn turns(&self, now: f64) -> Turns {
        let p = ((now - self.changed) / TURN).clamp(0.0, 1.0) * f64::from(STEPS + STAGGER);
        let p = p.round() as u8;
        std::array::from_fn(|k| {
            let done = p.saturating_sub(late(k)).min(STEPS);
            match (self.prev >> k & 1, self.mask >> k & 1) {
                (0, 0) => 0,
                (0, _) => done,
                (_, 0) => STEPS - done,
                _ => STEPS,
            }
        })
    }

    /// Its bars once they rest.
    fn settled(&self) -> Turns {
        std::array::from_fn(|k| STEPS * (self.mask >> k & 1) as u8)
    }
}

/// Steps bar `k` starts after the first: mixed, so neighbors don't turn as one.
fn late(k: usize) -> u8 {
    (k * 3 % (usize::from(STAGGER) + 1)) as u8
}

/// The display of a clock face, part of its `Glyphs`.
#[derive(Clone)]
pub struct Layout {
    /// Columns before it in the canvas (set when stacked).
    pub dx: usize,
    pub w: usize,
    pub h: usize,
    pub style: Style,
    /// Pixels a pitch.
    s: usize,
    slots: Vec<Slot>,
}

impl Layout {
    /// Let the bars that differ from the layout shown before turn. Only
    /// positions made from input characters before `fx_until` do.
    pub fn follow(&mut self, old: &Layout, now: f64, fx_until: usize) {
        if old.slots.len() != self.slots.len() {
            return;
        }
        for (new, old) in self.slots.iter_mut().zip(&old.slots) {
            if new.face != old.face {
                continue;
            }
            if new.mask == old.mask {
                (new.prev, new.changed) = (old.prev, old.changed);
            } else if new.owner < fx_until {
                (new.prev, new.changed) = (old.mask, now);
            }
        }
    }
}

/// A line of positions: the index of its first in the whole text, and each one's bars.
type Row = (usize, Vec<(Face, u16)>);

/// Width of `row` in pitches.
fn units(row: &[(Face, u16)]) -> usize {
    row.iter().map(|(f, _)| f.width() + 1).sum()
}

/// Columns and rows of housing around the characters.
fn padding(s: usize, style: Style) -> (usize, usize) {
    if style.panel {
        (s.div_ceil(2), s.div_ceil(4))
    } else {
        (0, 0)
    }
}

/// Size in cells of `rows` at `s` pixels a pitch.
fn size(rows: &[Row], s: usize, style: Style) -> (usize, usize) {
    let widest = rows.iter().map(|(_, r)| units(r)).max().unwrap_or(0);
    let (px, py) = padding(s, style);
    (widest * s + 2 * px, rows.len() * BOX_H * s / 2 + 2 * py)
}

fn build(rows: &[Row], s: usize, style: Style) -> Glyphs {
    let (w, h) = size(rows, s, style);
    let (px, py) = padding(s, style);
    let widest = rows.iter().map(|(_, r)| units(r)).max().unwrap_or(0);
    let mut slots = vec![];
    for (line, (first, row)) in rows.iter().enumerate() {
        // A shorter line is filled out with positions showing nothing: a
        // real display has them all.
        let spare = (widest - units(row)) / (GLYPH_W + 1);
        let owned = row.iter().enumerate().map(|(n, &f)| (f, first + n));
        let blank = std::iter::repeat_n(((Face::Seg16, 0), NO_OWNER), spare);
        let mut x = px;
        for ((face, mask), owner) in owned.chain(blank) {
            let sw = (face.width() + 1) * s;
            slots.push(Slot {
                x,
                y: py + line * BOX_H * s / 2,
                w: sw,
                face,
                mask,
                prev: mask,
                changed: f64::NEG_INFINITY,
                owner,
            });
            x += sw;
        }
    }
    let mut chars = vec![' '; w * h];
    let mut owner = vec![NO_OWNER; w * h];
    for slot in &slots {
        let mut on = vec![false; slot.w * BOX_H * s];
        for (k, bar) in shapes(slot.face, s).bars.iter().enumerate() {
            if slot.mask >> k & 1 == 1 {
                for &(p, c) in &bar[0] {
                    on[p] |= c >= 0.5;
                }
            }
        }
        for k in 0..slot.w * BOX_H * s / 2 {
            let (cx, cy) = (k % slot.w, k / slot.w);
            let i = (slot.y + cy) * w + slot.x + cx;
            let p = 2 * cy * slot.w + cx;
            chars[i] = block(on[p], on[p + slot.w]);
            owner[i] = slot.owner;
        }
    }
    Glyphs {
        w,
        h,
        chars,
        owner,
        nixie: None,
        nixie_title: None,
        vfd: None,
        vfd_title: None,
        flip: Some(Layout {
            dx: 0,
            w,
            h,
            style,
            s,
            slots,
        }),
    }
}

/// The display for `text`, as large as fits (like the block font, a good
/// chunk of `max_w` x `max_h`), or `None` if even the smallest doesn't. With
/// `wrap` (a done-text) it may go on several lines when that gives bigger
/// characters. A character it can't show gets a position showing nothing.
pub fn glyphs(text: &str, max_w: usize, max_h: usize, style: Style, wrap: bool) -> Option<Glyphs> {
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let row = |r: Range<usize>| -> Row { (r.start, chars[r].iter().map(|&c| Face::of(c, style.look)).collect()) };
    let ways: Vec<Vec<Row>> = if wrap {
        let width: Vec<f32> = chars
            .iter()
            .map(|&c| (Face::of(c, style.look).0.width() + 1) as f32)
            .collect();
        crate::font::wrappings(&chars, &width)
            .into_iter()
            .map(|lines| lines.into_iter().map(row).collect())
            .collect()
    } else {
        vec![vec![row(0..chars.len())]]
    };
    let biggest = |rows: &[Row], w: usize, h: usize| {
        (MIN_S..=h / (BOX_H / 2)).rev().find(|&s| {
            let (gw, gh) = size(rows, s, style);
            gw <= w && gh <= h
        })
    };
    // The biggest characters over all ways to break the lines, fewer lines on
    // a tie: in 4/5 x 3/5 of the room (several lines may take 4/5 of the
    // height: they're all there is), else any that fit.
    let found = [true, false].into_iter().find_map(|roomy| {
        ways.iter()
            .rev()
            .filter_map(|rows| {
                let s = match (roomy, rows.len()) {
                    (false, _) => biggest(rows, max_w, max_h),
                    (true, 1) => biggest(rows, max_w * 4 / 5, max_h * 3 / 5),
                    (true, _) => biggest(rows, max_w * 4 / 5, max_h * 4 / 5),
                };
                s.map(|s| (s, rows))
            })
            .max_by_key(|&(s, _)| s)
    });
    match found {
        Some((s, rows)) => Some(build(rows, s, style)),
        // A bare display rather than another font, when only the housing is too big.
        None if style.panel => glyphs(text, max_w, max_h, Style { panel: false, ..style }, wrap),
        None => None,
    }
}

/// The colors of the display at a cell.
#[derive(Clone, Copy, PartialEq)]
struct Colors {
    paint: Rgb,
    back: Rgb,
}

impl Scene<'_> {
    fn flip_style(&self) -> Style {
        self.t.flip_look.unwrap_or_default()
    }

    /// The paint at cell `i`, as the timer's state tints it (also the color
    /// of a title, and of the other fonts when the display doesn't fit).
    pub fn flip_color(&self, i: usize) -> Rgb {
        let st = self.flip_style();
        let base = match st.tint {
            Tint::Paint => self.tint(PAINT),
            Tint::Theme => self.gradient_color(i, false),
            Tint::ThemeSolid => self.tint(self.theme.gradient.first().copied().unwrap_or(self.theme.flash)),
            Tint::ThemeHeavy => self.gradient_color(i, true),
        };
        // The alert pulse: the paint flares instead of the background.
        let paint = base.scale(st.brightness * (1.0 + 0.5 * self.pulse));
        // Bright paint would vanish on a light background.
        if is_light(self.flip_rest()) {
            paint.brightness(0.6)
        } else {
            paint
        }
    }

    /// What's behind the bars.
    fn flip_rest(&self) -> Rgb {
        // The layout knows whether its housing fit.
        if self.t.flip.as_ref().is_some_and(|l| l.style.panel) {
            PANEL
        } else {
            self.rest
        }
    }

    fn flip_colors(&self, i: usize) -> Colors {
        let rest = self.flip_rest();
        let k = (self.flip_style().unlit * 1.6).min(1.0);
        let back = if is_light(rest) {
            Rgb(120, 122, 118)
        } else {
            Rgb(74, 78, 72)
        };
        Colors {
            paint: self.flip_color(i),
            back: rest.lerp(back, k),
        }
    }
}

/// Run `play` (an effect) over the board with every bar hidden: it plays the
/// painted pixels. The other half of a cell it draws a half block in keeps
/// what the board shows there.
pub fn under_effect<R>(sc: &Scene, l: &Layout, f: &mut Frame, play: impl FnOnce(&mut Frame) -> R) -> R {
    draw(sc, l, f, false);
    let base = f.clone();
    let done = play(f);
    for k in 0..l.w * l.h {
        let (x, y) = sc.pos(k / l.w * sc.tw() + l.dx + k % l.w);
        let (now, was) = (f.get(x, y), base.get(x, y));
        if now == was {
            continue;
        }
        if let Some(c) = now
            && let Some([top, bottom]) = blocks(c.ch)
        {
            let [t, b] = halves(was);
            let half = |on: bool, under| if on { Some(c.fg) } else { under };
            f.set(x, y, encode(half(top, t), half(bottom, b)));
        }
    }
    done
}

/// Draw the display; without `lit`, with every bar hidden (what stays while
/// an effect plays the painted pixels).
pub fn draw(sc: &Scene, l: &Layout, f: &mut Frame, lit: bool) {
    draw_turns(sc, l, f, |slot| match (lit, sc.tick_fx) {
        (false, _) => [0; 16],
        (true, true) => slot.turns(sc.now),
        (true, false) => slot.settled(),
    });
}

/// What a position's cells were drawn from: the same key gives the same cells.
#[derive(Clone, PartialEq)]
struct Key {
    face: Face,
    s: usize,
    turns: Turns,
    /// At its first cell; theme colors vary across the canvas, so also where
    /// that is, the theme, and what the state's tint does to a second color.
    colors: Colors,
    at: Option<(usize, usize, usize, Rgb, String)>,
    /// What's behind the bars.
    rest: Rgb,
    panel: bool,
}

/// A position's cells, row by row.
type Drawn = Rc<[Option<Cell>]>;

/// Drawings kept per position: every pulse level (`scene::PULSE_LEVELS`),
/// plus a few at rest and with the bars hidden, least recently used first.
const KEPT: usize = crate::scene::PULSE_LEVELS as usize + 4;

thread_local! {
    /// By position in the display.
    static DRAWN: RefCell<Vec<Vec<(Key, Drawn)>>> = const { RefCell::new(Vec::new()) };
}

/// Draw the display with each position's bars as `turns` has them.
fn draw_turns(sc: &Scene, l: &Layout, f: &mut Frame, turns: impl Fn(&Slot) -> Turns) {
    let st = l.style;
    if st.panel {
        for k in 0..l.w * l.h {
            let (cx, cy) = (k % l.w, k / l.w);
            let side = cx == 0 || cx + 1 == l.w;
            let px = |edge: bool| Some(if side || edge { RIM } else { PANEL });
            let (x, y) = sc.pos(cy * sc.tw() + l.dx + cx);
            f.set(x, y, encode(px(cy == 0), px(cy + 1 == l.h)));
        }
    }
    let uniform = matches!(st.tint, Tint::Paint | Tint::ThemeSolid);
    DRAWN.with_borrow_mut(|drawn| {
        drawn.resize_with(l.slots.len(), Vec::new);
        for (slot, cache) in l.slots.iter().zip(drawn) {
            let first = slot.y * sc.tw() + l.dx + slot.x;
            let hidden = slot.face == Face::Colon && st.blink && sc.blink_dark;
            let key = Key {
                face: slot.face,
                s: l.s,
                turns: if hidden { [0; 16] } else { turns(slot) },
                colors: sc.flip_colors(first),
                at: (!uniform).then(|| {
                    let gray = sc.tint(Rgb(128, 128, 128));
                    (first, sc.tw(), sc.th(), gray, sc.theme.name.clone())
                }),
                rest: sc.flip_rest(),
                panel: st.panel,
            };
            // Drifting colors are new each frame: not worth keeping.
            let keep = st.tint != Tint::ThemeHeavy;
            let hit = cache.iter().position(|(k, _)| keep && *k == key);
            let cells = if let Some(k) = hit {
                let entry = cache.remove(k);
                let cells = Rc::clone(&entry.1);
                cache.push(entry);
                cells
            } else {
                let cells: Drawn = render(sc, slot, first, &key, uniform).into();
                if keep {
                    if cache.len() >= KEPT {
                        cache.remove(0);
                    }
                    cache.push((key, Rc::clone(&cells)));
                }
                cells
            };
            for (k, &cell) in cells.iter().enumerate() {
                let (x, y) = sc.pos(first + k / slot.w * sc.tw() + k % slot.w);
                f.set(x, y, cell);
            }
        }
    });
}

/// A position's cells, its first at cell `first` of the canvas. `uniform`:
/// the colors in `key` are every cell's.
fn render(sc: &Scene, slot: &Slot, first: usize, key: &Key, uniform: bool) -> Vec<Option<Cell>> {
    let (w, h) = (slot.w, BOX_H * key.s);
    // How much of each pixel paint and backs cover, and how the paint is lit.
    let mut paint = vec![(0.0f32, 1.0f32); w * h];
    let mut back = vec![0.0f32; w * h];
    for (bar, &t) in shapes(slot.face, key.s).bars.iter().zip(&key.turns) {
        // Steps from flat, on whichever side shows.
        let k = usize::from(t.min(STEPS - t));
        let Some(cover) = bar.get(k) else { continue };
        for &(p, c) in cover {
            if t < STEPS / 2 {
                back[p] = back[p].max(c);
            } else if c > paint[p].0 {
                paint[p] = (c, SHADE[k]);
            }
        }
    }
    let rest = rgbf(key.rest);
    let pixel = |p: usize, colors: &Colors| {
        let (c, shade) = paint[p];
        let col = mix(rest, colors.back, back[p]);
        let col = mix(col, colors.paint.scale(shade), c);
        // Where nothing shows, the terminal's own background (maybe transparent) does.
        let shows = key.panel || col.iter().zip(rest).any(|(a, b)| (a - b).abs() >= 4.0);
        shows.then(|| to_rgb(col))
    };
    (0..w * h / 2)
        .map(|k| {
            let (cx, cy) = (k % w, k / w);
            let p = 2 * cy * w + cx;
            if paint[p].0 + paint[p + w].0 + back[p] + back[p + w] == 0.0 && !key.panel {
                return None;
            }
            let colors = if uniform {
                key.colors
            } else {
                sc.flip_colors(first + cy * sc.tw() + cx)
            };
            encode(pixel(p, &colors), pixel(p + w, &colors))
        })
        .collect()
}

/// Character by character, every bar turns to show its paint and back to
/// leave the time, like a real display testing itself.
struct SegmentSweep;

/// How long the bars of a character take to turn, one way, and stay.
const SWEEP_TURN: f32 = 0.32;
const SWEEP_HOLD: f32 = 0.12;
/// The delay from one character to the next, and at most from first to last.
const SWEEP_STAGGER: f32 = 0.12;
const SWEEP_SPREAD: f32 = 0.8;

/// How long `segmentsweep` runs at most.
pub const SWEEP_MAX: f32 = 2.0 * SWEEP_TURN + SWEEP_HOLD + SWEEP_SPREAD;

/// Delay between characters, squeezed so many still fit `SWEEP_MAX`.
fn sweep_stagger(slots: usize) -> f32 {
    SWEEP_STAGGER.min(SWEEP_SPREAD / slots.saturating_sub(1).max(1) as f32)
}

pub fn segment_sweep() -> Box<dyn Effect> {
    Box::new(SegmentSweep)
}

impl Effect for SegmentSweep {
    fn draw(&mut self, sc: &Scene, t: f32, f: &mut Frame) -> bool {
        let Some(l) = &sc.t.flip else {
            // Only the flip display has bars to turn.
            sc.draw_settled(f);
            return true;
        };
        let stagger = sweep_stagger(l.slots.len());
        let steps = f32::from(STEPS + STAGGER);
        draw_turns(sc, l, f, |slot| {
            // Left to right, all lines of a done-text at once.
            let before = l.slots.iter().filter(|o| o.y == slot.y && o.x < slot.x).count();
            let t = t - before as f32 * stagger;
            let up = (t / SWEEP_TURN).clamp(0.0, 1.0);
            let down = ((t - SWEEP_TURN - SWEEP_HOLD) / SWEEP_TURN).clamp(0.0, 1.0);
            let [up, down] = [up, down].map(|v| (v * steps).round() as u8);
            // From wherever the bars are, so a digit may tick meanwhile.
            let own = if sc.tick_fx { slot.turns(sc.now) } else { slot.settled() };
            std::array::from_fn(|k| {
                let [up, down] = [up, down].map(|p| p.saturating_sub(late(k)).min(STEPS));
                own[k] + (STEPS - own[k]) * (up - down) / STEPS
            })
        });
        sc.draw_title(f);
        t >= l.slots.len().saturating_sub(1) as f32 * stagger + 2.0 * SWEEP_TURN + SWEEP_HOLD
    }

    fn draws_display(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scene::Target, theme};

    /// A 160 x 45 screen showing `target`, at `now`.
    fn scene<'a>(target: &'a Target, themes: &'a [theme::Theme], now: f64) -> Scene<'a> {
        Scene {
            t: target,
            ox: 1,
            oy: 1,
            sw: 160,
            sh: 45,
            theme: &themes[0],
            now,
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

    fn target(text: &str, style: Style) -> Target {
        let mut t = Target::empty();
        t.update(glyphs(text, 158, 43, style, false).expect("fits"), 0.0, usize::MAX);
        t
    }

    fn frame(draw: impl FnOnce(&mut Frame)) -> Frame {
        let mut f = Frame::new(160, 45);
        draw(&mut f);
        f
    }

    #[test]
    fn only_the_bars_that_differ_turn() {
        let mut t = target("24:51", Style::default());
        t.update(
            glyphs("24:50", 158, 43, Style::default(), false).expect("fits"),
            5.0,
            usize::MAX,
        );
        let l = t.flip.as_ref().expect("flip");
        for (n, slot) in l.slots.iter().enumerate() {
            let (mid, end) = (slot.turns(5.0 + TURN / 2.0), slot.turns(5.0 + TICK_FX));
            assert_eq!(end, slot.settled(), "position {n} rests before the screen does");
            for (k, &turn) in mid.iter().enumerate() {
                let turning = !matches!(turn, 0 | STEPS);
                let differs = (slot.prev ^ slot.mask) >> k & 1 == 1;
                assert!(differs || !turning, "position {n}, bar {k}");
            }
            assert_eq!(mid != end, n == 4, "position {n}");
        }
        // Without the tick effect it switches at once.
        let themes = theme::builtin();
        let still = Scene {
            tick_fx: false,
            ..scene(&t, &themes, 5.0)
        };
        let rest = scene(&t, &themes, 9.0);
        assert!(frame(|f| draw(&still, l, f, true)) == frame(|f| draw(&rest, l, f, true)));
        assert!(t.ticking(5.0 + TURN), "drawn at the full rate while bars turn");
    }

    #[test]
    fn fractions_switch_at_once() {
        let mut t = target("0:05.1", Style::default());
        let g = glyphs("0:05.2", 158, 43, Style::default(), false).expect("fits");
        t.update(g, 5.0, 4);
        let l = t.flip.as_ref().expect("flip");
        assert!(l.slots.iter().all(|s| s.turns(5.0) == s.settled()));
    }

    #[test]
    fn the_cache_draws_what_a_fresh_drawing_does() {
        let themes = theme::builtin();
        for tint in [Tint::Paint, Tint::Theme, Tint::ThemeSolid, Tint::ThemeHeavy] {
            let t = target(
                "24:59",
                Style {
                    tint,
                    ..Style::default()
                },
            );
            let l = t.flip.as_ref().expect("flip");
            // Going through every look twice: drawn, then from the cache (all fit in it).
            let looks = [(0.0, 0.0, true), (0.5, 0.0, true), (0.0, 0.7, true), (0.0, 0.0, false)];
            let cached: Vec<Frame> = looks
                .iter()
                .chain(&looks)
                .map(|&(pulse, urgency, lit)| {
                    let sc = Scene {
                        urgency,
                        pulse,
                        ..scene(&t, &themes, 3.0)
                    };
                    frame(|f| draw(&sc, l, f, lit))
                })
                .collect();
            for (n, &(pulse, urgency, lit)) in looks.iter().enumerate() {
                DRAWN.with_borrow_mut(Vec::clear);
                let sc = Scene {
                    urgency,
                    pulse,
                    ..scene(&t, &themes, 3.0)
                };
                let fresh = frame(|f| draw(&sc, l, f, lit));
                assert!(cached[n] == fresh && cached[n + looks.len()] == fresh, "{tint:?} {n}");
            }
            assert!(cached[0] != cached[1] && cached[0] != cached[2] && cached[0] != cached[3]);
        }
    }

    #[test]
    fn hidden_bars_stand_apart_from_painted_ones() {
        let themes = theme::builtin();
        let lum = |c: Rgb| rgbf(c).iter().sum::<f32>() / 3.0;
        for rest in [Rgb(12, 12, 12), Rgb(244, 244, 240)] {
            for unlit in [0.0, 0.3, 1.0] {
                let t = target(
                    "8",
                    Style {
                        unlit,
                        ..Style::default()
                    },
                );
                let c = Scene {
                    rest,
                    ..scene(&t, &themes, 3.0)
                }
                .flip_colors(0);
                let (paint, back) = ((lum(c.paint) - lum(rest)).abs(), (lum(c.back) - lum(rest)).abs());
                assert!(paint > back + 15.0, "{rest:?} {unlit}: paint {paint}, back {back}");
                assert_eq!(back > 4.0, unlit > 0.0, "{rest:?} {unlit}: back {back}");
            }
        }
    }

    #[test]
    fn bars_are_whole_pixels_and_mirrored() {
        for face in [Face::Seg16, Face::Seg7] {
            for s in MIN_S..=24 {
                let (w, h) = ((GLYPH_W + 1) * s, BOX_H * s);
                let sh = shapes(face, s);
                let mut all = vec![0.0f32; w * h];
                for (k, bar) in sh.bars.iter().enumerate() {
                    assert!(bar[0].iter().all(|&(p, _)| p < w * h));
                    for &(p, c) in &bar[0] {
                        all[p] = all[p].max(c);
                    }
                    // Turning, a bar gets thinner (a first step under a quarter pixel
                    // may not show); it never vanishes before it's edge-on.
                    let area = |k: usize| bar[k].iter().map(|c| c.1).sum::<f32>();
                    assert!(
                        (1..4).all(|k| area(k) <= area(k - 1)) && area(3) < area(0) * 0.7 && area(3) > 0.0,
                        "{face:?} {s}: bar {k}"
                    );
                }
                // Across the upper left bar's middle: full pixels or nothing.
                let y = 9 * s / 4;
                let row = &all[y * w..y * w + s];
                assert!(row.iter().all(|&c| c.min(1.0 - c) < 1e-6), "{face:?} {s}: {row:?}");
                for (p, &c) in all.iter().enumerate() {
                    let m = p / w * w + w - 1 - p % w;
                    // Samples on an edge may fall on either side.
                    assert!((c - all[m]).abs() < 0.26, "{face:?} {s}: pixel {p}: {c} and {}", all[m]);
                }
            }
        }
    }

    #[test]
    fn it_fits_or_leaves_it_to_another_font() {
        for (w, h) in [(78, 22), (120, 30), (200, 60), (300, 90)] {
            for look in [Look::Segment, Look::Mixed] {
                for panel in [false, true] {
                    for (text, wrap) in [("24:59", false), ("1:24:59", false), ("TIME FOR A BREAK", true)] {
                        let st = Style {
                            look,
                            panel,
                            ..Style::default()
                        };
                        if let Some(g) = glyphs(text, w, h, st, wrap) {
                            assert!(g.w <= w && g.h <= h, "{text} {w}x{h}: {}x{}", g.w, g.h);
                            assert_eq!((g.chars.len(), g.owner.len()), (g.w * g.h, g.w * g.h));
                        }
                    }
                }
            }
        }
        let fits = |w, h| glyphs("24:59", w, h, Style::default(), false).is_some();
        assert!(fits(78, 22), "an 80-column terminal");
        assert!(!fits(60, 22) && !fits(78, 11));
        // The housing goes before the font does.
        let housed = |w, h| {
            let style = Style {
                panel: true,
                ..Style::default()
            };
            let g = glyphs("24:59", w, h, style, false)?;
            Some(g.flip.expect("flip").style.panel)
        };
        assert_eq!(housed(82, 22), Some(true));
        assert_eq!(housed(78, 22), Some(false));
        assert_eq!(housed(60, 22), None);
    }

    #[test]
    fn an_effect_ends_close_to_the_display_at_rest() {
        let themes = theme::builtin();
        for (text, look) in [
            ("24:59", Look::Segment),
            ("24:59", Look::Mixed),
            ("KXMWZ", Look::Segment),
        ] {
            let t = target(
                text,
                Style {
                    look,
                    ..Style::default()
                },
            );
            let sc = scene(&t, &themes, 3.0);
            let l = t.flip.as_ref().expect("flip");
            let rest = frame(|f| sc.draw_settled(f));
            let end = frame(|f| under_effect(&sc, l, f, |f| sc.draw_cells(f, 0)));
            // Only tips and slanted edges are soft at rest.
            let lum = |c: Option<Rgb>| rgbf(c.unwrap_or(sc.rest)).iter().sum::<f32>();
            let (mut off, mut lit) = (0.0, 0.0);
            for (x, y) in (0..45).flat_map(|y| (0..160).map(move |x| (x, y))) {
                for (p, q) in halves(end.get(x, y)).into_iter().zip(halves(rest.get(x, y))) {
                    off += (lum(p) - lum(q)).abs();
                    lit += (lum(q) - lum(None)).abs();
                }
            }
            assert!(off < lit * 0.2, "{text} {look:?}: {off} of {lit} off");
        }
    }

    #[test]
    fn the_sweep_shows_every_bar_and_ends_at_rest() {
        let themes = theme::builtin();
        let t = target("24:59", Style::default());
        let sc = scene(&t, &themes, 3.0);
        let rest = frame(|f| sc.draw_settled(f));
        let all = target("88:88", Style::default());
        let l = all.flip.as_ref().expect("flip");
        let full = frame(|f| draw_turns(&scene(&all, &themes, 3.0), l, f, |_| [STEPS; 16]));
        let mut fx = segment_sweep();
        assert!(frame(|f| assert!(!fx.draw(&sc, 0.0, f))) == rest);
        assert!(frame(|f| assert!(fx.draw(&sc, SWEEP_MAX, f))) == rest);
        // The first position with all its bars painted, the last not yet.
        let mid = frame(|f| assert!(!fx.draw(&sc, SWEEP_TURN + SWEEP_HOLD / 2.0, f)));
        let l = t.flip.as_ref().expect("flip");
        let same = |slot: &Slot, a: &Frame, b: &Frame| {
            (0..slot.w * BOX_H * l.s / 2).all(|k| {
                let (x, y) = sc.pos((slot.y + k / slot.w) * sc.tw() + slot.x + k % slot.w);
                a.get(x, y) == b.get(x, y)
            })
        };
        assert!(same(&l.slots[0], &mid, &full));
        assert!(!same(&l.slots[4], &mid, &full));
    }
}
