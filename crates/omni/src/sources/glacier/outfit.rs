//! Outfits of 007 First Light: what the game really puts on a character.
//!
//! An outfit template (`templates/outfits/<mission>/outfits_*.template?/outfit_<name>_<body>_v<N>`) lists body parts (kit
//! garments, head, hair, arms) as instances of part templates, each with property values. Resolving it means walking the
//! template tree the way the engine does:
//!
//! * a value set on a template instance goes to that template's root entity, unless the root declares an alias with that
//!   name, which forwards it to an inner entity/property (`BaseColor` -> each material entity);
//! * a part's root is a ZBodyPartEntity + ZMaterialOverwriteAspect: `PRIM` is its mesh (an outfit can swap it), and a
//!   property whose id is CRC32(path of a slot's .mi) replaces that slot's material;
//! * material entities (type = a MATT, i.e. a material instance exposed as an entity) target geometry entities (`TARGETS`)
//!   and carry the parameter values applied to their material instance;
//! * the outfit root lists the visible body parts (`PARTS`) and the rig (`RIG`).
//!
//! Variations of an outfit are sibling templates `..._v0`, `..._v1` ...: same parts with other colours / materials
//! (-> Source skins) and sometimes other meshes (-> bodygroups).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use indexmap::IndexMap;
use omni_formats::entity::{array, parse_bin1, zstring, Value};

use super::entity::{numbers, Prop};
use super::schema::{Expected, SchemaBook};
use super::Glacier;
use crate::ir::Params;
use crate::memo::Memo;
use crate::text::{crc, rx};

/// Body part geometry (ZRuntimeResourceID -> .weightedprim).
const PRIM: u32 = 0xF7C7EF8D;
/// Material entity -> geometry entities it applies to.
pub const TARGETS: u32 = 0xCF7517E8;
/// Outfit root -> visible body parts.
const PARTS: u32 = 0xDC933FAB;
/// Outfit root -> BORG.
const RIG: u32 = 0x42190F15;

/// The properties read by id, with the class that owns them and their type in the game's class schemas (CPPT).
const EXPECTED: [Expected; 4] = [
    (
        "outfit parts",
        "zhumanoidoutfitentity",
        PARTS,
        "TArray<ZEntityReference>",
    ),
    ("outfit rig", "zhumanoidoutfitentity", RIG, "ZRuntimeResourceID"),
    ("part mesh", "zbodypartentity", PRIM, "ZRuntimeResourceID"),
    (
        "material targets",
        "zrendermaterialentity",
        TARGETS,
        "TArray<ZEntityReference>",
    ),
];

rx!(rx_variant, r"^(.*)_v(\d+)$");
rx!(
    rx_body,
    r"_(male_reg|male_large|male_lc|male_maincast|fem_reg|fem_lc|fem_maincast)(?:_|$)"
);
rx!(rx_name, r"/([^/?\]]+)\.entitytemplate\]");
rx!(rx_material, r"^\[(.+?\.mi)\]");

pub type Props = IndexMap<u32, Prop>;

#[derive(Clone, PartialEq)]
pub struct Geom {
    prim: Option<u64>,
    /// Name of the outfit part it belongs to, and index of that part in the outfit template.
    label: String,
    origin: Option<usize>,
    /// Entity type of the geometry (ZBodyPartEntity + ZMaterialOverwriteAspect).
    aspect: u64,
    /// Path of the part template of the outfit this geometry belongs to (the game's catalogue folder).
    template: String,
    /// Properties of the geometry entity (material overwrites, ...).
    props: Arc<Props>,
}

pub struct MatEnt {
    pub mati: u64,
    pub props: Arc<Props>,
    /// Indices in [`Walk::geoms`].
    targets: Vec<usize>,
}

impl MatEnt {
    /// The values set on the material, in order.
    pub fn values(&self) -> impl Iterator<Item = &Prop> {
        self.props.values().filter(|p| p.id != TARGETS && p.is_parameter())
    }
}

#[derive(Default)]
pub struct Walk {
    pub geoms: Vec<Geom>,
    /// Properties of every entity met, when asked.
    pub all: Option<Vec<Arc<Props>>>,
}

/// One material slot of a part, as rendered.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// MATI after material overwrites.
    pub material: u64,
    /// Parameters set by material entities.
    pub params: Params,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub label: String,
    pub prim: u64,
    /// MATI referenced by the mesh -> what is rendered.
    pub slots: IndexMap<u64, Slot>,
    /// Path of its part template: the folder says what it is (see `slots`).
    pub template: String,
}

