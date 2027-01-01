//! Big-text fonts for the clock face.

/// Marks a cell that belongs to no input character (gaps between glyphs).
pub const NO_OWNER: usize = usize::MAX;

/// A rendered block of text: `w * h` chars, row-major.
pub struct Glyphs {
    pub w: usize,
    pub h: usize,
    pub chars: Vec<char>,
    /// For each cell, the index of the input character it was drawn from.
    pub owner: Vec<usize>,
    /// The tubes, for the nixie font: the clock's, and the title's under it.
    pub nixie: Option<crate::nixie::Layout>,
    pub nixie_title: Option<crate::nixie::Layout>,
    /// The display, for the VFD font: the clock's, and the title's under it.
    pub vfd: Option<crate::vfd::Layout>,
    pub vfd_title: Option<crate::vfd::Layout>,
    /// The clock's display, for the flip-segment font (its titles are block letters).
    pub flip: Option<crate::flip::Layout>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum FontKind {
    /// Pick the biggest font that fits.
    Auto,
    /// figlet ANSI Shadow style, 6 rows.
    Shadow,
    /// Half-block pixel font, scaled up to fill the screen.
    Block,
    /// Plain text.
    Plain,
    /// Nixie tubes (see the nixie options).
    Nixie,
    /// A vacuum fluorescent display, like an AV receiver's (see the VFD options).
    Vfd,
    /// Painted segments that turn to show or hide (see the flip-segment options).
    FlipSegment,
}

// ANSI Shadow digits. Each row of a glyph has the same width.
const SHADOW: [[&str; 6]; 18] = [
    [
        " ██████╗ ",
        "██╔═████╗",
        "██║██╔██║",
        "████╔╝██║",
        "╚██████╔╝",
        " ╚═════╝ ",
    ],
    [" ██╗", "███║", "╚██║", " ██║", " ██║", " ╚═╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", "██╔═══╝ ", "███████╗", "╚══════╝"],
    ["██████╗ ", "╚════██╗", " █████╔╝", " ╚═══██╗", "██████╔╝", "╚═════╝ "],
    ["██╗  ██╗", "██║  ██║", "███████║", "╚════██║", "     ██║", "     ╚═╝"],
    ["███████╗", "██╔════╝", "███████╗", "╚════██║", "███████║", "╚══════╝"],
    [
        " ██████╗ ",
        "██╔════╝ ",
        "███████╗ ",
        "██╔═══██╗",
        "╚██████╔╝",
        " ╚═════╝ ",
    ],
    ["███████╗", "╚════██║", "    ██╔╝", "   ██╔╝ ", "   ██║  ", "   ╚═╝  "],
    [" █████╗ ", "██╔══██╗", "╚█████╔╝", "██╔══██╗", "╚█████╔╝", " ╚════╝ "],
    [" █████╗ ", "██╔══██╗", "╚██████║", " ╚═══██║", " █████╔╝", " ╚════╝ "],
    ["   ", "██╗", "╚═╝", "██╗", "╚═╝", "   "],
    ["   ", "   ", "   ", "   ", "██╗", "╚═╝"],
    // Unit letters for days / hours / minutes (`2d 03:04:05`, `1h 05m`), and a space.
    ["██████╗ ", "██╔══██╗", "██║  ██║", "██║  ██║", "██████╔╝", "╚═════╝ "],
    ["██╗  ██╗", "██║  ██║", "███████║", "██╔══██║", "██║  ██║", "╚═╝  ╚═╝"],
    [
        "███╗   ███╗",
        "████╗ ████║",
        "██╔████╔██║",
        "██║╚██╔╝██║",
        "██║ ╚═╝ ██║",
        "╚═╝     ╚═╝",
    ],
    ["  ", "  ", "  ", "  ", "  ", "  "],
    // AM / PM of a 12h `--clock`.
    [" █████╗ ", "██╔══██╗", "███████║", "██╔══██║", "██║  ██║", "╚═╝  ╚═╝"],
    ["██████╗ ", "██╔══██╗", "██████╔╝", "██╔═══╝ ", "██║     ", "╚═╝     "],
];
/// Digits are padded to this width so the clock doesn't jitter as they change.
const SHADOW_DIGIT_W: usize = 9;

/// 3x5 pixel bitmap for the block font (digits, clock punctuation and, for
/// titles, A-Z plus a little punctuation). Glyphs are 1-3 pixels wide.
#[rustfmt::skip]
fn pixels(c: char) -> Option<[&'static str; 5]> {
    Some(match c.to_ascii_uppercase() {
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '1' => ["##.", ".#.", ".#.", ".#.", "###"],
        '2' => ["###", "..#", "###", "#..", "###"],
        '3' => ["###", "..#", ".##", "..#", "###"],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "###", "..#", "###"],
        '6' => ["###", "#..", "###", "#.#", "###"],
        '7' => ["###", "..#", "..#", "..#", "..#"],
        '8' => ["###", "#.#", "###", "#.#", "###"],
        '9' => ["###", "#.#", "###", "..#", "###"],
        ':' => [".", "#", ".", "#", "."],
        '.' => [".", ".", ".", ".", "#"],
        'A' => [".#.", "#.#", "###", "#.#", "#.#"],
        'B' => ["##.", "#.#", "##.", "#.#", "##."],
        'C' => [".##", "#..", "#..", "#..", ".##"],
        'D' => ["##.", "#.#", "#.#", "#.#", "##."],
        'E' => ["###", "#..", "##.", "#..", "###"],
        'F' => ["###", "#..", "##.", "#..", "#.."],
        'G' => [".##", "#..", "#.#", "#.#", ".##"],
        'H' => ["#.#", "#.#", "###", "#.#", "#.#"],
        'I' => ["###", ".#.", ".#.", ".#.", "###"],
        'J' => ["..#", "..#", "..#", "#.#", ".#."],
        'K' => ["#.#", "#.#", "##.", "#.#", "#.#"],
        'L' => ["#..", "#..", "#..", "#..", "###"],
        'M' => ["#.#", "###", "###", "#.#", "#.#"],
        'N' => ["##.", "#.#", "#.#", "#.#", "#.#"],
        'O' => [".#.", "#.#", "#.#", "#.#", ".#."],
        'P' => ["##.", "#.#", "##.", "#..", "#.."],
        'Q' => [".#.", "#.#", "#.#", "##.", ".##"],
        'R' => ["##.", "#.#", "##.", "#.#", "#.#"],
        'S' => [".##", "#..", ".#.", "..#", "##."],
        'T' => ["###", ".#.", ".#.", ".#.", ".#."],
        'U' => ["#.#", "#.#", "#.#", "#.#", "###"],
        'V' => ["#.#", "#.#", "#.#", "#.#", ".#."],
        'W' => ["#.#", "#.#", "###", "###", "#.#"],
        'X' => ["#.#", "#.#", ".#.", "#.#", "#.#"],
        'Y' => ["#.#", "#.#", ".#.", ".#.", ".#."],
        'Z' => ["###", "..#", ".#.", "#..", "###"],
        ' ' => ["..", "..", "..", "..", ".."],
        '-' => ["...", "...", "###", "...", "..."],
        '+' => ["...", ".#.", "###", ".#.", "..."],
        '/' => ["..#", "..#", ".#.", "#..", "#.."],
        '!' => ["#", "#", "#", ".", "#"],
        '?' => ["###", "..#", ".#.", "...", ".#."],
        ',' => [".", ".", ".", "#", "#"],
        '\'' => ["#", "#", ".", ".", "."],
        _ => return None,
    })
}

