//! Material variants of props, read from the game's entity templates.
//!
//! The same mesh is often placed through several templates that recolour or re-material it: tintable props (colour-mask
//! constants), painted/rusty/clean versions (material overwrites), lights (emissive colours). Each template referencing a
//! mesh is resolved like an outfit part (see `outfit`): material overwrites are properties named CRC32(slot .mi path)
//! holding another material instance, colours are parameter values on material entities. Distinct results become Source
//! skins of the converted prop.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use indexmap::IndexMap;
use serde_json::{json, Map, Value as Json};

use super::entity::{numbers, Prop};
use super::outfit::{frozen, MatEnt, Props, Walk};
use super::Glacier;
use crate::memo::DiskMemo;
use crate::sources::Variant;
use crate::{files, text};

/// Larger templates are level scenes: per-instance tweaks, not variants.
const MAX_PRIMS: usize = 64;
/// With the mesh's own materials, the 32 skins of Source.
const MAX_VARIANTS: usize = 31;
/// The version is bumped when the resolution below changes.
static MEMO: DiskMemo = DiskMemo::new("prop_variants", "2");

#[derive(Default)]
pub struct PropVariants {
    /// mesh -> templates that place it
    uses: OnceLock<HashMap<u64, Vec<u64>>>,
    signature: OnceLock<String>,
}

impl PropVariants {
    pub fn uses(&self, src: &Glacier) -> &HashMap<u64, Vec<u64>> {
        self.uses.get_or_init(|| {
            let a = &src.archive;
            if a.store().is_some() {
                return index(src); // the packages keep every reference in memory
            }
            // an extracted tree: one small file per template, kept until the folders change
            let file = src.config.cache().join(format!("templates_{}.json", src.id));
            let sig = json!([a.signature("TEMP"), a.signature("PRIM")]);
            if let Some(d) = files::read_json(&file).filter(|d| d["sig"] == sig) {
                let hash = |s: &Json| s.as_str().and_then(|s| text::unkey(s).ok());
                let list = |v: &Json| v.as_array().into_iter().flatten().filter_map(hash).collect();
                return d["uses"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| Some((text::unkey(k).ok()?, list(v))))
                    .collect();
            }
            let uses = index(src);
            let table: Map<String, Json> = uses
                .iter()
                .map(|(k, v)| (text::key(*k), v.iter().map(|t| text::key(*t)).collect()))
                .collect();
            if let Err(e) = files::write(&file, json!({"sig": sig, "uses": table}).to_string()) {
                log::debug!("{}: {e}", file.display());
            }
            uses
        })
    }

    /// Only the templates that change something, each result once. Kept on disk (resolving the templates reads thousands
    /// of files) under the signature of the game's data, so a game update computes them again.
    pub fn get(&self, src: &Glacier, prim: u64) -> Vec<Variant> {
        let sig = self.signature.get_or_init(|| {
            let kinds = ["TEMP", "TBLU", "MATI", "MATT", "ASET", "PRIM"];
            let all: Vec<Json> = kinds.iter().map(|k| src.archive.signature(k)).collect();
            json!([src.archive.root(), all]).to_string()
        });
        let key = MEMO.key().with(prim.to_le_bytes()).with(sig).finish();
        if let Some(v) = MEMO.get(&key).and_then(|v| serde_json::from_slice(&v).ok()) {
            return v;
        }
        let out = self.resolve(src, prim);
        MEMO.put(&key, serde_json::to_vec(&out).expect("variants serialise"));
        out
    }

    fn resolve(&self, src: &Glacier, prim: u64) -> Vec<Variant> {
        let slots = src.outfits.slot_mati(src, prim);
        if slots.is_empty() {
            return Vec::new();
        }
        let paths = src.outfits.slot_paths(src, prim, 0);
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        for t in self.uses(src).get(&prim).into_iter().flatten() {
            let mut walk = Walk {
                all: Some(Vec::new()),
                ..Default::default()
            };
            let (_, mats) = src.outfits.expand(src, *t, &Props::new(), "", 0, &mut walk);
            let mut overwrite = HashMap::new();
            for (id, p) in walk.all.iter().flatten().flat_map(|p| p.iter()) {
                if let Some((slot, m)) = paths.get(id).zip(p.resource()) {
                    if src.archive.has("MATI", m) {
                        overwrite.insert(*slot, m);
                    }
                }
            }
            let mut rows: IndexMap<u64, (u64, IndexMap<&str, &Prop>)> = IndexMap::new();
            for s in &slots {
                let last = *overwrite.get(s).unwrap_or(s);
                let mine = mats.iter().filter(|m| m.mati == last).flat_map(MatEnt::values);
                rows.insert(*s, (last, mine.map(|p| (p.name.as_str(), p)).collect()));
            }
            if rows.iter().all(|(s, (f, p))| f == s && p.is_empty()) {
                continue;
            }
            let mut id: Vec<_> = rows
                .iter()
                .map(|(s, (f, p))| {
                    let mut p: Vec<_> = p.iter().map(|(k, p)| (*k, frozen(&p.value))).collect();
                    p.sort();
                    (*s, *f, p)
                })
                .collect();
            id.sort();
            if !seen.insert(format!("{id:?}")) {
                continue;
            }
            let params = |p: IndexMap<&str, &Prop>| {
                p.into_iter()
                    .filter_map(|(k, p)| Some((k.to_string(), numbers(&p.value)?)))
                    .collect()
            };
            out.push(
                rows.into_iter()
                    .map(|(s, (f, p))| (text::key(s), (text::key(f), params(p))))
                    .collect(),
            );
            if out.len() >= MAX_VARIANTS {
                break;
            }
        }
        out
    }
}

fn index(src: &Glacier) -> HashMap<u64, Vec<u64>> {
    let prims = src.archive.index("PRIM");
    let temps: Vec<u64> = src.archive.index("TEMP").keys().copied().collect();
    let mut out: HashMap<u64, Vec<u64>> = HashMap::new();
    for (t, refs) in temps.iter().zip(src.archive.refs_many("TEMP", &temps)) {
        let mut used: Vec<u64> = refs.unwrap_or_default().into_iter().map(|r| r.0).collect();
        used.retain(|r| prims.contains_key(r));
        if used.len() <= MAX_PRIMS {
            for p in used {
                out.entry(p).or_default().push(*t);
            }
        }
    }
    out
}
