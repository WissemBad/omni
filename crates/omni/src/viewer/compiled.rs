//! Readers for the compiled Source files (.mdl .vvd .vtx .phy .vmt .vtf): the data behind the viewer. Everything here is
//! read-only and only looks at files, never at a game.
//!
//! Source is Z-up in inches. [`to_view`] converts to what the 3D viewer shows (Y-up, metres), the mapping of
//! [`crate::preview`], so overlays (bones, hitboxes...) line up with the meshes.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::geom::{apply, M4};
use crate::targets::source::build::UNITS_PER_METER;
use crate::targets::source::mdlread::{self, Data, Mdl};
use crate::text::{latin1, round_to};

const MDL_FLAGS: [(i32, &str); 8] = [
    (0x1, "hitbox auto"),
    (0x2, "envmap"),
    (0x4, "opaque forcé"),
    (0x8, "translucide 2 passes"),
    (0x10, "prop statique"),
    (0x20, "framebuffer"),
    (0x80, "bump"),
    (0x10000, "sans ombre"),
];

pub type Point = [f64; 3];

/// Source (Z up, inches) -> viewer (Y up, metres).
pub fn to_view(p: Point) -> Point {
    [p[0], p[2], -p[1]].map(|x| x / UNITS_PER_METER)
}

fn shown(p: Point) -> Point {
    to_view(p).map(|x| round_to(x, 5))
}

fn wide(p: [f32; 3]) -> Point {
    p.map(f64::from)
}