/// True if every char of `text` is in the shadow font.
pub fn shadow_supports(text: &str) -> bool {
    text.chars().all(|c| glyph_index(c).is_some())
}

/// True if every char of `text` can be drawn with the block font.
pub fn block_supports(text: &str) -> bool {
    text.chars().all(|c| pixels(c).is_some())
}

fn glyph_index(c: char) -> Option<usize> {
    match c {
        '0'..='9' => Some(c as usize - '0' as usize),
        ':' => Some(10),
        '.' => Some(11),
        'd' | 'D' => Some(12),
        'h' | 'H' => Some(13),
        'm' | 'M' => Some(14),
        ' ' => Some(15),
        'a' | 'A' => Some(16),
        'p' | 'P' => Some(17),
        _ => None,
    }
}

pub fn shadow(text: &str) -> Glyphs {
    let mut rows: Vec<Vec<(char, usize)>> = vec![Vec::new(); 6];
    for (n, c) in text.chars().enumerate() {
        let Some(g) = glyph_index(c) else { continue };
        let gw = SHADOW[g][0].chars().count();
        let pad_w = if g < 10 { SHADOW_DIGIT_W } else { gw };
        let left = (pad_w - gw) / 2;
        for (r, row) in rows.iter_mut().enumerate() {
            if n > 0 {
                row.push((' ', NO_OWNER));
            }
            row.extend(std::iter::repeat_n((' ', n), left));
            row.extend(SHADOW[g][r].chars().map(|ch| (ch, n)));
            row.extend(std::iter::repeat_n((' ', n), pad_w - gw - left));
        }
    }
    from_rows(&rows)
}

