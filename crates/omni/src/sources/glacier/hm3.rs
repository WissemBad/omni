//! HITMAN World of Assassination (Glacier 2, "HM3") resource decoders where they differ from 007 First Light.
//!
//! Layouts from the open-source RPKG-Tool (glacier-modding, written for HM3):
//!
//! ```text
//! PRIM  file[0:4] header offset; object header {u8 draw, u8 pack, u16 type, u32 flags (0x8 weighted, 0x200 high
//!       resolution), u32 BORG ref index, u32 object count, u32 object table offset, bbox}. Each object:
//!       {u16x2 header, u8 sub type (0 standard, 1 linked, 2 weighted), u8 properties (0x20 no colour stream),
//!       u8 LOD mask, u8 variant, u8 z bias, u8 z offset, u16 material ref index, u32 wire colour, u32 colour,
//!       bbox} then u32 pointer to the sub-mesh offset, vec4 position scale, vec4 position bias, vec2 UV scale,
//!       vec2 UV bias, u32 cloth flags. The sub-mesh repeats the object header, then vertex count, vertex offset,
//!       index count, extra index count, index offset, collision, cloth, UV channel count.
//!       Vertices: positions (float32 x3 when high resolution, else int16 x4 * scale / 32767 + bias), weighted: 12
//!       bytes {4 weights, 4 bone ids, 2 weights, 2 bone ids} per vertex, then normal/tangent/bitangent (u8 x4 each,
//!       2b/255-1) + UV int16 x2 per channel, then RGBA colours (weighted meshes, or without the 0x20 property).
//! MATI  u32 header offset -> {u32 class name offset, u32 texture count, 2 x u32, i32 ERES ref, 8 bytes, u32 (at +0x1C)
//!       instance offset}; the instance is a tree of 16-byte properties {4-char tag (reversed), u32 data, u32 count,
//!       u32 type (0 float, 1 string, 2 int, 3 children)}: TEXT {NAME slot, TXID ref index}, FLTV/COLO {NAME, VALU},
//!       BMOD blend mode, ATST alpha test, CULL culling.
//! TEXT  same container as 007 (TextureMapHeaderV4) but the format codes differ and the mip count is one byte:
//!       `bond_text` rewrites the header so the 007 decoders read it.
//! ```

use anyhow::{bail, Result};

use super::bytes::*;
use super::mati::Mati;
use super::prim::{floats3, indices, normalize, unpack, unpack_uv, Prim, PrimMesh, HIRES_POSITIONS, SUB_WEIGHTED};
use crate::text;

/// An HM3 TEXT with a 007 header (format code, one-byte mip count), so the 007 decoders read it.
pub fn bond_text(mut d: Vec<u8>) -> Vec<u8> {
    if d.len() < 0x98 {
        return d;
    }
    // HM3 texture format -> the 007 code the decoder knows (RGBA8 is the same)
    let fmt: u16 = match u16::from_le_bytes([d[0x10], d[0x11]]) {
        0x49 => 0x4C,
        0x4F => 0x52,
        0x52 => 0x55,
        0x55 => 0x58,
        0x5A => 0x5E,
        0x34 => 0x37,
        0x42 => 0x45,
        other => other,
    };
    d[0x10..0x12].copy_from_slice(&fmt.to_le_bytes());
    d[0x13] = 0; // mips_default: 007 reads the mip count as a u16
    d
}

fn unit(b: u8) -> f32 {
    b as f32 * (2.0f64 / 255.0) as f32 - 1.0
}

