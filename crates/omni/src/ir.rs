//! Neutral intermediate representation shared by every source and target.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use indexmap::IndexMap;

/// One draw call: geometry plus the key of the material it uses.
#[derive(Clone, Debug, Default)]
pub struct SubMesh {
    /// Metres, source frame.
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// Origin top-left (D3D convention).
    pub uvs: Vec<[f32; 2]>,
    /// Triangle list.
    pub indices: Vec<u32>,
    pub colors: Option<Vec<[u8; 4]>>,
    /// w = handedness.
    pub tangents: Option<Vec<[f32; 4]>>,
    /// Bone influences, `links` per vertex (4 for most games, up to 8 for Unreal).
    pub joints: Option<Vec<u16>>,
    pub weights: Option<Vec<f32>>,
    pub links: usize,
    pub material_key: String,
    pub lod_mask: u32,
    /// More than 0: overlay drawn on top of other geometry (decal layer).
    pub zbias: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextureRef {
    /// base | normal | srm | alpha | emissive | ao | detail_normal | other
    pub role: String,
    /// Original slot name in the source material.
    pub slot: String,
    /// Source-specific texture id (hash for Glacier).
    pub key: String,
    /// Packed surface map: one letter per RGBA channel (S specular level, R roughness, G gloss, M metallic,
    /// O occlusion, _ other); "" = role default.
    pub channels: String,
}

#[derive(Clone, Debug, Default)]
pub struct Material {
    /// Source-specific id (hash).
    pub key: String,
    /// Human readable, already game-safe.
    pub name: String,
    /// Original path/name in the source game (used for hints).
    pub source_name: String,
    pub textures: Vec<TextureRef>,
    pub params: Params,
    /// alpha_test, translucent, two_sided, class:<family>...
    pub flags: BTreeSet<String>,
    pub unknown_slots: Vec<String>,
}

impl Material {
    pub fn has(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }
    pub fn texture(&self, role: &str) -> Option<&TextureRef> {
        self.textures.iter().find(|t| t.role == role)
    }
    pub fn param(&self, name: &str) -> Option<&[f64]> {
        self.params.get(name).map(Vec::as_slice)
    }
    /// First flag `class:<family>`.
    pub fn family(&self) -> &str {
        self.flags.iter().find_map(|f| f.strip_prefix("class:")).unwrap_or("")
    }
}

/// Material parameters in the order of the file.
pub type Params = IndexMap<String, Vec<f64>>;

/// Raw texture as stored by the source game: per-mip block-compressed bytes, largest first.
#[derive(Clone, Debug, Default)]
pub struct TextureData {
    pub key: String,
    /// BC1 BC2 BC3 BC4 BC5 BC7 RGBA8 RG8 A8
    pub fmt: String,
    pub width: u32,
    pub height: u32,
    pub mips: Vec<(u32, u32, Vec<u8>)>,
}

/// Skeleton of a skinned model: bind pose in world space, source frame.
#[derive(Clone, Debug, Default)]
pub struct Rig {
    pub names: Vec<String>,
    pub parents: Vec<i64>,
    /// Row-major 4x4 matrices, column vectors (`p' = M p`).
    pub world: Vec<[[f64; 4]; 4]>,
}

#[derive(Clone, Debug, Default)]
pub struct Model {
    pub key: String,
    pub name: String,
    pub submeshes: Vec<SubMesh>,
    pub skinned: bool,
    pub warnings: Vec<String>,
    pub rig: Option<Arc<Rig>>,
    /// Level of detail this model holds, and the levels available in the source mesh.
    pub lod: u32,
    pub lods: Vec<u32>,
}

impl Model {
    pub fn triangles(&self) -> usize {
        self.submeshes.iter().map(|s| s.indices.len() / 3).sum()
    }
}

/// Tags of a sound, in the order they are written: title, album (event / conversation / bank), artist (speaker),
/// language, genre, comment.
pub type SoundMeta = IndexMap<String, String>;

/// One encoded sound as stored by a game: a byte range of `file` (the whole file when `size` < 0). `path` is the
/// readable output path proposed by the source (folders/name, no extension); `priority` ranks names when the same sound
/// is reached several ways (lower = better: real game path first).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoundRef {
    pub path: String,
    /// A path, `rpkg:<hash>.<type>` for a resource of Glacier packages, or the package path of an Unreal sound.
    pub file: String,
    pub offset: u64,
    pub size: i64,
    /// e.g. "WWES:01A4DD12C09497B9" or "WWEV:...#12"
    pub source_id: String,
    pub priority: i32,
    pub meta: SoundMeta,
}

impl SoundRef {
    /// The bytes of a sound stored in a plain file.
    pub fn read_file(&self) -> anyhow::Result<Vec<u8>> {
        let mut f = std::fs::File::open(&self.file)?;
        f.seek(SeekFrom::Start(self.offset))?;
        let mut out = Vec::new();
        if self.size < 0 {
            f.read_to_end(&mut out)?;
        } else {
            f.take(self.size as u64).read_to_end(&mut out)?;
        }
        Ok(out)
    }
}