/// Width in columns of `text` in the block font at the given scale.
pub fn block_width(text: &str, scale: usize) -> usize {
    let px: usize =
        text.chars().filter_map(pixels).map(|g| g[0].len()).sum::<usize>() + text.chars().count().saturating_sub(1);
    px * scale
}

pub fn block_height(scale: usize) -> usize {
    (5 * scale).div_ceil(2)
}

pub fn block(text: &str, scale: usize) -> Glyphs {
    let scale = scale.max(1);
    // Build the pixel bitmap with 1px gaps between glyphs.
    let mut px: Vec<Vec<bool>> = vec![Vec::new(); 5];
    let mut px_owner = Vec::new();
    for (n, c) in text.chars().enumerate() {
        let Some(g) = pixels(c) else { continue };
        if n > 0 {
            px_owner.push(NO_OWNER);
        }
        px_owner.extend(std::iter::repeat_n(n, g[0].len()));
        for (r, row) in px.iter_mut().enumerate() {
            if n > 0 {
                row.push(false);
            }
            row.extend(g[r].chars().map(|ch| ch == '#'));
        }
    }
    let pw = px[0].len() * scale;
    let ph = 5 * scale;
    let get = |x: usize, y: usize| y < ph && px[y / scale][x / scale];
    let h = block_height(scale);
    let mut chars = Vec::with_capacity(pw * h);
    let mut owner = Vec::with_capacity(pw * h);
    for r in 0..h {
        for x in 0..pw {
            chars.push(crate::pixels::block(get(x, 2 * r), get(x, 2 * r + 1)));
            owner.push(px_owner[x / scale]);
        }
    }
    Glyphs {
        w: pw,
        h,
        chars,
        owner,
        nixie: None,
        nixie_title: None,
        vfd: None,
        vfd_title: None,
        flip: None,
    }
}

/// One line of text. Double-width chars take two cells (the second is a
/// placeholder); zero-width and control chars are dropped.
pub fn plain(text: &str) -> Glyphs {
    use unicode_width::UnicodeWidthChar;
    let mut row = Vec::new();
    for (i, c) in text.chars().enumerate() {
        match c.width() {
            Some(1) => row.push((c, i)),
            Some(2) => row.extend([(c, i), (crate::term::WIDE_TAIL, i)]),
            _ => {}
        }
    }
    from_rows(&[row])
}

fn from_rows(rows: &[Vec<(char, usize)>]) -> Glyphs {
    let w = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut chars = Vec::with_capacity(w * rows.len());
    let mut owner = Vec::with_capacity(w * rows.len());
    for r in rows {
        chars.extend(r.iter().map(|&(c, _)| c));
        owner.extend(r.iter().map(|&(_, o)| o));
        chars.extend(std::iter::repeat_n(' ', w - r.len()));
        owner.extend(std::iter::repeat_n(NO_OWNER, w - r.len()));
    }
    Glyphs {
        w,
        h: rows.len(),
        chars,
        owner,
        nixie: None,
        nixie_title: None,
        vfd: None,
        vfd_title: None,
        flip: None,
    }
}

/// Stack `bottom` under `top` with `gap` blank rows, both centered. Cells
/// from `bottom` get no owner (they never take part in the tick scramble).
/// Returns the combined block and the first row of `bottom`.
pub fn stack(top: &Glyphs, gap: usize, bottom: &Glyphs) -> (Glyphs, usize) {
    let w = top.w.max(bottom.w);
    let h = top.h + gap + bottom.h;
    let mut chars = vec![' '; w * h];
    let mut owner = vec![NO_OWNER; w * h];
    let tx = (w - top.w) / 2;
    for i in 0..top.chars.len() {
        let (r, c) = (i / top.w, i % top.w);
        chars[r * w + tx + c] = top.chars[i];
        owner[r * w + tx + c] = top.owner[i];
    }
    let (bx, by) = ((w - bottom.w) / 2, top.h + gap);
    for i in 0..bottom.chars.len() {
        let (r, c) = (i / bottom.w, i % bottom.w);
        chars[(by + r) * w + bx + c] = bottom.chars[i];
    }
    let nixie = top.nixie.clone().map(|mut n| {
        n.dx += tx;
        n
    });
    let nixie_title = bottom.nixie.clone().map(|mut n| {
        n.dx += bx;
        n.dy += by;
        n
    });
    let vfd = top.vfd.clone().map(|mut v| {
        v.dx += tx;
        v
    });
    let flip = top.flip.clone().map(|mut l| {
        l.dx += tx;
        l
    });
    let vfd_title = bottom.vfd.clone().map(|mut v| {
        v.dx += bx;
        v.dy += by;
        v
    });
    (
        Glyphs {
            w,
            h,
            chars,
            owner,
            nixie,
            nixie_title,
            vfd,
            vfd_title,
            flip,
        },
        by,
    )
}

