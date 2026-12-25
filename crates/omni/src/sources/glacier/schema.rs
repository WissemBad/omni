//! What the game says about its own data: entity class schemas (CPPT) and enums (ENUM).
//!
//! * **Class schemas.** A CPPT lists, for one entity class, the CRC32 of each property name and its type. Names are not
//!   stored, so a schema cannot name a property, but it does say which class has which property and of which type. omni
//!   reads entity templates with a few property ids it knows by name (outfit parts, rig, mesh, material targets):
//!   [`SchemaBook::verify`] checks those ids against the game's own schema, [`SchemaBook::audit`] checks every property
//!   a template stores (known to the schema, same type) so a misread layout shows up instead of silently giving wrong
//!   outfits.
//! * **Enums.** Member names of the game's enumerations (outfit variations, archetypes...).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use omni_formats::schema::{self, EnumDef};

use super::entity::Prop;
use super::Glacier;
use crate::text::{key, rx};

rx!(
    rx_class,
    r"(?i)^\[modules:/(.+?)\.class\](\(\w+\))?\.entity(?:type|blueprint)$"
);

/// `[modules:/zbodypartentity.class].entitytype` -> `zbodypartentity`; the variant of a class keeps its tag
/// (`zlinkedentity(materials)`); the name itself when it is not a class path.
pub fn class_name(full: &str) -> String {
    match rx_class().captures(full) {
        Some(m) => format!("{}{}", &m[1], m.get(2).map_or("", |t| t.as_str())).to_lowercase(),
        None => full.to_lowercase(),
    }
}

/// Type name of a template property in the spelling of the class schemas.
fn canonical(ty: &str) -> String {
    ty.replace("SEntityTemplateReference", "ZEntityReference")
}

/// Every class schema of a game (about 2300 small files for 007 First Light), read once.
#[derive(Default)]
pub struct SchemaBook {
    /// class -> its properties (id, type)
    pub classes: BTreeMap<String, Vec<(u32, String)>>,
    types: OnceLock<HashMap<u32, HashSet<String>>>,
}

#[derive(Debug, PartialEq)]
pub enum Check {
    Ok,
    /// No class has the property: a material parameter, a script value...
    Unknown,
    Mismatch,
}

/// A property the code reads by id: what it is, the class that owns it, its id, its type.
pub type Expected = (&'static str, &'static str, u32, &'static str);

impl SchemaBook {
    pub fn read(src: &Glacier) -> SchemaBook {
        let all: Vec<u64> = src.archive.index("CPPT").keys().copied().collect();
        let mut classes = BTreeMap::new();
        for (h, d) in all.iter().zip(src.archive.read_many("CPPT", &all)) {
            match schema::class_schema(&d.unwrap_or_default()) {
                Ok(p) => {
                    let props = p.into_iter().map(|p| (p.crc, p.ty)).collect();
                    classes.insert(class_name(&src.names.name(*h)), props);
                }
                Err(e) => log::warn!("unreadable class schema {}: {e}", key(*h)),
            }
        }
        SchemaBook {
            classes,
            ..Default::default()
        }
    }

    pub fn check(&self, id: u32, ty: &str) -> Check {
        let types = self.types.get_or_init(|| {
            let mut acc: HashMap<u32, HashSet<String>> = HashMap::new();
            for (id, ty) in self.classes.values().flatten() {
                acc.entry(*id).or_default().insert(ty.clone());
            }
            acc
        });
        match types.get(&id) {
            None => Check::Unknown,
            Some(t) if t.contains(&canonical(ty)) || ty.starts_with('?') => Check::Ok,
            Some(_) => Check::Mismatch,
        }
    }

    /// Blueprint classes (CBLU) that have no class schema: entities the property check cannot cover.
    pub fn without_schema(&self, src: &Glacier) -> BTreeSet<String> {
        let all: Vec<u64> = src.archive.index("CBLU").keys().copied().collect();
        let known: HashSet<&str> = self.classes.keys().map(|c| c.split('(').next().unwrap_or(c)).collect();
        src.archive
            .read_many("CBLU", &all)
            .into_iter()
            .filter_map(|d| schema::blueprint_class(&d?).ok())
            .map(|c| c.to_lowercase())
            .filter(|c| !known.contains(c.as_str()))
            .collect()
    }

    /// Problems of the properties the code reads by id (empty: all fine).
    pub fn verify(&self, expected: &[Expected]) -> Vec<String> {
        let mut out = Vec::new();
        for (label, class, id, ty) in expected {
            let got = self.classes.get(*class).and_then(|c| c.iter().find(|p| p.0 == *id));
            match got {
                None => out.push(format!("{label}: the class {class} has no property {id:#010x}")),
                Some((_, t)) if t != ty => out.push(format!("{label}: {class} types {id:#010x} as {t}, not {ty}")),
                Some(_) => {}
            }
        }
        out
    }

    /// Counts of (ok, unknown, mismatch) over decoded properties.
    pub fn audit<'a>(&self, props: impl Iterator<Item = &'a Prop>) -> [usize; 3] {
        let mut n = [0; 3];
        for p in props {
            n[match self.check(p.id, &p.ty) {
                Check::Ok => 0,
                Check::Unknown => 1,
                Check::Mismatch => 2,
            }] += 1;
        }
        n
    }
}

/// One enumeration of the game.
pub fn read_enum(src: &Glacier, name: &str) -> Option<EnumDef> {
    let all: Vec<u64> = src.archive.index("ENUM").keys().copied().collect();
    src.archive
        .read_many("ENUM", &all)
        .into_iter()
        .filter_map(|d| schema::enum_def(&d?).ok())
        .find(|e| e.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_names() {
        for (full, name) in [
            ("[modules:/ZBodyPartEntity.class].entitytype", "zbodypartentity"),
            (
                "[modules:/zlinkedentity.class](materials).entitytype",
                "zlinkedentity(materials)",
            ),
            ("[modules:/zbodypartentity.class].entityblueprint", "zbodypartentity"),
            ("something else", "something else"),
        ] {
            assert_eq!(class_name(full), name);
        }
    }

    #[test]
    fn properties_are_checked_against_the_class_schemas() {
        let mesh = 0xF7C7EF8D;
        let list = |v: &[(u32, &str)]| v.iter().map(|(i, t)| (*i, t.to_string())).collect();
        let b = SchemaBook {
            classes: BTreeMap::from([
                ("zbodypartentity".into(), list(&[(mesh, "ZRuntimeResourceID")])),
                (
                    "zother".into(),
                    list(&[(0xAA, "float32"), (0xAA, "int32"), (0xAB, "TArray<ZEntityReference>")]),
                ),
            ]),
            ..Default::default()
        };
        assert_eq!(b.check(mesh, "ZRuntimeResourceID"), Check::Ok);
        assert_eq!(b.check(mesh, "SMatrix43"), Check::Mismatch);
        assert_eq!(b.check(0xAA, "int32"), Check::Ok);
        assert_eq!(b.check(0xAB, "TArray<SEntityTemplateReference>"), Check::Ok);
        assert_eq!(b.check(0xBB, "SColorRGB"), Check::Unknown);
        assert_eq!(b.check(mesh, "?7"), Check::Ok);
        let one = |id, ty| b.verify(&[("mesh", "zbodypartentity", id, ty)]).pop();
        assert_eq!(one(mesh, "ZRuntimeResourceID"), None);
        assert!(one(1, "ZRuntimeResourceID").unwrap().contains("no property"));
        assert!(one(mesh, "float32").unwrap().contains("types"));
    }
}