#[derive(Clone, Debug, Default)]
pub struct Outfit {
    pub name: String,
    pub family: String,
    pub variant: i64,
    pub body: String,
    pub parts: Vec<Part>,
    pub rig: u64,
}

fn outfit_name(full: &str) -> &str {
    rx_name()
        .captures(full)
        .and_then(|m| m.get(1))
        .map_or(full, |m| m.as_str())
}

fn split_variant(name: &str) -> (String, i64) {
    match rx_variant().captures(name) {
        Some(m) => (m[1].into(), m[2].parse().unwrap_or(0)),
        None => (name.into(), 0),
    }
}

pub fn body_type(name: &str) -> &str {
    rx_body()
        .captures(name)
        .and_then(|m| m.get(1))
        .map_or("", |m| m.as_str())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Template,
    Material,
    Aspect,
    Other,
}

#[derive(Default)]
pub struct OutfitResolver {
    mati_of: Memo<u64, u64>,
    slot_paths: Memo<(u64, u64), Arc<HashMap<u32, u64>>>,
    schema: OnceLock<SchemaBook>,
    problems: OnceLock<Vec<String>>,
}

impl OutfitResolver {
    pub fn schema(&self, src: &Glacier) -> &SchemaBook {
        self.schema.get_or_init(|| SchemaBook::read(src))
    }

    /// What does not match the game's class schemas in the properties read by id (empty: all consistent). A game update
    /// that renumbers or retypes them shows here instead of as wrong outfits.
    pub fn problems(&self, src: &Glacier) -> &[String] {
        self.problems.get_or_init(|| {
            let book = self.schema(src);
            let out = if book.classes.is_empty() {
                Vec::new()
            } else {
                book.verify(&EXPECTED)
            };
            for p in &out {
                log::warn!("outfit properties: {p}");
            }
            out
        })
    }

    /// (family, variant, TEMP, full name) of every outfit template, sorted.
    pub fn outfits(&self, src: &Glacier) -> Vec<(String, i64, u64, String)> {
        let temps: Vec<u64> = src.archive.index("TEMP").keys().copied().collect();
        src.names.prefetch(&temps);
        let mut best: IndexMap<String, (u64, String)> = IndexMap::new();
        for h in temps {
            let n = src.names.name(h);
            let low = n.to_lowercase();
            if !low.contains("/templates/outfits/") || !low.contains(".entitytemplate]") {
                continue;
            }
            let name = outfit_name(&low);
            // prefer the "].entitytemplate" factory over the "].entitytype" wrapper
            if !best.contains_key(name) || low.ends_with("].entitytemplate") {
                best.insert(name.into(), (h, n));
            }
        }
        let mut out: Vec<_> = best
            .into_iter()
            .map(|(name, (h, n))| {
                let (family, v) = split_variant(&name);
                (family, v, h, n)
            })
            .collect();
        out.sort();
        out
    }

    /// Material instance behind a material entity type (MATT -> its MATI reference), 0 when there is none.
    fn mati_of(&self, src: &Glacier, matt: u64) -> u64 {
        self.mati_of
            .get(&matt, || src.archive.first_ref("MATT", matt, "MATI").unwrap_or(0))
    }

    /// Material instances referenced by a mesh (its material slots).
    pub fn slot_mati(&self, src: &Glacier, prim: u64) -> Vec<u64> {
        let mati = src.archive.index("MATI");
        let mut refs = src.material_refs(prim);
        refs.retain(|h| mati.contains_key(h));
        refs
    }

    /// CRC32(slot material path) -> slot MATI, for the material overwrites of a mesh: from the names of its material
    /// instances, completed by the material-overwrite aspect blueprint (it lists the path of every overwritable slot, also
    /// for instances whose name is unknown).
    pub fn slot_paths(&self, src: &Glacier, prim: u64, aspect: u64) -> Arc<HashMap<u32, u64>> {
        self.slot_paths.get(&(prim, aspect), || {
            let mut out = HashMap::new();
            for h in self.slot_mati(src, prim) {
                if let Some(m) = rx_material().captures(&src.names.name(h)) {
                    out.insert(crc(&m[1]), h);
                }
            }
            for (path, mati) in overwrite_slots(src, aspect) {
                out.entry(crc(&path)).or_insert(mati);
            }
            Arc::new(out)
        })
    }