/// Base letters of U+00C0..=U+017F (Latin-1 Supplement and Latin
/// Extended-A, which Unicode lays out by base letter); `_`: none (Æ, ß, Œ).
const BASES: &[u8; 192] = b"AAAAAA_CEEEEIIIIDNOOOOO_OUUUUY__aaaaaa_ceeeeiiiidnooooo_ouuuuy_y\
AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIi__JjKk_LlLlLlLlLlNnNnNnn__OoOoOo__RrRrRrSsSsSsSsTtTtTtUuUuUuUuUuUuWwYyYZzZzZzs";

/// `text` with accented letters as their base letter (`café` → `cafe`),
/// for the big fonts, which have no accents. One char for one, so cell
/// owners still match the text's characters.
pub fn fold(text: &str) -> String {
    text.chars()
        .map(|c| match BASES.get((c as usize).wrapping_sub(0xC0)) {
            Some(&b) if b != b'_' => char::from(b),
            _ => c,
        })
        .collect()
}

/// For 1 to 4 lines, the way to break `chars` (each `width[i]` wide, its
/// gap to the next included) into that many that keeps the widest line
/// narrowest, as ranges of `chars` (fewer ways: fewer places to break).
/// Lines break after a space (dropped, with any others at a line's ends) or
/// after a hyphen or slash (kept at the end of the line).
pub fn wrappings(chars: &[char], width: &[f32]) -> Vec<Vec<std::ops::Range<usize>>> {
    let mut cuts = vec![0];
    cuts.extend((1..chars.len()).filter(|&i| matches!(chars[i - 1], ' ' | '-' | '/')));
    cuts.push(chars.len());
    // The characters between cuts `a` and `b`, without spaces at the ends.
    let line = |a: usize, b: usize| {
        let (mut s, mut e) = (cuts[a], cuts[b]);
        while s < e && chars[s] == ' ' {
            s += 1;
        }
        while e > s && chars[e - 1] == ' ' {
            e -= 1;
        }
        (s < e).then_some(s..e)
    };
    // Widths up to each character, so a line's width is one subtraction.
    // `f64`: sums of `f32` widths stay exact, so equal lines tie.
    let mut upto = vec![0.0f64];
    upto.extend(width.iter().scan(0.0, |sum, &w| {
        *sum += f64::from(w);
        Some(*sum)
    }));
    let m = cuts.len();
    // best[n][b]: over n lines up to cut b, the narrowest widest line, and the cut before.
    let mut best = vec![vec![None::<(f32, usize)>; m]; 5];
    best[0][0] = Some((0.0, 0));
    for n in 1..=4 {
        for b in 1..m {
            for a in 0..b {
                let (Some((before, _)), Some(r)) = (best[n - 1][a], line(a, b)) else {
                    continue;
                };
                let w = before.max((upto[r.end] - upto[r.start]) as f32);
                if best[n][b].is_none_or(|(bw, _)| w < bw) {
                    best[n][b] = Some((w, a));
                }
            }
        }
    }
    (1..=4)
        .filter(|&n| best[n][m - 1].is_some())
        .map(|n| {
            let mut at = vec![m - 1];
            for k in (1..=n).rev() {
                let b = at[at.len() - 1];
                at.push(best[k][b].map_or(0, |(_, a)| a));
            }
            at.reverse();
            at.windows(2).filter_map(|w| line(w[0], w[1])).collect()
        })
        .collect()
}

/// The looks of the fonts that have options.
#[derive(Clone, Copy, Default)]
pub struct Styles {
    pub nixie: crate::nixie::Style,
    pub vfd: crate::vfd::Style,
    pub flip: crate::flip::Style,
}

