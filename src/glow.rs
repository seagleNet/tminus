//! Light and color math shared by the fonts that draw pixels (nixie tubes,
//! the VFD): linear light, colors as floats, and a Gaussian blur.

use std::sync::LazyLock;

use crate::theme::Rgb;

/// A Gaussian kernel summing to 1: (offset, weight).
pub fn kernel(sigma: f32) -> impl Iterator<Item = (isize, f32)> {
    let r = (3.0 * sigma).ceil() as isize;
    let g = move |i: isize| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
    let sum: f32 = (-r..=r).map(g).sum();
    (-r..=r).map(move |i| (i, g(i) / sum))
}

/// `src` (`w` x `h`) blurred by a Gaussian, along rows then down columns.
/// The first pass spreads only lit pixels (effects and wires light few).
pub fn blur<const N: usize>(src: &[[f32; N]], w: usize, h: usize, sigma: f32) -> Vec<[f32; N]> {
    let k: Vec<(isize, f32)> = kernel(sigma).collect();
    let mut row = vec![[0.0; N]; w * h];
    for (j, v) in src.iter().enumerate().filter(|(_, v)| v.iter().any(|&c| c != 0.0)) {
        let (x, y) = (j % w, j / w);
        for &(i, kv) in &k {
            if let Some(x) = x.checked_add_signed(i).filter(|&x| x < w) {
                let to = &mut row[y * w + x];
                for c in 0..N {
                    to[c] += kv * v[c];
                }
            }
        }
    }
    // Down the columns a row at a time, skipping rows the first pass left dark.
    let lit: Vec<bool> = row.chunks(w).map(|r| r.iter().flatten().any(|&c| c != 0.0)).collect();
    let mut out = vec![[0.0; N]; w * h];
    for (y, to) in out.chunks_mut(w).enumerate() {
        for &(i, kv) in &k {
            let Some(from) = y.checked_add_signed(i).filter(|&y| y < h && lit[y]) else {
                continue;
            };
            // As flat runs of floats, so it vectorizes.
            for (to, v) in to
                .as_flattened_mut()
                .iter_mut()
                .zip(row[from * w..(from + 1) * w].as_flattened())
            {
                *to += kv * v;
            }
        }
    }
    out
}

/// A color's channels as floats (0..=255).
pub fn rgbf(c: Rgb) -> [f32; 3] {
    [f32::from(c.0), f32::from(c.1), f32::from(c.2)]
}

/// `a` taken `k` of the way to `b`.
pub fn mix(a: [f32; 3], b: Rgb, k: f32) -> [f32; 3] {
    let b = rgbf(b);
    std::array::from_fn(|n| a[n] + (b[n] - a[n]) * k)
}

/// `v` rounded to a whole number in `0..=max`. Not `f32::round`: that's a
/// libm call on baseline x86-64, and this runs per pixel and channel.
fn round_in(v: f32, max: f32) -> usize {
    (v.clamp(0.0, max) + 0.5) as usize
}

/// Channels (0..=255) as a color, rounded and clipped.
pub fn to_rgb(c: [f32; 3]) -> Rgb {
    let ch = |v: f32| round_in(v, 255.0) as u8;
    Rgb(ch(c[0]), ch(c[1]), ch(c[2]))
}

/// An sRGB channel value (0..=255) in linear light (0..=1), and back, from
/// tables: `powf` for each pixel made `theme-heavy` half as slow again.
pub fn to_linear(v: f32) -> f32 {
    static TABLE: LazyLock<[f32; 256]> = LazyLock::new(|| std::array::from_fn(|i| linear_exact(i as f32)));
    TABLE[round_in(v, 255.0)]
}

pub fn from_linear(v: f32) -> f32 {
    const STEPS: usize = 4096;
    static TABLE: LazyLock<Vec<f32>> =
        LazyLock::new(|| (0..=STEPS).map(|i| srgb_exact(i as f32 / STEPS as f32)).collect());
    // Brighter than white only clips (`to_rgb`).
    TABLE[round_in(v * STEPS as f32, STEPS as f32)]
}

fn linear_exact(v: f32) -> f32 {
    let v = (v / 255.0).max(0.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_exact(v: f32) -> f32 {
    255.0
        * if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
}

/// `col` (0..=255 a channel) with `light` (linear, 0..1) added. Light adds
/// up in linear light: adding sRGB values cuts a glow's soft tail short.
pub fn add_light(col: [f32; 3], light: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|n| from_linear(to_linear(col[n]) + light[n]))
}

/// Whether `bg` is a light background.
pub fn is_light(Rgb(r, g, b): Rgb) -> bool {
    f32::from(r) * 0.3 + f32::from(g) * 0.6 + f32::from(b) * 0.1 > 128.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    /// `blur` (sparse rows, dark rows skipped) matches a plain 2D convolution.
    #[test]
    fn blur_matches_a_plain_convolution() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(3);
        let (w, h, sigma) = (23, 17, 1.7);
        // Sparse, with whole dark rows, as an effect lights a tube.
        let src: Vec<[f32; 3]> = (0..w * h)
            .map(|j| {
                if (j / w) % 4 != 1 && rand::RngExt::random_bool(&mut rng, 0.2) {
                    std::array::from_fn(|_| rand::RngExt::random::<f32>(&mut rng))
                } else {
                    [0.0; 3]
                }
            })
            .collect();
        let k: Vec<(isize, f32)> = kernel(sigma).collect();
        let got = blur(&src, w, h, sigma);
        for y in 0..h {
            for x in 0..w {
                let mut want = [0.0f32; 3];
                for &(i, ki) in &k {
                    for &(j, kj) in &k {
                        let (Some(sx), Some(sy)) = (x.checked_add_signed(i), y.checked_add_signed(j)) else {
                            continue;
                        };
                        if sx < w && sy < h {
                            for c in 0..3 {
                                want[c] += ki * kj * src[sy * w + sx][c];
                            }
                        }
                    }
                }
                for c in 0..3 {
                    assert!((got[y * w + x][c] - want[c]).abs() < 1e-5, "({x}, {y}) channel {c}");
                }
            }
        }
    }
}