    fn kind(&self, src: &Glacier, ty: u64) -> Kind {
        for (kind, k) in [
            ("TEMP", Kind::Template),
            ("MATT", Kind::Material),
            ("ASET", Kind::Aspect),
        ] {
            if src.archive.has(kind, ty) {
                return k;
            }
        }
        Kind::Other
    }

    /// The geometry (indices in `walk.geoms`) and material entities below a template instance that received `incoming`.
    pub fn expand(
        &self,
        src: &Glacier,
        key: u64,
        incoming: &Props,
        label: &str,
        depth: usize,
        walk: &mut Walk,
    ) -> (Vec<usize>, Vec<MatEnt>) {
        let Some(t) = src.entities.template(src, key).filter(|_| depth <= 12) else {
            return Default::default();
        };
        let mut props: Vec<Props> = t
            .subs
            .iter()
            .map(|s| s.props.iter().map(|p| (p.id, p.clone())).collect())
            .collect();
        if let Some(root) = t.subs.get(t.root) {
            let mut aliases: HashMap<u32, Vec<(i64, &str)>> = HashMap::new();
            for (alias, i, name) in &root.aliases {
                aliases.entry(crc(alias)).or_default().push((*i, name));
            }
            for (id, p) in incoming {
                let Some(to) = aliases.get(id) else {
                    props[t.root].insert(*id, p.clone());
                    continue;
                };
                for (i, name) in to {
                    if let Some(sub) = usize::try_from(*i).ok().and_then(|i| props.get_mut(i)) {
                        let p = Prop {
                            id: crc(name),
                            name: name.to_string(),
                            ..p.clone()
                        };
                        sub.insert(p.id, p);
                    }
                }
            }
        }
        let mut of_sub: HashMap<i64, Vec<usize>> = HashMap::new();
        let (mut geoms, mut mats, mut local) = (Vec::new(), Vec::new(), Vec::new());
        for (i, (s, props)) in t.subs.iter().zip(props).enumerate() {
            let props = Arc::new(props);
            if let Some(all) = &mut walk.all {
                all.push(props.clone());
            }
            let kind = self.kind(src, s.type_ref);
            let mesh = props.get(&PRIM).filter(|_| kind != Kind::Template);
            if let Some(p) = mesh {
                walk.geoms.push(Geom {
                    prim: p.resource(),
                    label: label.into(),
                    origin: None,
                    aspect: s.type_ref,
                    template: String::new(),
                    props: props.clone(),
                });
                geoms.push(walk.geoms.len() - 1);
                of_sub.insert(i as i64, vec![walk.geoms.len() - 1]);
                continue;
            }
            let inner: Vec<u64> = match kind {
                Kind::Template => vec![s.type_ref],
                // an aspect entity type combines several entity types into one entity: the template among them (a garment
                // + a name or cloth-collider aspect) holds the geometry
                Kind::Aspect => {
                    let refs = src.archive.refs("ASET", s.type_ref).unwrap_or_default();
                    refs.into_iter()
                        .map(|r| r.0)
                        .filter(|r| src.archive.has("TEMP", *r))
                        .collect()
                }
                Kind::Material => {
                    local.push(MatEnt {
                        mati: self.mati_of(src, s.type_ref),
                        props,
                        targets: Vec::new(),
                    });
                    continue;
                }
                Kind::Other => continue,
            };
            let name = if depth == 0 && !s.name.is_empty() {
                &s.name
            } else {
                label
            };
            let mut g = Vec::new();
            for r in inner {
                let (gg, mm) = self.expand(src, r, &props, name, depth + 1, walk);
                g.extend(gg);
                mats.extend(mm);
            }
            if depth == 0 {
                let template = src.names.name(s.type_ref);
                for x in &g {
                    walk.geoms[*x].origin = Some(i);
                    walk.geoms[*x].template = template.clone();
                }
            }
            geoms.extend(&g);
            of_sub.insert(i as i64, g);
        }
        for m in &mut local {
            let refs = m.props.get(&TARGETS).and_then(Prop::refs).unwrap_or_default();
            let on = refs.iter().filter_map(|r| of_sub.get(&r.index)).flatten();
            m.targets = on.copied().collect();
            if m.targets.is_empty() {
                m.targets = geoms.clone();
            }
        }
        mats.extend(local);
        (geoms, mats)
    }

