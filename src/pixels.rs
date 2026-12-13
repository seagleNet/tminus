//! Cells as two pixels each: half blocks for the fonts made of pixels
//! (block letters, nixie wires, the VFD), the colored cells nixie tubes and
//! the VFD draw (`▀` with the upper pixel as foreground, the lower as
//! background), and the crossfade from an effect's last frame back to rest.

use crate::{
    scene::Scene,
    term::{Cell, Frame},
    theme::Rgb,
};

/// The half block lighting the upper pixel (`top`) and the lower one.
pub fn block(top: bool, bottom: bool) -> char {
    match (top, bottom) {
        (true, true) => '█',
        (true, false) => '▀',
        (false, true) => '▄',
        (false, false) => ' ',
    }
}

/// Which pixels a half block `▀▄█` lights, upper and lower (`None` for
/// anything else, a space too).
pub fn blocks(ch: char) -> Option<[bool; 2]> {
    match ch {
        '▀' => Some([true, false]),
        '▄' => Some([false, true]),
        '█' => Some([true, true]),
        _ => None,
    }
}

/// After an effect, the tubes or the VFD cross over to rest in this long.
pub const REST_FADE: f64 = 0.6;

/// After an effect, blend the clock at rest (in `f`, nothing else drawn
/// yet) from the effect's last frame (`from`, likewise), over the whole
/// screen: wires, glass and whatever else it left. Its symbols fade out over
/// the first half.
pub fn crossfade(sc: &Scene, from: &Frame, f: &mut Frame) {
    if (from.w, from.h) != (f.w, f.h) {
        return;
    }
    let k = sc.rest_k;
    let mix = |a, b| blend(a, b, k, sc.rest);
    let (w, h) = (f.w, f.h);
    for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
        let (was, now) = (from.get(x, y), f.get(x, y));
        // Text and braille at rest (a title, a small VFD) aren't pixels: they show as they are.
        if was == now || now.is_some_and(|c| !"▀▄█ ".contains(c.ch)) {
            continue;
        }
        let (a, b) = (halves(was), halves(now));
        let (top, bottom) = (mix(a[0], b[0]), mix(a[1], b[1]));
        f.set(
            x,
            y,
            match was.filter(|c| !"▀▄█ ".contains(c.ch)) {
                Some(g) if k < 0.5 => Some(Cell {
                    fg: g.fg.lerp(bottom.or(top).unwrap_or(sc.rest), k * 2.0),
                    bg: behind(top, bottom),
                    ..g
                }),
                _ => encode(top, bottom),
            },
        );
    }
}

/// The background of a symbol over pixels `top` and `bottom`: both, mixed
/// (one cell has one), or none if either is empty, so it doesn't paint a
/// block outside the glass.
pub fn behind(top: Option<Rgb>, bottom: Option<Rgb>) -> Option<Rgb> {
    Some(top?.lerp(bottom?, 0.5))
}

/// A cell's upper and lower pixel (`None`: nothing drawn there).
pub fn halves(c: Option<Cell>) -> [Option<Rgb>; 2] {
    match c {
        None => [None, None],
        Some(c) => match c.ch {
            '▀' => [Some(c.fg), c.bg],
            '▄' => [c.bg, Some(c.fg)],
            '█' => [Some(c.fg); 2],
            _ => [c.bg; 2],
        },
    }
}

/// A cell showing pixels `top` and `bottom`.
pub fn encode(top: Option<Rgb>, bottom: Option<Rgb>) -> Option<Cell> {
    match (top, bottom) {
        (Some(t), b) => Some(Cell {
            ch: '▀', fg: t, bg: b
        }),
        (None, Some(b)) => Some(Cell {
            ch: '▄',
            fg: b,
            bg: None,
        }),
        (None, None) => None,
    }
}

/// Pixel `a` blended towards `b` by `k`. One drawn on one side only stays
/// empty (the terminal's own background, maybe transparent) until it shows.
pub fn blend(a: Option<Rgb>, b: Option<Rgb>, k: f32, rest: Rgb) -> Option<Rgb> {
    if k >= 1.0 {
        return b;
    }
    let c = a.unwrap_or(rest).lerp(b.unwrap_or(rest), k);
    let shows = c.0.abs_diff(rest.0).max(c.1.abs_diff(rest.1)).max(c.2.abs_diff(rest.2)) > 2;
    ((a.is_some() && b.is_some()) || (a.or(b).is_some() && shows)).then_some(c)
}