pub fn parse_prim(d: &[u8]) -> Result<Prim> {
    let hdr = u32_at(d, 0)? as usize;
    let flags = u32_at(d, hdr + 4)?;
    let (count, table) = (u32_at(d, hdr + 12)? as usize, u32_at(d, hdr + 16)? as usize);
    if count > 100_000 {
        bail!("implausible PRIM object count");
    }
    let mut prim = Prim {
        flags,
        meshes: Vec::new(),
    };
    for off in records(d, table, count, 4)? {
        let off = u32::from_le_bytes([off[0], off[1], off[2], off[3]]) as usize;
        let sub_type = u8_at(d, off + 4)?;
        let mut m = PrimMesh {
            lod_mask: u8_at(d, off + 6)?,
            zbias: u8_at(d, off + 8)?,
            material_id: u16_at(d, off + 10)?,
            ..Default::default()
        };
        let (scale, bias) = (f32s::<4>(d, off + 48)?, f32s::<4>(d, off + 64)?);
        let (uv_scale, uv_bias) = (f32s::<2>(d, off + 80)?, f32s::<2>(d, off + 88)?);
        let sub = u32_at(d, u32_at(d, off + 44)? as usize)? as usize;
        let sub_props = u8_at(d, sub + 5)?;
        let word = |k: usize| Ok::<_, anyhow::Error>(u32_at(d, sub + 44 + 4 * k)? as usize);
        let (nv, vbo, ni, ibo, nuv) = (word(0)?, word(1)?, word(2)?, word(4)?, word(7)?.max(1));
        m.indices = indices(d, ibo, ni)?;
        let mut q = vbo;
        if flags & HIRES_POSITIONS != 0 {
            m.positions = floats3(d, q, nv)?;
            q += nv * 12;
        } else {
            m.positions = records(d, q, nv, 8)?.map(|r| unpack(r, &scale, &bias)).collect();
            q += nv * 8;
        }
        if sub_type == SUB_WEIGHTED {
            let (mut js, mut ws) = (Vec::with_capacity(nv), Vec::with_capacity(nv));
            for r in records(d, q, nv, 12)? {
                // six influences, the four strongest are kept
                let mut six = [(0, 4), (1, 5), (2, 6), (3, 7), (8, 10), (9, 11)].map(|(w, j)| (r[w], r[j]));
                six.sort_by_key(|x| std::cmp::Reverse(x.0));
                ws.push([0, 1, 2, 3].map(|k| six[k].0 as f32 / 255.0));
                js.push([0, 1, 2, 3].map(|k| six[k].1 as u16));
            }
            (m.joints, m.weights) = (Some(js), Some(ws));
            q += nv * 12;
        }
        let Some(stride) = nuv.checked_mul(4).map(|n| n + 12) else {
            bail!("implausible number of UV sets");
        };
        for r in records(d, q, nv, stride)? {
            m.normals.push(normalize([unit(r[0]), unit(r[1]), unit(r[2])]));
            m.tangents.push([unit(r[4]), unit(r[5]), unit(r[6]), r[7] as f32]);
            m.uvs.push(unpack_uv(&r[12..], &uv_scale, &uv_bias));
        }
        q += nv * stride;
        if sub_type == SUB_WEIGHTED || sub_props & 0x20 == 0 {
            if let Ok(c) = records(d, q, nv, 4) {
                m.colors = Some(c.map(|c| [c[0], c[1], c[2], c[3]]).collect());
            }
        }
        prim.meshes.push(m);
    }
    Ok(prim)
}

fn cstr(d: &[u8], at: usize) -> String {
    let Some(s) = d.get(at..) else {
        return String::new();
    };
    text::latin1(&s[..s.iter().position(|b| *b == 0).unwrap_or(s.len())])
}

#[derive(Default)]
struct Node {
    tag: [u8; 4],
    floats: Vec<f64>,
    text: String,
    int: Option<u32>,
    kids: Vec<Node>,
}

impl Node {
    fn read(d: &[u8], at: usize, depth: usize, seen: &mut usize) -> Node {
        *seen += 1;
        let Some(r) = d
            .get(at..at.saturating_add(16))
            .filter(|_| depth <= 12 && *seen <= 20_000)
        else {
            return Node::default();
        };
        let word = |k: usize| u32::from_le_bytes([r[k], r[k + 1], r[k + 2], r[k + 3]]);
        let (val, count) = (word(4), word(8) as usize);
        let mut n = Node {
            tag: [r[3], r[2], r[1], r[0]],
            ..Default::default()
        };
        match word(12) {
            0 if count == 1 => n.floats = vec![f32::from_bits(val) as f64],
            0 => {
                if let Ok(v) = records(d, val as usize, count.min(64), 4) {
                    n.floats = v.map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64).collect();
                }
            }
            1 => n.text = cstr(d, val as usize),
            2 => n.int = Some(val),
            3 => {
                n.kids = (0..count.min(4096))
                    .map(|k| Node::read(d, val as usize + 16 * k, depth + 1, seen))
                    .collect()
            }
            _ => {}
        }
        n
    }

    fn kid(&self, tag: &[u8; 4]) -> Option<&Node> {
        self.kids.iter().find(|k| k.tag == *tag)
    }

    fn visit(&self, m: &mut Mati) {
        let name = || self.kid(b"NAME").map(|n| n.text.clone()).unwrap_or_default();
        match &self.tag {
            b"TEXT" => {
                let id = self.kid(b"TXID").and_then(|n| n.int);
                if let (Some(id), false) = (id.filter(|i| *i != u32::MAX), name().is_empty()) {
                    m.textures.push((name(), id));
                }
            }
            b"FLTV" | b"COLO" => {
                let vals = self.kid(b"VALU").map(|n| n.floats.clone()).unwrap_or_default();
                if !vals.is_empty() && !name().is_empty() {
                    m.params.push((name(), vals));
                }
            }
            b"BMOD" => m.blend = self.text.clone(),
            b"ATST" => m.alpha_test = self.int.is_some_and(|i| i != 0),
            b"CULL" => m.cull = self.text.clone(),
            _ => {}
        }
        for k in &self.kids {
            k.visit(m);
        }
    }
}

/// HM3 material instance -> the 007 structure (textures with their reference index, float parameters), plus the class
/// name, the blend mode, the alpha test and the culling.
pub fn parse_mati(d: &[u8]) -> Option<Mati> {
    let hdr = u32_at(d, 0).ok()? as usize;
    let mut m = Mati {
        cls: cstr(d, u32_at(d, hdr).ok()? as usize),
        ..Default::default()
    };
    i32_at(d, hdr + 16).ok()?;
    let root = u32_at(d, hdr + 0x1C).ok()? as usize;
    Node::read(d, root, 0, &mut 0).visit(&mut m);
    Some(m)
}