/// Render `text` with `kind`, falling back to smaller fonts if it won't fit
/// in `max_w` x `max_h`.
/// With `scale`, the block font is used at exactly that size if it fits.
pub fn render(
    text: &str,
    kind: FontKind,
    max_w: usize,
    max_h: usize,
    scale: Option<usize>,
    styles: Styles,
    wrap: bool,
) -> Glyphs {
    let fits = |g: &Glyphs| g.w <= max_w && g.h <= max_h;
    // Plain text shows the accents; the big fonts get the base letters.
    let (plain_text, text) = (text, &fold(text));
    if let Some(s) = scale.filter(|_| block_supports(text)) {
        let g = block(text, s);
        if fits(&g) {
            return g;
        }
    }
    // Text the chosen font can't draw (e.g. a word for --done-text) goes to the
    // block font, which has letters, or else plain text.
    let kind = match kind {
        FontKind::Nixie => match crate::nixie::glyphs(text, max_w, max_h, styles.nixie, wrap) {
            Some(g) => return g,
            None => FontKind::Auto,
        },
        FontKind::Vfd => match crate::vfd::glyphs(text, max_w, max_h, styles.vfd, wrap) {
            Some(g) => return g,
            None => FontKind::Auto,
        },
        FontKind::FlipSegment => match crate::flip::glyphs(text, max_w, max_h, styles.flip, wrap) {
            Some(g) => return g,
            None => FontKind::Auto,
        },
        k => k,
    };
    let kind = match kind {
        FontKind::Shadow | FontKind::Auto | FontKind::Block if !block_supports(text) => FontKind::Plain,
        FontKind::Shadow | FontKind::Auto if !shadow_supports(text) => FontKind::Block,
        k => k,
    };
    match kind {
        FontKind::Plain => plain(plain_text),
        FontKind::Shadow => {
            let g = shadow(text);
            if fits(&g) {
                g
            } else {
                render(plain_text, FontKind::Auto, max_w, max_h, None, styles, wrap)
            }
        }
        FontKind::Block => {
            // Fill a good chunk of the screen, like the Omarchy screensaver logo.
            let mut s = 1;
            while block_width(text, s + 1) <= max_w * 4 / 5 && block_height(s + 1) <= max_h * 3 / 5 {
                s += 1;
            }
            let g = block(text, s);
            if fits(&g) { g } else { plain(plain_text) }
        }
        FontKind::Auto | FontKind::Nixie | FontKind::Vfd | FontKind::FlipSegment => {
            let g = shadow(text);
            if fits(&g) {
                return g;
            }
            let g = block(text, 1);
            if fits(&g) { g } else { plain(plain_text) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` broken into `n` lines of equally wide characters.
    fn wrapped(text: &str, n: usize) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let ways = wrappings(&chars, &vec![1.0; chars.len()]);
        let lines = ways.iter().find(|l| l.len() == n).expect("a way with n lines");
        lines.iter().map(|r| chars[r.clone()].iter().collect()).collect()
    }

    #[test]
    fn wrapping_keeps_the_widest_line_narrowest() {
        // Filling lines greedily up to half the length gives "aa bb" / "cccccc".
        assert_eq!(wrapped("aa bb cccccc", 2), ["aa bb", "cccccc"]);
        assert_eq!(wrapped("cccccc aa bb", 2), ["cccccc", "aa bb"]);
        assert_eq!(wrapped("a b c d", 2), ["a b", "c d"]);
        // Spaces go at a break, also several; hyphens and slashes stay at the end of the line.
        assert_eq!(wrapped("done,  done", 2), ["done,", "done"]);
        assert_eq!(wrapped("didy-done", 2), ["didy-", "done"]);
        assert_eq!(wrapped("on/off", 2), ["on/", "off"]);
        // Only as many lines as there are places to break, and none with nothing on it.
        let chars: Vec<char> = " word ".chars().collect();
        let ways = wrappings(&chars, &[1.0; 6]);
        assert_eq!((ways.len(), ways[0].len(), ways[0][0].clone()), (1, 1, 1..5));
        assert_eq!(wrappings(&[' '], &[1.0]), Vec::<Vec<std::ops::Range<usize>>>::new());
    }

    #[test]
    fn wrapping_weighs_characters_by_width() {
        // "ii" is narrow: "ii ii ii" fits next to "WW" no wider than "WW" and "ii" alone.
        let chars: Vec<char> = "WW ii ii".chars().collect();
        let width: Vec<f32> = chars.iter().map(|&c| if c == 'i' { 0.25 } else { 1.0 }).collect();
        let lines = &wrappings(&chars, &width)[1];
        assert_eq!(lines, &[0..2, 3..8]);
    }
}