/// The eight corners of a box, placed by a matrix.
fn corners([lo, hi]: [[f32; 3]; 2], m: Option<&M4>) -> Vec<Point> {
    let (lo, hi) = (wide(lo), wide(hi));
    (0..8)
        .map(|i| [(0, 4), (1, 2), (2, 1)].map(|(a, bit)| if i & bit == 0 { lo[a] } else { hi[a] }))
        .map(|p| shown(m.map_or(p, |m| apply(m, p))))
        .collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Mesh {
    pub skinref: usize,
    pub vertices: i32,
    /// First vertex in the .vvd.
    #[serde(skip)]
    first: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubModel {
    pub name: String,
    pub vertices: i32,
    pub meshes: Vec<Mesh>,
    pub triangles: usize,
    pub empty: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct BodyPart {
    pub name: String,
    pub base: i32,
    pub models: Vec<SubModel>,
}

/// A compiled model: what the viewer lists (`info`, plain JSON) and what it is drawn from.
pub struct Model {
    pub mdl: Mdl,
    pub world: Vec<M4>,
    pub bodyparts: Vec<BodyPart>,
    pub textures: Vec<String>,
    pub cdtextures: Vec<String>,
    /// Texture of each skin reference, per skin.
    pub skins: Vec<Vec<usize>>,
    pub mass: f64,
    pub info: Value,
}

impl Model {
    /// The textures the skin table refers to, in order: the materials of the viewer.
    pub fn used_textures(&self) -> Vec<usize> {
        let mut used: Vec<usize> = self.skins.iter().flatten().copied().collect();
        used.sort_unstable();
        used.dedup();
        if used.is_empty() {
            used = (0..self.textures.len()).collect();
        }
        used
    }
}

fn sequences(d: &Data) -> Result<Vec<Value>> {
    let mut anims = Vec::new();
    for o in d.table(0, 180, 100)? {
        anims.push((d.f::<1>(o + 8)?[0], d.i32(o + 16)?));
    }
    let mut out = Vec::new();
    for o in d.table(0, 188, 212)? {
        let blends = d.i32(o + 56)?;
        let anim = d
            .at(o, o + 60)
            .ok()
            .and_then(|a| Some(i16::from_le_bytes(d.0.get(a..a + 2)?.try_into().ok()?)));
        let anim = anim
            .filter(|_| blends != 0)
            .and_then(|a| anims.get(usize::try_from(a).ok()?));
        let (fps, frames) = anim.copied().unwrap_or_default();
        let activity = if d.i32(o + 8)? != 0 {
            d.text(o, o + 8)?
        } else {
            String::new()
        };
        out.push(
            json!({"name": d.text(o, o + 4)?, "activity": activity, "loop": d.i32(o + 12)? & 1 != 0,
                        "frames": frames, "fps": round_to(fps.into(), 2), "blends": blends, "events": d.i32(o + 24)?}),
        );
    }
    Ok(out)
}

pub fn read_mdl(bytes: &[u8]) -> Result<Model> {
    let mdl = mdlread::read(bytes)?;
    let d = Data(bytes);
    let textures = d
        .table(0, 204, 64)?
        .into_iter()
        .map(|o| d.text(o, o))
        .collect::<Result<Vec<_>>>()?;
    let folder = |o: usize| Ok(d.text(0, o)?.replace('\\', "/").trim_matches('/').to_string());
    let cdtextures = d
        .table(0, 212, 4)?
        .into_iter()
        .map(folder)
        .collect::<Result<Vec<_>>>()?;

    let refs = d.i32(220)?.max(0);
    let mut skins = Vec::new();
    if refs > 0 {
        for o in d.items(d.i32(224)?, d.at(0, 228)?, refs as usize * 2)? {
            let row = bytes[o..o + refs as usize * 2].as_chunks::<2>().0;
            skins.push(
                row.iter()
                    .map(|b| usize::from(u16::from_le_bytes(*b)))
                    .collect::<Vec<_>>(),
            );
        }
    }

    let mut bodyparts = Vec::new();
    for bo in d.table(0, 232, 16)? {
        let mut models = Vec::new();
        for mo in d.items(d.i32(bo + 4)?, d.at(bo, bo + 12)?, 148)? {
            let mut meshes = Vec::new();
            let start = d.i32(mo + 84)?.max(0) as usize / 48;
            for so in d.table(mo, mo + 72, 116)? {
                meshes.push(Mesh {
                    skinref: d.i32(so)?.max(0) as usize,
                    vertices: d.i32(so + 8)?,
                    first: start + d.i32(so + 12)?.max(0) as usize,
                });
            }
            let full = d.string(mo)?;
            let name = full.rsplit_once('.').map_or(full.as_str(), |(n, _)| n);
            models.push(SubModel {
                name: if full.is_empty() {
                    format!("option {}", models.len())
                } else {
                    name.into()
                },
                vertices: d.i32(mo + 80)?,
                meshes,
                triangles: 0,
                empty: true,
            });
        }
        bodyparts.push(BodyPart {
            name: d.text(bo, bo)?,
            base: d.i32(bo + 8)?,
            models,
        });
    }

    let mut poseparams = Vec::new();
    for o in d.table(0, 300, 20)? {
        let [lo, hi] = d.f(o + 8)?.map(|x| round_to(x.into(), 3));
        poseparams.push(json!({"name": d.text(o, o)?, "min": lo, "max": hi}));
    }

    let world = mdlread::world_transforms(&mdl.bones);
    let boxed = |h: &mdlread::Hitbox| {
        let size = [0, 1, 2].map(|i| round_to(f64::from(h.max[i] - h.min[i]) / UNITS_PER_METER * 100.0, 1));
        json!({"bone": h.bone, "group": h.group, "name": h.name, "size": size,
               "corners": corners([h.min, h.max], world.get(h.bone))})
    };
    let bones = mdl.bones.iter().zip(&world).map(|(b, w)| {
        json!({"name": b.name, "parent": b.parent, "flags": b.flags, "pos": shown([w[0][3], w[1][3], w[2][3]])})
    });
    let attached = mdl.attachments.iter().filter_map(|a| {
        let w = world.get(a.bone)?;
        let at = |p: Point| {
            let l = |r: usize| {
                (0..3).map(|c| f64::from(a.local[r * 4 + c]) * p[c]).sum::<f64>() + f64::from(a.local[r * 4 + 3])
            };
            shown(apply(w, [l(0), l(1), l(2)]))
        };
        let axes = [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 2.0]].map(at);
        Some(json!({"name": a.name, "bone": a.bone, "origin": at([0.0; 3]), "axes": axes}))
    });
    let chains = mdl.ikchains.iter().map(|c| {
        let names: Vec<&str> = c
            .bones
            .iter()
            .filter_map(|b| Some(mdl.bones.get(*b)?.name.as_str()))
            .collect();
        json!({"name": c.name, "bones": names})
    });
    let view = [d.f(128)?, d.f(140)?];
    let flags = d.i32(152)?;
    let mass = round_to(d.f::<1>(328)?[0].into(), 2);
    let info = json!({
        "name": latin1(bytes[12..76].split(|b| *b == 0).next().unwrap_or_default()),
        "version": d.i32(4)?,
        "checksum": format!("{:08X}", d.i32(8)?),
        "length": d.i32(76)?,
        "mass": mass,
        "contents": d.i32(332)?,
        "surfaceprop": mdl.surfaceprop,
        "flags": MDL_FLAGS.iter().filter(|(b, _)| flags & b != 0).map(|(_, n)| *n).collect::<Vec<_>>(),
        "hull": mdl.hull.map(wide),
        "view": view.map(wide),
        "eye": shown(wide(mdl.eye_position)),
        "hull_box": corners(mdl.hull, None),
        "view_box": corners(view, None),
        "bones": bones.collect::<Vec<_>>(),
        "textures": textures,
        "cdtextures": cdtextures,
        "skins": skins,
        "skinrefs": refs,
        "sequences": sequences(&d).unwrap_or_default(),
        "poseparams": poseparams,
        "hitboxes": mdl.hitboxes.iter().map(boxed).collect::<Vec<_>>(),
        "attachments": attached.collect::<Vec<_>>(),
        "includes": mdl.includes,
        "ikchains": chains.collect::<Vec<_>>(),
        "ikautoplay": mdl.iklocks.len(),
    });
    Ok(Model {
        mdl,
        world,
        bodyparts,
        textures,
        cdtextures,
        skins,
        mass,
        info,
    })
}

// ---- .vvd / .vtx ---------------------------------------------------------------------------------------------
/// The triangles of one mesh: vertices of the whole model.
pub struct Drawn {
    pub bodypart: usize,
    pub model: usize,
    pub mesh: usize,
    pub skinref: usize,
    pub indices: Vec<u32>,
}

/// Source units.
pub struct Geometry {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// The bones that move each vertex (up to three) and their weights (one bone: 1, 0, 0).
    pub bones: Vec<[u16; 3]>,
    pub weights: Vec<[f32; 3]>,
    pub meshes: Vec<Drawn>,
}

/// The switch point of each level of detail (distance metric, as compiled by `$lod`); one level at least.
pub fn lod_switches(vtx: &[u8]) -> Result<Vec<f32>> {
    let d = Data(vtx);
    let mut out = Vec::new();
    if let Some(part) = d.table(0, 28, 8)?.first() {
        if let Some(model) = d.table(*part, *part, 8)?.first() {
            for lod in d.table(*model, *model, 12)? {
                out.push(d.f::<1>(lod + 8)?[0]);
            }
        }
    }
    out.resize(d.i32(20)?.clamp(1, 8) as usize, 0.0);
    Ok(out)
}

/// Triangles of the mesh whose header is at `mesh`, by vertices of the mesh.
fn strips(d: &Data, mesh: usize) -> Result<Vec<u32>> {
    let u16_at = |o: usize| u32::from(u16::from_le_bytes([d.0[o], d.0[o + 1]]));
    let mut out = Vec::new();
    for group in d.table(mesh, mesh, 25)? {
        let vertices: Vec<u32> = d.table(group, group, 9)?.into_iter().map(|v| u16_at(v + 4)).collect();
        let mut order = Vec::new();
        for i in d.table(group, group + 8, 2)? {
            order.push(*vertices.get(u16_at(i) as usize).context("modèle Source invalide")?);
        }
        for strip in d.table(group, group + 16, 27)? {
            let (n, first) = (d.i32(strip)?.max(0) as usize, d.i32(strip + 4)?.max(0) as usize);
            let part = order.get(first..first + n).context("modèle Source tronqué")?;
            if d.0[strip + 18] & 1 != 0 {
                out.extend_from_slice(part); // a list of triangles
            } else {
                for (i, t) in part.windows(3).enumerate() {
                    out.extend(if i % 2 == 0 {
                        [t[0], t[1], t[2]]
                    } else {
                        [t[1], t[0], t[2]]
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Vertices (with the .vvd fixups of the level) and the triangles of every mesh, in the glTF winding.
pub fn read_geometry(model: &Model, vvd: &[u8], vtx: &[u8], lod: usize) -> Result<Geometry> {
    let d = Data(vvd);
    ensure!(vvd.starts_with(b"IDSV"), "ce n’est pas un fichier .vvd");
    let start = d.at(0, 56)?;
    let mut order: Vec<usize> = Vec::new();
    let fixups = d.table(0, 48, 12)?;
    let have = vvd.len().saturating_sub(start) / 48;
    for o in &fixups {
        let (level, first, n) = (d.i32(*o)?, d.i32(o + 4)?.max(0) as usize, d.i32(o + 8)?.max(0) as usize);
        if level >= lod as i32 {
            ensure!(first + n <= have, "fichier .vvd tronqué");
            order.extend(first..first + n);
        }
    }
    if fixups.is_empty() {
        order.extend(0..(d.i32(16)?.max(0) as usize).min(have));
    }
    let mut g = Geometry {
        positions: Vec::with_capacity(order.len()),
        normals: Vec::with_capacity(order.len()),
        uvs: Vec::with_capacity(order.len()),
        bones: Vec::with_capacity(order.len()),
        weights: Vec::with_capacity(order.len()),
        meshes: Vec::new(),
    };
    for i in order {
        let o = start + i * 48;
        let bound = usize::from(vvd[o + 15]);
        let mut weights: [f32; 3] = d.f(o)?;
        let mut bones = [vvd[o + 12], vvd[o + 13], vvd[o + 14]].map(u16::from);
        for k in bound.min(3)..3 {
            (weights[k], bones[k]) = (0.0, 0);
        }
        if bound <= 1 {
            weights[0] = 1.0; // the file may leave the weight of a single bone empty
        }
        g.bones.push(bones);
        g.weights.push(weights);
        g.positions.push(d.f(o + 16)?);
        g.normals.push(d.f(o + 28)?);
        g.uvs.push(d.f(o + 40)?);
    }

    let x = Data(vtx);
    for (b, part) in x.table(0, 28, 8)?.into_iter().enumerate() {
        for (m, at) in x.table(part, part, 8)?.into_iter().enumerate() {
            let Some(level) = x.table(at, at, 12)?.get(lod).copied() else {
                continue;
            };
            let meshes = model
                .bodyparts
                .get(b)
                .and_then(|p| p.models.get(m))
                .map_or(&[][..], |m| &m.meshes);
            for (k, (mesh, o)) in meshes.iter().zip(x.table(level, level, 9)?).enumerate() {
                let mut indices: Vec<u32> = strips(&x, o)?.into_iter().map(|i| i + mesh.first as u32).collect();
                indices.truncate(indices.len() / 3 * 3);
                if indices.iter().max().is_some_and(|i| (*i as usize) < g.positions.len()) {
                    g.meshes.push(Drawn {
                        bodypart: b,
                        model: m,
                        mesh: k,
                        skinref: mesh.skinref,
                        indices,
                    });
                }
            }
        }
    }
    wind(&mut g);
    Ok(g)
}

/// Source winds triangles the other way round: flip them when the geometry disagrees with the vertex normals.
fn wind(g: &mut Geometry) {
    let (mut agree, mut disagree) = (0, 0);
    for m in g.meshes.iter().take(40) {
        for t in m.indices.as_chunks::<3>().0.iter().take(1000) {
            let [a, b, c] = t.map(|i| wide(g.positions[i as usize]));
            let sub = |p: Point, q: Point| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
            let (u, v) = (sub(b, a), sub(c, a));
            let face = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let side: f64 = t
                .iter()
                .map(|i| {
                    (0..3)
                        .map(|k| face[k] * f64::from(g.normals[*i as usize][k]))
                        .sum::<f64>()
                })
                .sum();
            agree += usize::from(side > 0.0);
            disagree += usize::from(side < 0.0);
        }
    }
    if disagree > agree {
        for t in g.meshes.iter_mut().flat_map(|m| m.indices.as_chunks_mut::<3>().0) {
            t.swap(0, 2);
        }
    }
}

// ---- .vmt ----------------------------------------------------------------------------------------------------
#[derive(Debug, Default, PartialEq)]
pub struct Vmt {
    pub shader: String,
    /// Keys in lower case.
    pub params: IndexMap<String, String>,
    /// Names of the blocks of the material (Proxies...).
    pub blocks: Vec<String>,
}

pub fn parse_vmt(text: &str) -> Vmt {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""((?:[^"\\]|\\.)*)"|([{}])|//[^\n]*|([^\s"{}]+)"#).unwrap());
    let mut out = Vmt::default();
    let mut depth = 0;
    let mut key: Option<String> = None;
    let words = TOKEN.captures_iter(text).filter_map(|c| {
        let brace = c.get(2).is_some();
        let word = c.get(1).or(c.get(2)).or(c.get(3))?;
        Some((brace, word.as_str()))
    });
    for (i, (brace, word)) in words.enumerate() {
        match (brace, word, depth) {
            (false, _, 0) if i == 0 => out.shader = word.into(),
            (true, "{", _) => {
                out.blocks.extend(key.take().filter(|_| depth == 1));
                depth += 1;
            }
            (true, _, _) => {
                depth -= 1;
                key = None;
                if depth <= 0 {
                    break;
                }
            }
            (_, _, 1) => match key.take() {
                Some(k) => _ = out.params.insert(k, word.into()),
                None => key = Some(word.to_lowercase()),
            },
            _ => {}
        }
    }
    out
}

// ---- .vtf ----------------------------------------------------------------------------------------------------
const VTF_FORMATS: [(i32, &str); 25] = [
    (0, "RGBA8888"),
    (1, "ABGR8888"),
    (2, "RGB888"),
    (3, "BGR888"),
    (4, "RGB565"),
    (5, "I8"),
    (6, "IA88"),
    (7, "P8"),
    (8, "A8"),
    (11, "ARGB8888"),
    (12, "BGRA8888"),
    (13, "DXT1"),
    (14, "DXT3"),
    (15, "DXT5"),
    (16, "BGRX8888"),
    (17, "BGR565"),
    (18, "BGRX5551"),
    (19, "BGRA4444"),
    (20, "DXT1A"),
    (21, "BGRA5551"),
    (22, "UV88"),
    (23, "UVWQ8888"),
    (24, "RGBA16161616F"),
    (25, "RGBA16161616"),
    (26, "UVLX8888"),
];
const WITH_ALPHA: [i32; 13] = [0, 1, 6, 8, 11, 12, 14, 15, 19, 20, 21, 24, 25];
const VTF_FLAGS: [(i32, &str); 12] = [
    (0x1, "pointsample"),
    (0x2, "trilinear"),
    (0x4, "clamp S"),
    (0x8, "clamp T"),
    (0x10, "anisotropic"),
    (0x80, "normal"),
    (0x100, "sans mip"),
    (0x200, "sans LOD"),
    (0x1000, "alpha 1 bit"),
    (0x2000, "alpha 8 bits"),
    (0x4000, "envmap"),
    (0x8000, "render target"),
];

/// What the header of a texture says.
#[derive(Clone, Debug, Serialize)]
pub struct TextureFacts {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub mips: u8,
    pub frames: u32,
    pub version: String,
    pub flags: Vec<&'static str>,
    pub reflectivity: [f64; 3],
    pub bytes: u64,
    pub alpha: bool,
}

pub fn vtf_facts(path: &Path) -> Result<TextureFacts> {
    let mut b = [0u8; 64];
    std::io::Read::read_exact(&mut std::fs::File::open(path)?, &mut b)?;
    ensure!(b.starts_with(b"VTF\0"), "ce n’est pas une texture Source");
    let d = Data(&b);
    let u16_at = |o: usize| u32::from(u16::from_le_bytes([b[o], b[o + 1]]));
    let (flags, format) = (d.i32(20)?, d.i32(52)?);
    let name = VTF_FORMATS.iter().find(|f| f.0 == format);
    Ok(TextureFacts {
        width: u16_at(16),
        height: u16_at(18),
        format: name.map_or_else(|| format!("#{format}"), |f| f.1.into()),
        mips: b[56],
        frames: u16_at(24),
        version: format!("{}.{}", d.i32(4)?, d.i32(8)?),
        flags: VTF_FLAGS
            .iter()
            .filter(|(bit, _)| flags & bit != 0)
            .map(|f| f.1)
            .collect(),
        reflectivity: d.f(32)?.map(|x| round_to(x.into(), 3)),
        bytes: crate::files::size(path),
        alpha: WITH_ALPHA.contains(&format),
    })
}

// ---- .phy ----------------------------------------------------------------------------------------------------
#[derive(Debug, Default)]
pub struct Solids {
    /// Triangles of each piece (three points each), Source units, in the space of its bone.
    pub pieces: Vec<Vec<Point>>,
    pub text: String,
}

/// Triangles of a compact surface: a tree of convex pieces, those of its leaves.
fn ledges(d: &Data, root: usize) -> Result<Vec<Point>> {
    let mut out = Vec::new();
    let mut nodes = vec![root];
    let mut seen = 0;
    while let Some(node) = nodes.pop() {
        seen += 1;
        ensure!(seen < d.0.len() / 28 + 2, "collision invalide");
        if d.i32(node)? != 0 {
            nodes.push(d.at(node, node)?);
            nodes.push(node + 28);
            continue;
        }
        let ledge = d.at(node, node + 4)?;
        let points = d.at(ledge, ledge)?;
        let n = d.i32(ledge + 12)? & 0xFFFF;
        for t in d.items(n, ledge + 16, 16)? {
            for edge in 0..3 {
                let i = d.i32(t + 4 + edge * 4)? as usize & 0xFFFF;
                let [x, y, z] = wide(d.f(points + i * 16)?);
                // the physics engine works in metres, Y down
                out.push([x, z, -y].map(|v| v * UNITS_PER_METER));
            }
        }
    }
    Ok(out)
}

pub fn read_phy(bytes: &[u8]) -> Result<Solids> {
    let d = Data(bytes);
    let mut at = d.at(0, 0)?;
    let mut out = Solids::default();
    for _ in 0..d.i32(8)? {
        let surface = at + 4 + 28; // size, then the header of the engine around the compact surface
        let points = ledges(&d, d.at(surface, surface + 32)?)?;
        if !points.is_empty() {
            out.pieces.push(points);
        }
        at = d.at(at + 4, at)?;
    }
    if at < bytes.len() {
        out.text = latin1(bytes[at..].split(|b| *b == 0).next().unwrap_or_default());
    }
    Ok(out)
}

/// The pieces where the viewer shows them: piece `i` of a ragdoll belongs to the bone whose physics bone is `i`; a prop
/// has a single bone at the origin.
pub fn solids_in_view(model: &Model, solids: &Solids) -> Vec<Vec<f64>> {
    let place = |(i, piece): (usize, &Vec<Point>)| {
        let bone = model
            .mdl
            .bones
            .iter()
            .position(|b| b.physics_bone == i as i32)
            .unwrap_or(0);
        let world = model.world.get(bone);
        piece
            .iter()
            .flat_map(|p| shown(world.map_or(*p, |m| apply(m, *p))))
            .collect()
    };
    solids.pieces.iter().enumerate().map(place).collect()
}

/// Triangles of each (body part, model).
pub fn triangles(g: &Geometry) -> HashMap<(usize, usize), usize> {
    let mut n = HashMap::new();
    for m in &g.meshes {
        *n.entry((m.bodypart, m.model)).or_default() += m.indices.len() / 3;
    }
    n
}

/// The vertices some triangles use, in order, and the triangles by their rank.
pub fn compact(indices: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let mut rank: BTreeMap<u32, u32> = indices.iter().map(|i| (*i, 0)).collect();
    for (n, r) in rank.values_mut().enumerate() {
        *r = n as u32;
    }
    (
        rank.keys().copied().collect(),
        indices.iter().map(|i| rank[i]).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn materials_are_parsed() {
        let v = parse_vmt("\"VertexLitGeneric\"\n{\n  \"$BaseTexture\" \"a\\b\" // note\n  $alphatest 1\n  Proxies { X { a b } }\n  $nocull 1\n}\n");
        assert_eq!(
            (v.shader.as_str(), v.blocks),
            ("VertexLitGeneric", vec!["proxies".to_string()])
        );
        let params: Vec<(&str, &str)> = v.params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            params,
            [("$basetexture", "a\\b"), ("$alphatest", "1"), ("$nocull", "1")]
        );
        assert_eq!(parse_vmt(""), Vmt::default());
    }

    #[test]
    fn broken_files_are_refused() {
        assert!(read_mdl(b"IDST").is_err());
        let mut head = vec![0u8; 400];
        head[..4].copy_from_slice(b"IDST");
        head[204..208].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(read_mdl(&head).is_err());
        assert!(read_phy(&[0; 40]).unwrap().pieces.is_empty());
        let mut loops = vec![0u8; 200];
        loops[0] = 16;
        loops[8] = 1;
        loops[16 + 4 + 28 + 32] = 60;
        loops[108] = 28;
        loops[136..140].copy_from_slice(&(-28i32).to_le_bytes()); // back to the root
        assert!(read_phy(&loops).is_err());
    }

    #[test]
    fn vertices_are_compacted() {
        assert_eq!(compact(&[7, 3, 7, 9]), (vec![3, 7, 9], vec![1, 0, 1, 2]));
    }
}
