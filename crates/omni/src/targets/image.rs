//! Images in memory and the few numeric operations every target applies to them.

use omni_formats::par::*;
use omni_formats::texture;

use crate::ir::TextureData;

/// 8-bit RGBA, rows from the top.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rgba {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Rgba {
    pub fn filled(w: usize, h: usize, c: [u8; 4]) -> Rgba {
        Rgba {
            w,
            h,
            px: c.repeat(w * h),
        }
    }

    pub fn pixels(&self) -> std::slice::ChunksExact<'_, u8> {
        self.px.chunks_exact(4)
    }

    pub fn opaque(mut self) -> Rgba {
        self.px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        self
    }

    /// One channel as 0..1.
    pub fn channel(&self, c: usize) -> Vec<f32> {
        self.pixels().map(|p| p[c] as f32 / 255.0).collect()
    }

    /// `f(pixel, index)` on every pixel, rows in parallel.
    pub fn edit(&mut self, f: impl Fn(&mut [u8], usize) + Sync) {
        let w = self.w.max(1);
        self.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for (x, p) in row.chunks_exact_mut(4).enumerate() {
                f(p, y * w + x);
            }
        });
    }
}

/// The largest mip that fits `max_size`, else the smallest one.
pub fn top_index(tex: &TextureData, max_size: usize) -> usize {
    let fits = tex.mips.iter().position(|m| m.0.max(m.1) as usize <= max_size);
    fits.unwrap_or(tex.mips.len().saturating_sub(1))
}

pub fn decode_mip(tex: &TextureData, i: usize) -> anyhow::Result<Rgba> {
    let (w, h, data) = tex
        .mips
        .get(i)
        .ok_or_else(|| anyhow::anyhow!("texture {} without image", tex.key))?;
    let px = texture::to_rgba(&tex.fmt, *w, *h, data).map_err(anyhow::Error::msg)?;
    Ok(Rgba {
        w: *w as usize,
        h: *h as usize,
        px,
    })
}

/// The largest game mip that fits `max_size`.
pub fn decode_top(tex: &TextureData, max_size: usize) -> anyhow::Result<Rgba> {
    decode_mip(tex, top_index(tex, max_size))
}

/// 0..255, truncated.
pub fn byte(x: f32) -> u8 {
    x.clamp(0.0, 255.0) as u8
}

/// sRGB to linear.
pub fn lin(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn srgb(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear value of each 8-bit level.
pub fn lin8() -> &'static [f32; 256] {
    static T: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|i| lin(i as f32 / 255.0)))
}

/// Sum by halves (eight running sums per block of 128): the rounding error stays small in single precision, and the
/// thresholds and averages written in the materials stay those of omni 1.x.
pub fn sum(a: &[f32]) -> f32 {
    if a.len() < 8 {
        return a.iter().fold(0.0, |s, x| s + x);
    }
    if a.len() > 128 {
        let half = a.len() / 2;
        let half = half - half % 8;
        return sum(&a[..half]) + sum(&a[half..]);
    }
    let mut r: [f32; 8] = std::array::from_fn(|i| a[i]);
    let mut blocks = a[8..].chunks_exact(8);
    for b in &mut blocks {
        for (r, x) in r.iter_mut().zip(b) {
            *r += x;
        }
    }
    let res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
    blocks.remainder().iter().fold(res, |s, x| s + x)
}

pub fn mean(a: &[f32]) -> f32 {
    (sum(a) as f64 / a.len().max(1) as f64) as f32
}

/// Standard deviation.
pub fn std(a: &[f32]) -> f32 {
    let m = mean(a);
    let d: Vec<f32> = a.iter().map(|x| (x - m) * (x - m)).collect();
    mean(&d).sqrt()
}

// ------------------------------------------------------------------------------------------------ resizing

const BITS: u32 = 32 - 8 - 2;

/// For each output pixel: the first source pixel and the fixed-point weights of a triangle filter, widened when the
/// image shrinks.
fn weights(from: usize, to: usize) -> Vec<(usize, Vec<i32>)> {
    let scale = from as f64 / to as f64;
    let support = scale.max(1.0);
    (0..to)
        .map(|x| {
            let center = (x as f64 + 0.5) * scale;
            let lo = ((center - support + 0.5) as i64).max(0) as usize;
            let hi = ((center + support + 0.5) as i64).clamp(0, from as i64) as usize;
            let k: Vec<f64> = (lo..hi)
                .map(|i| (1.0 - ((i as f64 - center + 0.5) / support).abs()).max(0.0))
                .collect();
            let total: f64 = k.iter().sum();
            let fixed = |v: f64| {
                let v = if total != 0.0 { v / total } else { v };
                (0.5 + v * f64::from(1u32 << BITS)) as i32
            };
            (lo, k.into_iter().map(fixed).collect())
        })
        .collect()
}

