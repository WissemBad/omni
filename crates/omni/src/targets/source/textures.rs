//! Game textures -> Source VTF files.
//!
//! Two paths: BC1/BC2/BC3 mips are stored in the VTF unchanged (zero loss, zero work); any other image, after the
//! material's colour work, gets a whole new mip chain (colour maps averaged in linear light, normal maps renormalised,
//! alpha-tested maps keeping their coverage), encoded in DXT1/DXT5 or BGRA8888.

use std::path::Path;

use anyhow::{Error, Result};
use omni_formats::vtf::{self, Kind};

use crate::ir::TextureData;
use crate::targets::image::{self, Rgba};

pub const FLAG_NORMAL: u32 = 0x80;

/// Store BC1/BC2/BC3 blocks unchanged. False for any other format.
pub fn passthrough(tex: &TextureData, out: &Path, max_size: usize, alpha: bool) -> Result<bool> {
    let (fmt, flags) = match (tex.fmt.as_str(), alpha) {
        ("BC1", true) => (vtf::DXT1A, vtf::FLAG_ONEBITALPHA),
        ("BC1", false) => (vtf::DXT1, 0),
        ("BC2", _) => (vtf::DXT3, vtf::FLAG_EIGHTBITALPHA),
        ("BC3", _) => (vtf::DXT5, vtf::FLAG_EIGHTBITALPHA),
        _ => return Ok(false),
    };
    let mips: Vec<(usize, usize, Vec<u8>)> = tex.mips[image::top_index(tex, max_size)..]
        .iter()
        .filter(|m| m.0.max(m.1) as usize <= max_size)
        .chain(tex.mips.last().filter(|m| m.0.max(m.1) as usize > max_size))
        .map(|(w, h, d)| (*w as usize, *h as usize, d.clone()))
        .collect();
    vtf::write_vtf(out, fmt, &mips, flags, reflectivity(tex)).map_err(Error::msg)?;
    Ok(true)
}

/// Average colour in linear light (VTF header, used by VRAD for bounced light), from a small mip.
fn reflectivity(tex: &TextureData) -> [f32; 3] {
    // a header value: never worth failing a conversion
    let Ok(a) = image::decode_top(tex, 64) else {
        return [0.5; 3];
    };
    let mut s = [0f32; 3];
    for p in a.pixels() {
        for c in 0..3 {
            s[c] += image::lin8()[p[c] as usize];
        }
    }
    s.map(|x| x / (a.w * a.h).max(1) as f32)
}

pub struct Encode {
    pub alpha: bool,
    pub kind: Kind,
    /// Longest side; 0 = as given.
    pub max_size: usize,
    /// BGRA8888 instead of DXT.
    pub lossless: bool,
    /// Alpha threshold whose share of pixels every mip keeps; 0 = none.
    pub coverage: f32,
    pub quality: u8,
}

impl Encode {
    pub fn new(kind: Kind, alpha: bool, quality: u8) -> Encode {
        Encode {
            alpha,
            kind,
            max_size: 0,
            lossless: false,
            coverage: 0.0,
            quality,
        }
    }

    pub fn write(&self, a: &Rgba, out: &Path) -> Result<()> {
        let fmt = match (self.lossless, self.alpha) {
            (true, _) => "bgra8888",
            (_, true) => "dxt5",
            _ => "dxt1",
        };
        vtf::encode_vtf(
            out,
            &a.px,
            a.w,
            a.h,
            fmt,
            self.kind,
            self.max_size,
            0,
            self.quality,
            self.coverage,
        )
        .map(|_| ())
        .map_err(Error::msg)
    }
}
