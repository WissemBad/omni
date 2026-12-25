//! A synthetic HITMAN 3 installation, laid out like the real one (`Runtime/chunk0.rpkg`, `Retail/HITMAN3.exe`): one
//! prop, one material, one texture. It is enough to run omni from the game folder to the converted model without any
//! game file.

mod smoke;

use std::path::Path;

use anyhow::Result;
pub use smoke::{install, run, smoke};

pub const PRIM: u64 = 0x0011_2233_4455_6601;
pub const MATI: u64 = 0x0011_2233_4455_6602;
pub const TEXT: u64 = 0x0011_2233_4455_6603;

/// Names of the resources, in the format of the community list omni downloads.
pub const NAMES: &str = "# test\n\
    0011223344556601.PRIM,[assembly:/_pro/environment/geometry/props/crate.wl2?/crate_a.prim].pc_prim\n\
    0011223344556602.MATI,[assembly:/_pro/environment/materials/crate.mi].pc_mi\n\
    0011223344556603.TEXT,[assembly:/_pro/environment/textures/crate.texture?/diffuse_a.tex](ascolormap).pc_tex\n";

/// Little-endian values appended to a file being written.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u16(&mut self, v: &[u16]) -> &mut Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn u32(&mut self, v: &[u32]) -> &mut Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn f32(&mut self, v: &[f32]) -> &mut Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend(v);
        self
    }
    fn at(&self) -> u32 {
        self.0.len() as u32
    }
    /// Write `value` over the four bytes kept at `place`.
    fn point(&mut self, place: u32, value: u32) {
        self.0[place as usize..place as usize + 4].copy_from_slice(&value.to_le_bytes());
    }
}

const BOX: [f32; 6] = [-1.0, -1.0, 0.0, 1.0, 1.0, 0.0];

/// A mesh: one quad (4 vertices, 2 triangles), 16-bit positions with a scale and a bias.
fn prim() -> Vec<u8> {
    let mut o = Out::default();
    o.u32(&[0, 0]);
    let header = o.at();
    o.bytes(&[0, 0]).u16(&[1]).u32(&[0, u32::MAX, 1]);
    let table_at = o.at();
    o.u32(&[0]).f32(&BOX);
    let table = o.at();
    o.u32(&[0]);
    let object = o.at();
    let object_header = |o: &mut Out| {
        o.bytes(&[0, 0])
            .u16(&[2])
            .bytes(&[0, 0, 0xFF, 0, 0, 0])
            .u16(&[0])
            .u32(&[0, 0])
            .f32(&BOX);
    };
    object_header(&mut o);
    let list_at = o.at();
    o.u32(&[0])
        .f32(&[1.0; 4])
        .f32(&[0.0; 4])
        .f32(&[1.0, 1.0, 0.0, 0.0])
        .u32(&[0]);
    let list = o.at();
    o.u32(&[0]);
    let sub = o.at();
    object_header(&mut o);
    let fields = o.at();
    o.u32(&[4, 0, 6, 0, 0, 0, 0, 1, 0]);
    let vertices = o.at();
    for (x, y) in [(-1i16, -1i16), (1, -1), (1, 1), (-1, 1)] {
        o.u16(&[(x * 32767) as u16, (y * 32767) as u16, 0, 0]);
    }
    for (u, v) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
        // normal, tangent, bitangent, UV
        o.bytes(&[128, 128, 255, 255, 255, 128, 128, 255, 128, 255, 128, 255])
            .u16(&[u * 32767, v * 32767]);
    }
    o.bytes(&[255; 16]);
    let indices = o.at();
    o.u16(&[0, 1, 2, 0, 2, 3]);
    for (place, value) in [
        (0, header),
        (table_at, table),
        (table, object),
        (list_at, list),
        (list, sub),
        (fields + 4, vertices),
        (fields + 16, indices),
    ] {
        o.point(place, value);
    }
    o.0
}

