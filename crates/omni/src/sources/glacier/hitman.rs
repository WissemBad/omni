//! What HITMAN World of Assassination does its own way: characters are the outfits of `characters/assets` (every weighted
//! part of one `.wl2` geometry file).

use indexmap::map::Entry;
use serde_json::json;

use super::Glacier;
use crate::ir::Rig;
use crate::naming::{parse_ioi, slug};
use crate::sources::{cached, Character, CharacterVariant, Characters};
use crate::targets::source::humanoid::{canonical_names, valve_name};
use crate::text::{key, rx};

rx!(rx_lod, r"(^|_)lod\d");

const ROOTS: [&str; 8] = [
    "hero",
    "individuals",
    "workers",
    "civilians",
    "guards",
    "crowd",
    "elusivetargets",
    "evergreen",
];

/// Humanoid bones take the names the playermodel builder knows (unless they already have them, as in 007).
pub fn rename_bones(rig: &mut Rig) {
    if rig.names.iter().filter(|n| valve_name(n).is_some()).count() < 10 {
        let at: Vec<f64> = rig.world.iter().map(|m| m[0][3]).collect();
        rig.names = canonical_names(&rig.names, &rig.parents, Some(&at));
    }
}

impl Glacier {
    /// One entry per outfit geometry file.
    pub(super) fn hitman_characters(&self) -> Characters {
        let prims = self.archive.index("PRIM");
        let file = self.config.game_dir(&self.id).join("characters.json");
        let sig = json!([2, self.archive.signature("PRIM"), self.names.signature()]);
        let mut items = cached(&file, &sig, || {
            let all: Vec<u64> = prims.keys().copied().collect();
            self.names.prefetch(&all);
            let mut groups = Characters::new();
            for h in all {
                let n = self.names.name(h);
                let Some((_, rel)) = n.split_once("/characters/assets/") else {
                    continue;
                };
                let root = rel.split('/').next().unwrap_or("");
                let p = parse_ioi(&n);
                if !n.contains(".weightedprim")
                    || !ROOTS.contains(&root)
                    || p.container.is_empty()
                    || rx_lod().is_match(&p.leaf)
                {
                    continue;
                }
                let c = match groups.entry(slug(&p.container, 60)) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => {
                        let c = Character {
                            id: e.key().clone(),
                            title: p.container.replace('_', " "),
                            kind: root.into(),
                            mission: p.dirs.iter().rev().nth(1).map_or(root, String::as_str).into(),
                            body: if n.contains("female") { "female" } else { "male" }.into(),
                            ..Default::default()
                        };
                        e.insert(c)
                    }
                };
                c.variants.push(CharacterVariant {
                    v: c.variants.len() as i64,
                    key: key(h),
                    name: p.leaf,
                });
            }
            groups.into_values().collect()
        });
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items.into_iter().map(|c| (c.id.clone(), c)).collect()
    }
}
