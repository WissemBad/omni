//! Material instances (MATI) and their classes (MATE).

use std::collections::HashMap;
use std::sync::Arc;

use omni_formats::mate;

use super::archive::Refs;
use super::mati::{self, Mati};
use super::{hm3, roles, Glacier};
use crate::ir::{Material, Params, TextureRef};
use crate::naming::{parse_ioi, slug};
use crate::text::{key, sha1_tag, tuple};

impl Glacier {
    pub fn material_name(&self, h: u64) -> String {
        let n = self.names.name(h);
        let base = if n.is_empty() {
            "mat".into()
        } else {
            slug(&parse_ioi(&n).leaf, 36)
        };
        format!("{base}_{:06x}", h & 0xFF_FFFF)
    }

    /// Slot (lower case) -> what the material class calls it.
    pub(super) fn class_slots(&self, class: u64) -> Arc<HashMap<String, String>> {
        self.class_slots.get(&class, || {
            let d = self.archive.read("MATE", class).unwrap_or_default();
            let named = mate::slots(&d)
                .into_iter()
                .filter_map(|(s, m)| Some((s.to_lowercase(), m?)));
            Arc::new(named.filter(|(_, m)| !m.is_empty()).collect())
        })
    }

    /// (hash, name) of the material class among the references of an instance. It is found by its type: a fifth of the
    /// classes are missing from the names list, and their slots still say what each map holds.
    pub(super) fn material_class(&self, refs: &Refs) -> (u64, String) {
        let mate = self.archive.index("MATE");
        match refs.iter().find(|r| mate.contains_key(&r.0)) {
            Some((h, _)) => (*h, self.names.name(*h)),
            None => (0, String::new()),
        }
    }

    pub(super) fn parse_material(&self, d: &[u8]) -> Option<Mati> {
        if self.hitman {
            hm3::parse_mati(d)
        } else {
            mati::parse(d)
        }
    }

    pub fn material(&self, h: u64) -> Material {
        (*self.materials.get(&h, || Arc::new(self.read_material(h)))).clone()
    }

