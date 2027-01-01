//! Segment characters: which bars of a 16- or 7-segment display a character
//! shows, the bars' shapes, and how much of each pixel a shape covers. Shared
//! by the fonts made of segments (the VFD, the flip display); how the bars
//! are lit or painted is up to each.

pub type Pt = (f32, f32);

/// A character's width in pitches (a fifth of its width); it is 7 high.
pub const GLYPH_W: usize = 5;

/// How a display's bars are cut, in pitches.
#[derive(Clone, Copy)]
pub struct Bars {
    /// Thickness.
    pub t: f32,
    /// The gap where bars meet.
    pub gap: f32,
    /// Horizontal width of the 16-segment diagonals.
    pub diag: f32,
}

/// Up to this many pixels a pitch, a 7-segment digit's side bars should meet
/// in the middle with flat ends (`joined`): two pointed ends left a dark
/// notch across a `0` there.
pub const JOINED_SEG7_S: usize = 4;
/// The seam between those flat ends, in pixels: a dimmer row, never a gap.
const JOIN_SEAM: f32 = 0.5;
/// Supersampling per pixel side, for smooth edges.
pub const SS: usize = 4;

/// The 16 segments: top and bottom bars in halves (`a1 a2`, `d1 d2`, left
/// to right), the sides (`b c` right, `e f` left, upper and lower), the
/// middle bar in halves (`g1 g2`), the center verticals (`i` upper, `l`
/// lower) and the diagonals (`h j` upper left and right, `k m` lower).
const SEG16: [&str; 16] = [
    "a1", "a2", "b", "c", "d1", "d2", "e", "f", "g1", "g2", "h", "i", "j", "k", "l", "m",
];

/// The segments lit for `c`, letters in capitals (a 16-segment display has no others).
#[rustfmt::skip]
pub fn seg16(c: char) -> Option<u16> {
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

/// 7-segment digits: bit `k` lights the bar `k` of `seg7_polys`.
pub const SEG7: [u8; 10] = [0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x07, 0x7F, 0x6F];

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

/// A diagonal from (`x0`, `y0`) down to (`x1`, `y1`), `w` across.
fn diag(x0: f32, y0: f32, x1: f32, y1: f32, w: f32) -> Vec<Pt> {
    if x1 > x0 {
        vec![(x0, y0), (x0 + w, y0), (x1, y1), (x1 - w, y1)]
    } else {
        vec![(x0 - w, y0), (x0, y0), (x1 + w, y1), (x1, y1)]
    }
}

/// The 16 segments built as `bars`, in `SEG16` order, every bar on `grid` alike (`on_grid`).
pub fn seg16_polys(bars: Bars, grid: Grid) -> Vec<Vec<Pt>> {
    let Bars { t, gap: g, diag: w } = bars;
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
        diag(lx.0, uy.0, lx.1, uy.1, w),
        vbar(xc, yt + g, ym - g, t),
        diag(rx.1, uy.0, rx.0, uy.1, w),
        diag(lx.1, ly.0, lx.0, ly.1, w),
        vbar(xc, ym + g, yb - g, t),
        diag(rx.0, ly.0, rx.1, ly.1, w),
    ]
}

/// What segment bars are placed on: half-block pixels or braille dots, so
/// many a pitch.
#[derive(Clone, Copy)]
pub enum Grid {
    Pixels(usize),
    /// Pixels, with bars an even number of whole ones thick: hard edges, and
    /// characters that are mirrored exactly.
    Crisp(usize),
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
    const EPS: f32 = 1e-3;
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
        // Centered on an edge, an even bar covers whole pixels.
        Grid::Crisp(s) => (s, 0.5, 0.0),
        Grid::Dots(b) => {
            // Dots lit across: centered on a dot, or between two.
            let w = t * b as f32;
            let (middle, edge) = (1.0 + 2.0 * (w / 2.0).floor(), 2.0 * (w / 2.0 + 0.5).floor());
            let on_edge = edge >= 1.0 && (edge - w).abs() < (middle - w).abs();
            (b, 0.0, if on_edge { 0.0 } else { 0.5 })
        }
    };
    let nf = n as f32;
    let crisp = matches!(grid, Grid::Crisp(_));
    move |v: f32| {
        let at = (v + shift) * nf - off;
        // Crisp bars halfway between two pixels go inward on both sides
        // (`EPS`: halfway may come out a hair less).
        let on = match crisp {
            true if v > 1.0 => (at - 0.5 - EPS).ceil(),
            true => (at + EPS).round(),
            false => at.round(),
        };
        (on + off) / nf - shift
    }
}

/// The 7 segments built as `bars`, `a` to `g`; with `joined`, the side bars end flat in the
/// middle and meet there. Every bar on `grid` alike (`on_grid`). Their
/// centerlines fall on the middle of dots 0, 3 and 6 down and 0 and 4
/// across, so in braille a dot to a pitch they come out as a dot-matrix
/// 7-segment digit.
pub fn seg7_polys(bars: Bars, joined: bool, grid: Grid) -> Vec<Vec<Pt>> {
    let Bars { t, gap: g, .. } = bars;
    let center = on_grid(t, grid);
    let (xl, xr) = (center(t / 2.0), center(GLYPH_W as f32 - t / 2.0));
    let (yt, ym, yb) = (center(t / 2.0), center(3.5), center(7.0 - t / 2.0));
    let small = match grid {
        Grid::Pixels(s) | Grid::Crisp(s) if joined => Some(s),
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

/// Whether `p` is inside the convex polygon `poly` (either winding).
pub fn inside(p: Pt, poly: &[Pt]) -> bool {
    let (mut pos, mut neg) = (false, false);
    for (k, &a) in poly.iter().enumerate() {
        let b = poly[(k + 1) % poly.len()];
        let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        pos |= cross > 0.0;
        neg |= cross < 0.0;
    }
    !(pos && neg)
}

/// Calls `cover` with each pixel of `w` x `h` that the convex polygon `poly`
/// (in pixels) may touch, and how much of it the polygon covers.
pub fn coverage(poly: &[Pt], w: usize, h: usize, mut cover: impl FnMut(usize, usize, f32)) {
    let span = |v: fn(&Pt) -> f32| {
        poly.iter()
            .map(v)
            .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p), b.max(p)))
    };
    let ((x0, x1), (y0, y1)) = (span(|p| p.0), span(|p| p.1));
    for y in y0.floor() as usize..(y1.ceil() as usize).min(h) {
        for x in x0.floor() as usize..(x1.ceil() as usize).min(w) {
            let n = (0..SS * SS)
                .filter(|k| {
                    let p = (
                        x as f32 + ((k % SS) as f32 + 0.5) / SS as f32,
                        y as f32 + ((k / SS) as f32 + 0.5) / SS as f32,
                    );
                    inside(p, poly)
                })
                .count();
            if n > 0 {
                cover(x, y, n as f32 / (SS * SS) as f32);
            }
        }
    }
}