fn clip(v: i32) -> u8 {
    (v >> BITS).clamp(0, 255) as u8
}

fn rows<const N: usize>(px: &[u8], w: usize, h: usize, nw: usize) -> Vec<u8> {
    if nw == w {
        return px.to_vec();
    }
    let k = weights(w, nw);
    let mut out = vec![0u8; nw * h * N];
    out.par_chunks_mut(nw * N).enumerate().for_each(|(y, row)| {
        for (o, (lo, k)) in row.chunks_exact_mut(N).zip(&k) {
            for (c, o) in o.iter_mut().enumerate() {
                *o = clip(k.iter().enumerate().fold(1i32 << (BITS - 1), |s, (i, k)| {
                    s + i32::from(px[(y * w + lo + i) * N + c]) * k
                }));
            }
        }
    });
    out
}

fn columns<const N: usize>(px: &[u8], w: usize, h: usize, nh: usize) -> Vec<u8> {
    if nh == h {
        return px.to_vec();
    }
    let k = weights(h, nh);
    let mut out = vec![0u8; w * nh * N];
    out.par_chunks_mut(w * N).zip(&k).for_each(|(row, (lo, k))| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = clip(k.iter().enumerate().fold(1i32 << (BITS - 1), |s, (i, k)| {
                s + i32::from(px[(lo + i) * w * N + x]) * k
            }));
        }
    });
    out
}

/// Bilinear resize of interleaved 8-bit channels: rows first, unless the columns reduce the work.
fn resample<const N: usize>(px: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    if nw > w && nh < h {
        rows::<N>(&columns::<N>(px, w, h, nh), w, nh, nw)
    } else {
        columns::<N>(&rows::<N>(px, w, h, nw), nw, h, nh)
    }
}

pub fn resize_gray(px: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    resample::<1>(px, w, h, nw, nh)
}

/// Bilinear resize with colours weighted by their opacity.
pub fn resize(a: &Rgba, w: usize, h: usize) -> Rgba {
    if (a.w, a.h) == (w, h) {
        return a.clone();
    }
    let mut src = a.px.clone();
    for p in src.chunks_exact_mut(4) {
        for c in 0..3 {
            let t = u32::from(p[c]) * u32::from(p[3]) + 128;
            p[c] = (((t >> 8) + t) >> 8) as u8;
        }
    }
    let mut px = resample::<4>(&src, a.w, a.h, w, h);
    for p in px.chunks_exact_mut(4) {
        if p[3] != 0 && p[3] != 255 {
            for c in 0..3 {
                p[c] = (255 * u32::from(p[c]) / u32::from(p[3])).min(255) as u8;
            }
        }
    }
    Rgba { w, h, px }
}

/// Nearest resize of a map to the size of another one, first and last pixels kept.
pub fn fit(a: Vec<f32>, w: usize, h: usize, nw: usize, nh: usize) -> Vec<f32> {
    if (w, h) == (nw, nh) {
        return a;
    }
    let steps = |n: usize, m: usize| -> Vec<usize> {
        let step = if m > 1 { (n - 1) as f64 / (m - 1) as f64 } else { 0.0 };
        (0..m)
            .map(|i| {
                if m > 1 && i == m - 1 {
                    n - 1
                } else {
                    (i as f64 * step) as usize
                }
            })
            .collect()
    };
    let xs = steps(w, nw);
    steps(h, nh)
        .into_iter()
        .flat_map(|y| xs.iter().map(move |x| y * w + x))
        .map(|i| a[i])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 7919 + i * i * 31) >> 3) as u8).collect()
    }

    #[test]
    fn resize_matches_the_1x_images() {
        // values computed with the library omni 1.x used
        let a = Rgba {
            w: 5,
            h: 3,
            px: noise(60),
        };
        let crc = |b: &[u8]| crc32fast::hash(b);
        assert_eq!(crc(&resize(&a, 8, 7).px), RGBA_UP);
        assert_eq!(crc(&resize(&a, 2, 2).px), RGBA_DOWN);
        assert_eq!(crc(&resize_gray(&noise(35), 7, 5, 16, 3)), GRAY);
    }
    const RGBA_UP: u32 = 2153533991;
    const RGBA_DOWN: u32 = 2414717104;
    const GRAY: u32 = 1498146508;

    #[test]
    fn sums_and_nearest() {
        let v: Vec<f32> = (0..1000).map(|i| i as f32 * 0.1).collect();
        assert_eq!(sum(&v), 49950.0);
        assert_eq!(fit(vec![0., 1., 2., 3.], 2, 2, 3, 1), [0., 0., 1.]);
    }
}