    fn read_material(&self, h: u64) -> Material {
        let mut mat = Material {
            key: key(h),
            name: self.material_name(h),
            source_name: self.names.name(h),
            ..Default::default()
        };
        if !self.archive.has("MATI", h) {
            mat.flags.insert("missing".into());
            return mat;
        }
        let parsed = self.archive.read("MATI", h).ok().and_then(|d| self.parse_material(&d));
        let (Some(mt), Some(refs)) = (parsed, self.archive.refs("MATI", h)) else {
            mat.flags.insert("unparsed".into());
            return mat;
        };
        let (class, class_name) = self.material_class(&refs);
        let slots = self.class_slots(class);
        let fam = roles::class_family(&class_name);
        let mut colour = None;
        for (slot, i) in &mt.textures {
            let Some((t, _)) = refs.get(*i as usize) else {
                continue;
            };
            let name = self.names.name(*t);
            let stored = self.archive.has("TEXT", *t);
            let fmt = if stored {
                self.archive.texture_header(*t).2
            } else {
                String::new()
            };
            let meaning = slots.get(&slot.to_lowercase()).map_or("", String::as_str);
            let role = roles::resolve(slot, fam, &name, &fmt, meaning);
            if ["emissive", "translucency", "mask", "spec"].contains(&role) && name.contains("/constants/") {
                continue; // the class's placeholder (black, grey) for a map this material does not set
            }
            if role == "other" && !roles::ignored(slot) && !mat.unknown_slots.contains(slot) {
                mat.unknown_slots.push(slot.clone());
            }
            if !stored {
                continue;
            }
            // only a file name can overrule the class (a slot position cannot)
            if colour.is_none() && !name.is_empty() && roles::resolve(slot, fam, &name, &fmt, "") == "base" {
                colour = Some(mat.textures.len());
            }
            mat.textures.push(TextureRef {
                role: role.into(),
                slot: slot.clone(),
                key: key(*t),
                channels: roles::packed_channels(meaning),
            });
        }
        if let (None, Some(i)) = (mat.texture("base"), colour) {
            // the class gave every map another meaning: a texture named like a colour map is still the best base colour
            mat.textures[i].role = "base".into();
        }
        mat.params.extend(mt.params);
        // several normal maps (garment normal + tiled weave/detail arrays): the main one keeps the role
        let normals: Vec<usize> = (0..mat.textures.len())
            .filter(|i| mat.textures[*i].role == "normal")
            .collect();
        let main = |i: &&usize| {
            ["maptex_normal", "maptexture2dnormal_01"].contains(&mat.textures[**i].slot.to_lowercase().as_str())
        };
        let kept = normals.iter().find(main).or(normals.first()).copied();
        for i in normals.into_iter().filter(|i| Some(*i) != kept) {
            mat.textures[i].role = "detail_normal".into();
        }
        let mut flag = |f: &str| {
            mat.flags.insert(f.into());
        };
        match fam {
            "hardalpha" | "foliage" => flag("alpha_test"),
            "glass" => flag("translucent"),
            "decal" => flag("decal"),
            _ => {}
        }
        if class_name.to_lowercase().contains("translucent") {
            flag("translucent");
        }
        if !self.hitman {
            flag(&format!("class:{fam}"));
            return mat;
        }
        // HITMAN 3: the instance itself carries its class, blend mode and culling
        flag(&format!("class:{}", roles::class_family(&mt.cls)));
        if mt.alpha_test {
            flag("alpha_test");
        }
        let (blend, cull) = (mt.blend.to_lowercase(), mt.cull.to_lowercase());
        if ["trans", "add", "alphablend"].iter().any(|k| blend.contains(k)) {
            flag("translucent");
        }
        if cull.contains("two") || cull.contains("none") {
            flag("two_sided");
        }
        mat
    }

    /// The material instance with parameter values set by an entity (outfit, kit template). Its key and name get a suffix
    /// derived from the values, so every variant converts to its own VMT.
    pub fn material_variant(&self, h: u64, params: &Params) -> Material {
        let mut mat = self.material(h);
        if self.hitman {
            return mat;
        }
        let mut set = Params::new();
        for (k, v) in params {
            if k.starts_with("m_") || k.starts_with("0x") {
                continue;
            }
            // material entities expose some parameters as "<name>_Value" (ConstantColorRGB_04_Value)
            let short = k.strip_suffix("_Value");
            let short = short.filter(|s| mat.params.contains_key(*s) && !mat.params.contains_key(k));
            set.insert(short.unwrap_or(k).into(), v.clone());
        }
        set.retain(|k, v| mat.params.get(k) != Some(v));
        if set.is_empty() {
            return mat;
        }
        let tag = params_tag(&set);
        mat.params.extend(set);
        mat.key = format!("{}_{tag}", mat.key);
        mat.name = format!("{}_{tag}", mat.name);
        mat
    }
}

/// Six hexadecimal digits that stand for a set of values, rounded to 4 decimals. File names of existing exports end with
/// it: the text it is computed from must not change.
fn params_tag(p: &Params) -> String {
    let mut all: Vec<_> = p.iter().collect();
    all.sort_by_key(|(k, _)| *k);
    let all: Vec<String> = all
        .into_iter()
        .map(|(k, v)| format!("('{k}', {})", tuple(v.iter().copied())))
        .collect();
    sha1_tag(&format!("[{}]", all.join(", ")), 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_do_not_change() {
        let p: Params = [
            ("TintB".to_string(), vec![0.5]),
            ("TintA".to_string(), vec![0.123456, 1.0, -0.00001]),
        ]
        .into_iter()
        .collect();
        // sha1(repr([('TintA', (0.1235, 1.0, -0.0)), ('TintB', (0.5,))]))
        assert_eq!(params_tag(&p), "3a4345");
    }
}