    pub fn resolve(&self, src: &Glacier, key: u64) -> Outfit {
        self.problems(src);
        let name = outfit_name(&src.names.name(key).to_lowercase()).to_string();
        let (family, variant) = split_variant(&name);
        let mut walk = Walk::default();
        let (geoms, mats) = self.expand(src, key, &Props::new(), &name, 0, &mut walk);
        // visible body parts: the list on the outfit root (indices into the outfit template)
        let t = src.entities.template(src, key);
        let root = t.as_ref().and_then(|t| t.subs.get(t.root));
        let of_root = |id: u32| root.and_then(|r| r.props.iter().rev().find(|p| p.id == id));
        let visible: Option<HashSet<i64>> = of_root(PARTS)
            .and_then(Prop::refs)
            .map(|r| r.iter().map(|r| r.index).collect());
        let mut out = Outfit {
            body: body_type(&name).into(),
            rig: of_root(RIG).and_then(Prop::resource).unwrap_or(0),
            name,
            family,
            variant,
            parts: Vec::new(),
        };
        for gi in geoms {
            let g = &walk.geoms[gi];
            let Some(prim) = g.prim.filter(|p| src.archive.has("PRIM", *p)) else {
                continue;
            };
            let seen = |v: &HashSet<i64>| g.origin.is_some_and(|o| v.contains(&(o as i64)));
            if visible.as_ref().is_some_and(|v| !seen(v)) {
                continue;
            }
            let paths = self.slot_paths(src, prim, g.aspect);
            let slot = |m: u64| Slot {
                material: m,
                params: Params::new(),
            };
            let mut slots: IndexMap<u64, Slot> = self.slot_mati(src, prim).into_iter().map(|m| (m, slot(m))).collect();
            // material overwrites: CRC32(slot .mi path) -> MATI
            for (id, p) in g.props.iter() {
                if let Some((m, s)) = p.resource().zip(paths.get(id).and_then(|m| slots.get_mut(m))) {
                    if src.archive.has("MATI", m) {
                        s.material = m;
                    }
                }
            }
            for s in slots.values_mut() {
                let mine =
                    |m: &&MatEnt| m.mati == s.material && m.targets.iter().any(|t| *t == gi || walk.geoms[*t] == *g);
                for p in mats.iter().filter(mine).flat_map(MatEnt::values) {
                    match numbers(&p.value) {
                        Some(v) => s.params.insert(p.name.clone(), v),
                        None => s.params.shift_remove(&p.name),
                    };
                }
            }
            out.parts.push(Part {
                label: g.label.clone(),
                prim,
                slots,
                template: g.template.clone(),
            });
        }
        out
    }
}

/// ASET (aspect) -> ECPT (material overwrite aspect) -> ECPB: [{ZString path, u32, u32, u64 MATI}].
fn overwrite_slots(src: &Glacier, aspect: u64) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let a = &src.archive;
    for (e, _) in a.refs("ASET", aspect).unwrap_or_default() {
        for (b, _) in a.refs("ECPT", e).unwrap_or_default() {
            let Ok(d) = a.read("ECPB", b) else { continue };
            let Ok((d, _)) = parse_bin1(&d) else { continue };
            let (from, to) = array(d, 0);
            for o in (from..to).step_by(32) {
                let Some(m) = d.get(o + 24..o + 32) else { break };
                out.push((zstring(d, o), u64::from_le_bytes(m.try_into().expect("8 bytes"))));
            }
        }
    }
    out
}

/// A value as compared between variants: numbers to 4 decimals.
pub fn frozen(v: &Value) -> String {
    match (v, numbers(v)) {
        (Value::Floats(_), Some(n)) => crate::text::tuple(n),
        (_, Some(n)) => crate::text::float(crate::text::round_to(n[0], 4) + 0.0),
        _ => format!("{v:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_outfits() {
        let full =
            "[assembly:/t/outfits/ivy/outfits_ivy.template?/outfit_ivy_x_male_reg_v12.entitytemplate].entitytemplate";
        assert_eq!(outfit_name(full), "outfit_ivy_x_male_reg_v12");
        assert_eq!(
            split_variant("outfit_ivy_x_male_reg_v12"),
            ("outfit_ivy_x_male_reg".into(), 12)
        );
        assert_eq!(body_type("outfit_ivy_x_male_reg"), "male_reg");
        assert_eq!(body_type("outfit_ivy_x"), "");
    }

    #[test]
    fn values_are_compared_to_four_decimals() {
        assert_eq!(frozen(&Value::F32(0.5)), "0.5");
        assert_eq!(frozen(&Value::Int(3)), frozen(&Value::F64(3.00001)));
        assert_ne!(frozen(&Value::Floats(vec![3.0])), frozen(&Value::Int(3)));
    }
}
