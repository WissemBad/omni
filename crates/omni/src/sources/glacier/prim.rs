//! Glacier 2 RenderPrimitive (.PRIM), 007 First Light layout (the HITMAN 3 one is in `hm3.rs`).
//!
//! ```text
//! file[0:8]  offset of the RenderPrimitive header
//! header     PRIM_HEADER(4) flags(4) pad(4) boneRig(4) count(4) tableOff(4) min(12) max(12)
//! (007: byte +5 is the LOD bitmask, byte +6 the property flags -- the reverse of Hitman)
//! mesh       PRIM_OBJECT(44) + 7*u32 submesh fields + posScale/posBias/uvScaleBias (3*16)
//!            + clothId(4) [+ 5*u32 weighted trailer]
//! vertices   int16x4 positions (float32x3 for the unquantised sub-meshes of a 0x200 object), then (weighted) an 8 byte
//!            stream, then NTB+UV (12 + 4 per UV set) per vertex.
//! ```

use anyhow::Result;

use super::bytes::*;

pub const SUB_WEIGHTED: u8 = 2;
/// Header flag: unquantised sub-meshes store float32 x3 positions (12 bytes).
pub const HIRES_POSITIONS: u32 = 0x200;

#[derive(Debug, Default)]
pub struct PrimMesh {
    pub lod_mask: u8,
    pub zbias: u8,
    pub material_id: u16,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Option<Vec<[u8; 4]>>,
    pub indices: Vec<u32>,
    pub joints: Option<Vec<[u16; 4]>>,
    pub weights: Option<Vec<[f32; 4]>>,
}

#[derive(Debug, Default)]
pub struct Prim {
    pub flags: u32,
    pub meshes: Vec<PrimMesh>,
}

impl Prim {
    pub fn weighted(&self) -> bool {
        self.flags & 0b1000 != 0
    }
}

pub fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let n = if n < 1e-8 { 1.0 } else { n };
    [v[0] / n, v[1] / n, v[2] / n]
}

/// Three quantised coordinates back to metres.
pub fn unpack(raw: &[u8], scale: &[f32], bias: &[f32]) -> [f32; 3] {
    std::array::from_fn(|k| i16_of(&raw[2 * k..]) as f32 / 32767.0 * scale[k] + bias[k])
}

pub fn unpack_uv(raw: &[u8], scale: &[f32], bias: &[f32]) -> [f32; 2] {
    std::array::from_fn(|k| i16_of(&raw[2 * k..]) as f32 / 32767.0 * scale[k] + bias[k])
}

pub fn floats3(d: &[u8], at: usize, n: usize) -> Result<Vec<[f32; 3]>> {
    records(d, at, n, 12)?.map(|r| f32s::<3>(r, 0)).collect()
}

pub fn indices(d: &[u8], at: usize, n: usize) -> Result<Vec<u32>> {
    if n == 0 {
        return Ok(Vec::new());
    }
    Ok(records(d, at, n, 2)?
        .map(|r| u16::from_le_bytes([r[0], r[1]]) as u32)
        .collect())
}

pub fn parse(d: &[u8]) -> Result<Prim> {
    let hdr = u64_at(d, 0)? as usize;
    let flags = u32_at(d, hdr.saturating_add(4))?;
    let (count, table) = (u32_at(d, hdr + 16)? as usize, u32_at(d, hdr + 20)? as usize);
    let mut prim = Prim {
        flags,
        meshes: Vec::new(),
    };
    for off in records(d, table, count, 4)? {
        let off = u32::from_le_bytes([off[0], off[1], off[2], off[3]]) as usize;
        let sub_type = u8_at(d, off + 4)?;
        let mut m = PrimMesh {
            lod_mask: u8_at(d, off + 5)?,
            zbias: u8_at(d, off + 8)?,
            material_id: u16_at(d, off + 10)?,
            ..Default::default()
        };
        // Two words are not part of the layout this reader started from: one at +12 (0xFFFFFFFF or a value) before the
        // bounding box, one after the counts before the scale and the bias.
        let p = off + 44;
        let word = |k: usize| Ok::<_, anyhow::Error>(u32_at(d, p + 4 * k)? as usize);
        let (nv, vbo, ni, ibo) = (word(0)?, word(1)?, word(2)?, word(4)?);
        let p = p + 32;
        let (scale, bias) = (f32s::<4>(d, p)?, f32s::<4>(d, p + 16)?);
        let tsb = f32s::<4>(d, p + 32)?;
        // number of UV sets: the per-vertex NTB+UV record is 12 + 4*nuv bytes
        let nuv = (u32_at(d, p + 48)? >> 16) as usize;
        let p = p + 52;

        // a high-precision object stores the sub-meshes it did not quantise (unit scale, zero bias) as float32 x3
        let float = flags & HIRES_POSITIONS != 0 && scale == [1.0; 4] && bias[..3] == [0.0; 3];
        let mut last = Vec::new(); // the 4th lane of a quantised position: 4th bone of a weighted mesh
        if float {
            m.positions = floats3(d, vbo, nv)?;
        } else {
            for r in records(d, vbo, nv, 8)? {
                m.positions.push(unpack(r, &scale, &bias));
                last.push(i16_of(&r[6..]) as u16);
            }
        }
        m.indices = indices(d, ibo, ni)?;

        let mut q = vbo + nv * if float { 12 } else { 8 };
        if sub_type == SUB_WEIGHTED {
            q += nv * 8; // unidentified 8 byte stream, skipped
        }
        if sub_type <= SUB_WEIGHTED {
            let stride = 12 + 4 * nuv;
            let unit = |b: &[u8]| -> [f32; 4] {
                let f = |x: u8| (x as f32 - 128.0) / 127.5;
                [f(b[0]), f(b[1]), f(b[2]), b[3] as f32]
            };
            for r in records(d, q, nv, stride)? {
                let n = unit(r);
                m.normals.push(normalize([n[0], n[1], n[2]]));
                m.tangents.push(unit(&r[4..]));
                m.uvs.push(if nuv > 0 {
                    unpack_uv(&r[12..], &tsb[..2], &tsb[2..])
                } else {
                    [0.0; 2]
                });
            }
            q += nv * stride;
            if sub_type == SUB_WEIGHTED {
                let c = records(d, q, nv, 4)?;
                m.colors = Some(c.map(|c| [c[0], c[1], c[2], c[3]]).collect());
            }
        } else {
            m.normals = vec![[0.0, 0.0, 1.0]; nv];
            m.tangents = vec![[0.0, 0.0, 1.0, 128.0]; nv];
            m.uvs = vec![[0.0; 2]; nv];
        }

        if prim.weighted() {
            let skin = u32_at(d, p + 16)? as usize;
            if skin != 0 && nv != 0 {
                let (mut js, mut ws) = (Vec::with_capacity(nv), Vec::with_capacity(nv));
                for (i, r) in records(d, skin, nv, 8)?.enumerate() {
                    ws.push([0, 1, 2, 3].map(|k| r[k] as f32 / 255.0));
                    let packed = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
                    let b = |s: u32| (packed >> s & 0x3FF) as u16;
                    js.push([b(0), b(10), b(20), last.get(i).copied().unwrap_or(0)]);
                }
                (m.joints, m.weights) = (Some(js), Some(ws));
            }
        }
        prim.meshes.push(m);
    }
    Ok(prim)
}
