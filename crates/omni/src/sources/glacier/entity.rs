//! Glacier 2 entity templates, 007 First Light: TEMP (factory) + TBLU (blueprint), "BIN1" resources (layouts in
//! `omni_formats::entity`).
//!
//! Property names are CRC32 of the name; they are resolved with every name the converter knows (material parameters,
//! texture slots, a few engine properties). Unresolved ones keep their hex id.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use omni_formats::entity::{parse_tblu, parse_temp, ERef, RawProp, Value};
use parking_lot::Mutex;
use serde_json::json;

use super::{mati, Glacier};
use crate::{files, text};

const ENGINE_PROPERTIES: [&str; 11] = [
    "m_mTransform",
    "m_bVisible",
    "m_bEnabled",
    "m_eRoomBehaviour",
    "m_ResourceID",
    "m_aMaterials",
    "m_rMaterial",
    "m_pMaterial",
    "m_aMaterialOverrides",
    "m_eidParent",
    "m_bEnableTransformation",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub id: u32,
    pub name: String,
    pub ty: String,
    pub value: Value,
}

impl Prop {
    /// A value set on a material: anything but the engine's own properties and the names omni does not know.
    pub fn is_parameter(&self) -> bool {
        self.value != Value::None && !self.name.starts_with("0x") && !self.name.starts_with("m_")
    }
    /// The resource the property holds.
    pub fn resource(&self) -> Option<u64> {
        match self.value {
            Value::UInt(v) => Some(v),
            Value::Int(v) => Some(v as u64),
            Value::Bool(b) => Some(b as u64),
            _ => None,
        }
    }
    pub fn refs(&self) -> Option<&[ERef]> {
        match &self.value {
            Value::Refs(r) => Some(r),
            _ => None,
        }
    }
}

/// The numbers of a value, `None` for a text or a list of entities.
pub fn numbers(v: &Value) -> Option<Vec<f64>> {
    Some(match v {
        Value::Floats(f) => f.iter().map(|x| *x as f64).collect(),
        Value::F32(x) => vec![*x as f64],
        Value::F64(x) => vec![*x],
        Value::Bool(b) => vec![*b as u8 as f64],
        Value::Int(i) => vec![*i as f64],
        Value::UInt(i) => vec![*i as f64],
        Value::None | Value::Str(_) | Value::Refs(_) => return None,
    })
}

#[derive(Debug)]
pub struct SubEntity {
    pub parent: i64,
    /// Resource hash of the entity type (template, class, material, prim...).
    pub type_ref: u64,
    /// Properties, then those set after the entity's creation.
    pub props: Vec<Prop>,
    pub name: String,
    /// (alias, entity index, property)
    pub aliases: Vec<(String, i64, String)>,
}

#[derive(Debug)]
pub struct Template {
    pub root: usize,
    pub subs: Vec<SubEntity>,
    pub overrides: Vec<Prop>,
}

/// Decodes TEMP/TBLU pairs of a Glacier archive (cached).
#[derive(Default)]
pub struct EntityReader {
    names: OnceLock<HashMap<u32, String>>,
    templates: Mutex<HashMap<u64, Option<Arc<Template>>>>,
}

impl EntityReader {
    pub(super) fn names(&self, src: &Glacier) -> &HashMap<u32, String> {
        self.names.get_or_init(|| {
            let materials = src.archive.index("MATI");
            let cache = src.config.cache().join(format!("property_names_{}_v2.json", src.id));
            let mut known: BTreeSet<String> = BTreeSet::new();
            let old = files::read_json(&cache).filter(|d| d["materials"] == materials.len());
            if let Some(list) = old.as_ref().and_then(|d| d["names"].as_array()) {
                known.extend(list.iter().filter_map(|n| n.as_str()).map(String::from));
            } else {
                // every material: a partial dictionary drops colour overrides
                let all: Vec<u64> = materials.keys().copied().collect();
                let read = src.archive.map(&all, |h| {
                    let m = mati::parse(&src.archive.read("MATI", h).ok()?)?;
                    let slots = m.textures.into_iter().map(|t| t.0);
                    Some(m.params.into_iter().map(|p| p.0).chain(slots).collect::<Vec<_>>())
                });
                known.extend(read.into_iter().flatten().flatten());
                known.extend(ENGINE_PROPERTIES.map(String::from));
                let text = json!({"materials": materials.len(), "names": known}).to_string();
                if let Err(e) = files::write(&cache, text) {
                    log::debug!("{}: {e}", cache.display());
                }
            }
            known.extend(ENGINE_PROPERTIES.map(String::from));
            known.into_iter().map(|n| (text::crc(&n), n)).collect()
        })
    }

    pub fn template(&self, src: &Glacier, key: u64) -> Option<Arc<Template>> {
        if let Some(t) = self.templates.lock().get(&key) {
            return t.clone();
        }
        let t = self.read(src, key).map(Arc::new);
        let mut memo = self.templates.lock();
        if memo.len() >= 4096 {
            memo.clear();
        }
        memo.insert(key, t.clone());
        t
    }

    fn read(&self, src: &Glacier, key: u64) -> Option<Template> {
        if !src.archive.has("TEMP", key) {
            return None;
        }
        let refs: Vec<u64> = src
            .archive
            .refs("TEMP", key)
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.0)
            .collect();
        let raw = src
            .archive
            .read("TEMP", key)
            .and_then(|d| parse_temp(&d, &refs).map_err(anyhow::Error::msg))
            .map_err(|e| log::debug!("template {}: {e}", text::key(key)))
            .ok()?;
        let names = self.names(src);
        let prop = |(id, ty, value): RawProp| Prop {
            id,
            name: names.get(&id).cloned().unwrap_or_else(|| format!("0x{id:08x}")),
            ty,
            value,
        };
        let mut t = Template {
            root: 0,
            overrides: raw.overrides.into_iter().map(|(_, p)| prop(p)).collect(),
            subs: raw
                .subs
                .into_iter()
                .map(|s| SubEntity {
                    parent: s.parent.index,
                    type_ref: s.type_ref,
                    props: s.props.into_iter().chain(s.post).map(prop).collect(),
                    name: String::new(),
                    aliases: Vec::new(),
                })
                .collect(),
        };
        let first = t.subs.iter().position(|s| s.parent < 0);
        t.root = first.unwrap_or(t.subs.len().saturating_sub(1));
        let blueprint = usize::try_from(raw.blueprint_index).ok().and_then(|i| refs.get(i));
        if let Some((root, subs)) = blueprint
            .and_then(|b| src.archive.read("TBLU", *b).ok())
            .and_then(|d| parse_tblu(&d).ok())
        {
            for (s, b) in t.subs.iter_mut().zip(subs) {
                (s.name, s.aliases) = (b.name, b.aliases);
            }
            if let Some(r) = usize::try_from(root).ok().filter(|r| *r < t.subs.len()) {
                t.root = r;
            }
        }
        Some(t)
    }
}
