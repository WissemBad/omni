//! MATI (material instance) decoder, 007 First Light.
//!
//! Record layout (reverse engineered):
//! ```text
//! u16 nameOffset | u16 type | u32 sub | data (len by type)
//! type 0x01 float(4) | 0x02 texture(8: flags,index) | 0x03 rgb(12) | 0x08 transform(32)
//! ```
//! A texture record's index points into the reference list of the resource.

use std::collections::HashMap;

use super::bytes::*;
use crate::text;

#[derive(Debug, Default, PartialEq)]
pub struct Mati {
    /// (slot name, index of the texture in the references)
    pub textures: Vec<(String, u32)>,
    pub params: Vec<(String, Vec<f64>)>,
    /// HITMAN 3 only: name of the material class, blend mode, alpha test, culling mode.
    pub cls: String,
    pub blend: String,
    pub alpha_test: bool,
    pub cull: String,
}

fn payload(ty: u16) -> Option<usize> {
    Some(match ty {
        1 => 4,
        2 => 8,
        3 => 12,
        8 => 32,
        _ => return None,
    })
}

/// `None` when the records of the instance cannot be found.
pub fn parse(d: &[u8]) -> Option<Mati> {
    let printable = |b: u8| (32..127).contains(&b);
    let n = d.len();
    let mut i = 8;
    while i + 8 < n && !d[i..i + 8].iter().all(|b| printable(*b)) {
        i += 1;
    }
    while i > 0 && *d.get(i - 1)? != 0 {
        i -= 1;
    }
    let base = i as i64 - 1;

    let mut strings: HashMap<i64, String> = HashMap::new();
    let mut j = i;
    while j < n {
        if d[j] == 0 {
            j += 1;
            continue;
        }
        let Some(z) = d[j..].iter().position(|b| *b == 0).filter(|_| printable(d[j])) else {
            break;
        };
        strings.insert(j as i64 - base, text::ascii(&d[j..j + z]));
        j += z + 1;
    }

    // the records run to the end of the file: the first place from which they chain exactly
    let walk = |mut o: usize| -> Option<Vec<(u16, u16, usize)>> {
        let mut out = Vec::new();
        while o < n {
            let ty = u16_at(d, o + 2).ok()?;
            let len = payload(ty)?;
            if o + 8 + len > n {
                return None;
            }
            out.push((u16_at(d, o).ok()?, ty, o + 8));
            o += 8 + len;
        }
        Some(out)
    };
    let records = (i..n).find_map(|s| walk(s).filter(|r| r.len() >= 2))?;
    let mut m = Mati::default();
    for (name, ty, at) in records {
        let name = strings
            .get(&(name as i64))
            .cloned()
            .unwrap_or_else(|| format!("@0x{name:X}"));
        if ty == 2 {
            m.textures.push((name, u32_at(d, at + 4).ok()?));
        } else {
            let v = (0..payload(ty)? / 4).map(|k| f32_at(d, at + 4 * k).map(f64::from));
            m.params.push((name, v.collect::<Result<_, _>>().ok()?));
        }
    }
    Some(m)
}