/// A material: one texture slot, one number, opaque.
fn mati() -> Vec<u8> {
    let mut strings = Out::default();
    let mut name = |s: &str| {
        let at = 4 + strings.at();
        strings.bytes(s.as_bytes()).bytes(&[0]);
        at
    };
    let (class, instance) = (name("standard"), name("inst"));
    let (slot, value, blend) = (name("mapTexture2D_01"), name("mapRoughness"), name("Opaque"));
    let header = 4 + strings.at();
    let props = header + 0x20;
    let (children, texture, number) = (props + 16, props + 5 * 16, props + 7 * 16);
    let mut o = Out::default();
    o.u32(&[header])
        .bytes(&strings.0)
        .u32(&[class, 1, 0, 0, u32::MAX, 0, 0, props]);
    let mut prop = |tag: &[u8; 4], data: u32, count: u32, kind: u32| {
        o.bytes(&[tag[3], tag[2], tag[1], tag[0]]).u32(&[data, count, kind]);
    };
    prop(b"INST", children, 4, 3);
    prop(b"NAME", instance, 0, 1);
    prop(b"TEXT", texture, 2, 3);
    prop(b"FLTV", number, 2, 3);
    prop(b"BMOD", blend, 0, 1);
    prop(b"NAME", slot, 0, 1);
    prop(b"TXID", 0, 1, 2);
    prop(b"NAME", value, 0, 1);
    prop(b"VALU", 0.5f32.to_bits(), 1, 0);
    o.0
}

/// A 4×4 BC1 texture with one mip, stored raw.
fn text() -> Vec<u8> {
    let mut d = vec![0u8; 0x98];
    let mut put = |at: usize, v: &[u8]| d[at..at + v.len()].copy_from_slice(v);
    put(0, &[1, 0]);
    put(12, &[4, 0, 4, 0, 0x49, 0, 1, 7]); // width, height, format, mip count, default mips
    put(0x18, &[8]);
    put(0x50, &[8]);
    put(0x8C, &[0x98]);
    d.extend([0xFF, 0xFF, 0, 0, 0, 0, 0, 0]);
    d
}

/// A package (RPKG v2) of `(hash, type, data, references)`; the first resource is compressed.
fn package(resources: &[(u64, &[u8; 4], Vec<u8>, &[u64])]) -> Vec<u8> {
    let stored: Vec<Vec<u8>> = resources
        .iter()
        .enumerate()
        .map(|(i, r)| {
            if i == 0 {
                lz4_flex::block::compress(&r.2)
            } else {
                r.2.clone()
            }
        })
        .collect();
    let mut infos = Out::default();
    for (_, kind, data, refs) in resources {
        let refs_size = if refs.is_empty() { 0 } else { 4 + 9 * refs.len() as u32 };
        infos
            .bytes(&[kind[3], kind[2], kind[1], kind[0]])
            .u32(&[refs_size, 0, data.len() as u32, 0, u32::MAX]);
        if !refs.is_empty() {
            infos
                .u32(&[refs.len() as u32 | 0xC000_0000])
                .bytes(&vec![0x1F; refs.len()]);
            for h in *refs {
                infos.bytes(&h.to_le_bytes());
            }
        }
    }
    let table = 20 * resources.len() as u32;
    let mut o = Out::default();
    o.bytes(b"2KPR")
        .u32(&[0])
        .bytes(&[0, 0, 0])
        .bytes(b"xx")
        .u32(&[resources.len() as u32, table, infos.at()]);
    let mut at = u64::from(o.at() + table + infos.at());
    for (i, r) in resources.iter().enumerate() {
        let packed = if i == 0 { stored[i].len() as u32 } else { 0 };
        o.bytes(&r.0.to_le_bytes()).bytes(&at.to_le_bytes()).u32(&[packed]);
        at += stored[i].len() as u64;
    }
    o.bytes(&infos.0);
    for b in &stored {
        o.bytes(b);
    }
    o.0
}

/// Make `folder` a HITMAN 3 installation.
pub fn write(folder: &Path) -> Result<()> {
    std::fs::create_dir_all(folder.join("Runtime"))?;
    std::fs::create_dir_all(folder.join("Retail"))?;
    std::fs::write(folder.join("Retail").join("HITMAN3.exe"), b"MZ")?;
    let all = [
        (PRIM, b"PRIM", prim(), &[MATI][..]),
        (MATI, b"MATI", mati(), &[TEXT][..]),
        (TEXT, b"TEXT", text(), &[][..]),
    ];
    std::fs::write(folder.join("Runtime").join("chunk0.rpkg"), package(&all))?;
    Ok(())
}
