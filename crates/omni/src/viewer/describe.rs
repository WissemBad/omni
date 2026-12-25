//! Everything the inspector shows about a compiled model, and what is wrong with it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};

use super::compiled::{self, lod_switches, parse_vmt, read_geometry, read_mdl, read_phy, Model, TextureFacts};
use super::{asset_base, Root, VTX};
use crate::targets::source::build::UNITS_PER_METER;
use crate::text::{general, round_to};
use crate::{config, files};

/// Parameters of a material that name a texture, with what the interface calls them.
const TEXTURE_PARAMS: [(&str, &str); 14] = [
    ("$basetexture", "Couleur"),
    ("$basetexture2", "Couleur 2"),
    ("$bumpmap", "Normale"),
    ("$bumpmap2", "Normale 2"),
    ("$normalmap", "Normale"),
    ("$envmapmask", "Masque d’envmap"),
    ("$detail", "Détail"),
    ("$phongexponenttexture", "Exposant phong"),
    ("$selfillummask", "Masque d’émission"),
    ("$blendmodulatetexture", "Modulation de fondu"),
    ("$lightwarptexture", "Light warp"),
    ("$texture2", "Texture 2"),
    ("$maskstexture", "Masques"),
    ("$envmap", "$envmap"),
];

#[derive(Clone, Debug, Serialize)]
pub struct Texture {
    pub param: String,
    pub label: String,
    pub name: String,
    /// Relative to the root of the viewer.
    pub path: String,
    pub exists: bool,
    /// Not ours and not in the addon: a texture Garry's Mod or the base game ships.
    pub stock: bool,
    #[serde(flatten)]
    pub facts: Option<TextureFacts>,
}
pub type Textures = Vec<Texture>;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Material {
    pub name: String,
    /// Relative to the root of the viewer; `None` when the material is missing.
    pub vmt: Option<String>,
    pub shader: String,
    pub params: IndexMap<String, String>,
    pub textures: Textures,
    pub flags: Vec<&'static str>,
    pub raw: String,
    pub alpha: &'static str,
}

/// The material `name` of a model, searched in its folders. `base` holds `materials/`.
pub fn material(base: &Path, folders: &[String], name: &str, root: &Path) -> Material {
    let mut out = Material {
        name: name.into(),
        alpha: "OPAQUE",
        ..Default::default()
    };
    let dir = base.join("materials");
    let nowhere = [String::new()];
    let folders = if folders.is_empty() { &nowhere[..] } else { folders };
    let file = |cd: &String| files::within(&dir, format!("{cd}/{name}.vmt").trim_start_matches('/'));
    let Some((vmt, bytes)) = folders
        .iter()
        .filter_map(file)
        .find_map(|p| std::fs::read(&p).ok().map(|b| (p, b)))
    else {
        return out;
    };
    out.vmt = Some(files::rel(&vmt, root));
    out.raw = String::from_utf8_lossy(&bytes).into_owned();
    let parsed = parse_vmt(&out.raw);
    let ours = format!("{}/", config::get().namespace);
    for (key, value) in &parsed.params {
        let value = value.replace('\\', "/");
        let value = value.trim_matches('/');
        let known = TEXTURE_PARAMS.iter().find(|p| p.0 == key);
        let file = files::within(&dir, &format!("{value}.vtf"));
        let exists = file.as_ref().is_some_and(|f| f.is_file());
        let number = value.bytes().all(|c| c.is_ascii_digit() || c == b'.');
        if known.is_none() && (number || !exists) {
            continue;
        }
        let facts = file
            .as_ref()
            .filter(|_| exists)
            .and_then(|f| compiled::vtf_facts(f).ok());
        out.textures.push(Texture {
            param: key.clone(),
            label: known.map_or(key.as_str(), |k| k.1).into(),
            name: value.into(),
            path: files::rel(&file.unwrap_or_else(|| dir.join("?")), root),
            exists: facts.is_some(),
            stock: !exists && !value.starts_with(&ours),
            facts,
        });
    }
    let on = |k: &str| parsed.params.get(k).is_some_and(|v| v != "0");
    if parsed.params.contains_key("$alphatest") {
        out.alpha = "MASK";
        out.flags.push("alpha test");
    }
    if parsed.params.contains_key("$translucent") {
        out.alpha = "BLEND";
        out.flags.push("translucide");
    }
    for (k, label) in [
        ("$bumpmap", "normale"),
        ("$phong", "phong"),
        ("$envmap", "reflets"),
        ("$selfillum", "émissif"),
        ("$nocull", "double face"),
        ("$additive", "additif"),
        ("$detail", "détail"),
    ] {
        if on(k) {
            out.flags.push(label);
        }
    }
    if parsed.blocks.iter().any(|b| b == "proxies") {
        out.flags.push("proxies");
    }
    out.shader = parsed.shader;
    out.params = parsed.params;
    out
}

/// Bones of Garry's Mod's own characters.
fn valve_bones(m: &Model) -> usize {
    m.mdl.bones.iter().filter(|b| b.name.starts_with("ValveBiped.")).count()
}

struct Lod {
    triangles: usize,
    vertices: usize,
    switch: f64,
}

/// What the checks look at.
struct Facts<'a> {
    model: &'a Model,
    character: bool,
    missing: Vec<String>,
    lods: &'a [Lod],
    /// Triangles shown by default, and with every option.
    triangles: [usize; 2],
    extent: Option<[f64; 3]>,
    materials: &'a [Material],
    /// Number and size of the textures.
    textures: (usize, u64),
    /// Pieces and triangles.
    collision: Option<(usize, usize)>,
}

/// `12345` as `12 345`.
fn spaced(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn first<'a>(names: impl Iterator<Item = &'a str>, n: usize) -> String {
    names.take(n).collect::<Vec<_>>().join(", ")
}

fn checks(f: &Facts) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut add = |level: &str, title: String, detail: String| {
        out.push(json!({"level": level, "title": title, "detail": detail}));
    };
    let mdl = &f.model.mdl;
    let mass = general(f.model.mass);
    if f.missing.is_empty() {
        add("ok", "Fichiers du modèle complets".into(), ".mdl, .vvd, .vtx".into());
    } else {
        add("error", "Fichiers du modèle manquants".into(), f.missing.join(", "));
    }
    if let Some((pieces, triangles)) = f.collision {
        add(
            "ok",
            "Collision présente".into(),
            format!("{pieces} pièce(s), {triangles} triangles, {mass} kg"),
        );
    } else if !f.character {
        let why = "Normal pour un décor trop grand ; sinon le prop traversera tout.";
        add("warn", "Pas de modèle de collision".into(), why.into());
    }

    let lost: Vec<&str> = f
        .materials
        .iter()
        .filter(|m| m.vmt.is_none())
        .map(|m| m.name.as_str())
        .collect();
    if lost.is_empty() {
        add(
            "ok",
            format!("{} matériau(x) trouvé(s)", f.materials.len()),
            String::new(),
        );
    } else {
        let more = if lost.len() > 6 { " …" } else { "" };
        let detail = first(lost.iter().copied(), 6) + more;
        add("error", format!("{} matériau(x) introuvable(s)", lost.len()), detail);
    }
    let textures = || f.materials.iter().flat_map(|m| &m.textures);
    let gone: Vec<&str> = textures()
        .filter(|t| !t.exists && !t.stock && t.param != "$envmap")
        .map(|t| t.name.as_str())
        .collect();
    if !gone.is_empty() {
        let names: BTreeSet<&str> = gone.iter().copied().collect();
        add(
            "error",
            format!("{} texture(s) manquante(s)", gone.len()),
            first(names.into_iter(), 6),
        );
    }
    let power = |t: &Texture| {
        t.facts
            .as_ref()
            .is_none_or(|f| f.width.is_power_of_two() && f.height.is_power_of_two())
    };
    let odd: BTreeSet<&str> = textures().filter(|t| !power(t)).map(|t| t.name.as_str()).collect();
    if !odd.is_empty() {
        add(
            "warn",
            format!("{} texture(s) hors puissance de 2", odd.len()),
            first(odd.iter().copied(), 4),
        );
    } else if !f.materials.is_empty() && gone.is_empty() {
        let (n, bytes) = f.textures;
        add(
            "ok",
            "Textures valides".into(),
            format!("{n} fichier(s), {} Ko au total", bytes / 1024),
        );
    }

    let [shown, every] = f.triangles;
    let extra = if every != shown {
        format!(" ({} avec toutes les options)", spaced(every))
    } else {
        String::new()
    };
    if shown > 100_000 {
        let advice = format!("Très lourd pour GMod : prévoir des LOD ou réduire.{extra}");
        add("warn", format!("{} triangles", spaced(shown)), advice);
    } else if shown > 0 {
        let levels = format!("{} niveau(x) de détail{extra}", f.lods.len());
        add("ok", format!("{} triangles affichés", spaced(shown)), levels);
    }
    if !f.character && f.lods.len() == 1 && shown > 8000 {
        let why = "Le jeu n’en fournit pas : tous les props de cette taille sont dessinés à pleine résolution.";
        add("info", "Un seul niveau de détail".into(), why.into());
    }
    if mdl.bones.len() > 128 {
        add(
            "error",
            format!("{} os", mdl.bones.len()),
            "Source en accepte 128 au maximum.".into(),
        );
    }
    if mdl.surfaceprop.is_empty() {
        let why = "Les impacts et les sons utiliseront « default ».";
        add("warn", "Pas de surface physique".into(), why.into());
    }
    if !f.character && f.collision.is_some() && !(0.5..=50000.0).contains(&f.model.mass) {
        add("warn", format!("Masse inhabituelle : {mass} kg"), String::new());
    }

    if f.character {
        let own = valve_bones(f.model);
        let (level, why) = if own >= 40 {
            ("ok", "Animations, ragdoll et hitboxes natifs de GMod.")
        } else {
            ("error", "Les animations de GMod ne s’appliqueront pas.")
        };
        add(level, format!("Squelette ValveBiped : {own} os"), why.into());
        let level = if mdl.hitboxes.is_empty() { "error" } else { "ok" };
        add(level, format!("{} hitboxes", mdl.hitboxes.len()), String::new());
        if !mdl.attachments.iter().any(|a| a.name == "eyes") {
            let why = "La vue à la première personne risque d’être décalée.";
            add("warn", "Attachement « eyes » absent".into(), why.into());
        }
        if mdl.includes.is_empty() {
            add(
                "warn",
                "Aucun modèle d’animation inclus".into(),
                "Le personnage restera en T-pose.".into(),
            );
        }
    } else if let (Some(ext), true) = (f.extent, f.collision.is_some()) {
        let hull = |i: usize| f64::from(mdl.hull[1][i] - mdl.hull[0][i]);
        if (0..3).any(|i| ext[i] > 8.0 && hull(i) < ext[i] * 0.6) {
            let why = "Le prop peut disparaître trop tôt de l’écran.";
            add(
                "warn",
                "Boîte englobante plus petite que le maillage".into(),
                why.into(),
            );
        }
    }
    if let Some(ext) = f.extent {
        let cm = ext.iter().fold(0.0, |m: f64, e| m.max(e / UNITS_PER_METER * 100.0));
        if cm < 2.0 {
            add("warn", "Dimensions minuscules".into(), format!("{cm:.1} cm au plus."));
        } else if cm > 5000.0 {
            add(
                "warn",
                "Dimensions énormes".into(),
                format!("{:.0} m au plus.", cm / 100.0),
            );
        }
    }
    out
}

/// Files of a model by what follows its name (`.mdl`, `.dx90.vtx`...).
fn files_of(file: &Path) -> BTreeMap<String, PathBuf> {
    let stem = files::stem(file);
    let dir = file.parent().unwrap_or(file);
    let end = |p: PathBuf| Some((files::file_name(&p).strip_prefix(&stem)?.to_string(), p));
    files::children(dir)
        .into_iter()
        .filter_map(end)
        .filter(|(e, p)| e.starts_with('.') && p.is_file())
        .collect()
}

/// `namespace` is the folder of the game's models; `source` the row of the game's catalog the model comes from.
pub fn model(root: &Root, rel: &str, namespace: &str, source: Option<Value>) -> Result<Value> {
    let file = root.path.join(rel);
    let mut m = read_mdl(&std::fs::read(&file)?)?;
    let character = if root.external {
        valve_bones(&m) >= 20
    } else {
        rel.starts_with(&format!("models/{namespace}/pm/"))
    };

    let stem = files::stem(&file);
    let present = files_of(&file);
    let vtx = VTX.iter().find(|e| present.contains_key(**e)).unwrap_or(&VTX[0]);
    let required = [".mdl", ".vvd", vtx];
    let ends: BTreeSet<&str> = required.into_iter().chain(present.keys().map(String::as_str)).collect();
    let listed: Vec<Value> = ends
        .iter()
        .map(|e| {
            let p = present.get(*e);
            json!({"name": format!("{stem}{e}"), "path": p.map(|p| files::rel(p, &root.path)),
                   "bytes": p.map_or(0, |p| files::size(p)), "exists": p.is_some(), "required": required.contains(e),
                   "abs": p.map(|p| p.display().to_string()).unwrap_or_default()})
        })
        .collect();
    let missing = required
        .iter()
        .filter(|e| !present.contains_key(**e))
        .map(|e| format!("{stem}{e}"))
        .collect();

    let (mut lods, mut extent) = (Vec::new(), None);
    if let (Some(vvd), Some(vtx)) = (present.get(".vvd"), present.get(*vtx)) {
        let (vvd, vtx) = (std::fs::read(vvd)?, std::fs::read(vtx)?);
        for (lod, switch) in lod_switches(&vtx)?.into_iter().enumerate() {
            // a level that cannot be read is simply not listed
            let Ok(g) = read_geometry(&m, &vvd, &vtx, lod) else {
                break;
            };
            let used: BTreeSet<u32> = g.meshes.iter().flat_map(|d| &d.indices).copied().collect();
            lods.push(Lod {
                triangles: g.meshes.iter().map(|d| d.indices.len() / 3).sum(),
                vertices: used.len(),
                switch: round_to(switch.into(), 2),
            });
            if lod > 0 {
                continue;
            }
            for ((b, i), n) in compiled::triangles(&g) {
                let option = &mut m.bodyparts[b].models[i];
                (option.triangles, option.empty) = (n, n == 0);
            }
            if !used.is_empty() {
                extent = Some([0, 1, 2].map(|k| {
                    let along = used.iter().map(|i| f64::from(g.positions[*i as usize][k]));
                    let (lo, hi) = along.fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
                    hi - lo
                }));
            }
        }
    }

    let used = m.used_textures();
    let base = asset_base(&root.path, rel);
    let names = used.iter().filter_map(|t| m.textures.get(*t));
    let materials: Vec<Material> = names.map(|n| material(&base, &m.cdtextures, n, &root.path)).collect();
    let rank = |t: &usize| used.iter().position(|u| u == t).unwrap_or(0);
    let skins: Vec<Vec<usize>> = m.skins.iter().map(|row| row.iter().map(rank).collect()).collect();
    let mut sizes: HashMap<&str, u64> = HashMap::new();
    for t in materials.iter().flat_map(|m| &m.textures) {
        sizes.insert(&t.path, t.facts.as_ref().map_or(0, |f| f.bytes));
    }
    let collision = present.get(".phy").map(|p| {
        let solids = std::fs::read(p)
            .ok()
            .and_then(|b| read_phy(&b).ok())
            .unwrap_or_default();
        (
            solids.pieces.len(),
            solids.pieces.iter().map(|p| p.len() / 3).sum::<usize>(),
        )
    });
    // what shows by default: the first option of every bodygroup
    let shown = m
        .bodyparts
        .iter()
        .filter_map(|b| Some(b.models.first()?.triangles))
        .sum();
    let every = lods.first().map_or(0, |l| l.triangles);
    let textures = (sizes.len(), sizes.values().sum::<u64>());
    let checks = checks(&Facts {
        model: &m,
        character,
        missing,
        lods: &lods,
        triangles: [shown, every],
        extent,
        materials: &materials,
        textures,
        collision,
    });
    let has = |level: &str| checks.iter().any(|c| c["level"] == level);
    let verdict = if has("error") {
        "error"
    } else if has("warn") {
        "warn"
    } else {
        "ok"
    };
    let levels: Vec<Value> = lods
        .iter()
        .enumerate()
        .map(|(i, l)| json!({"lod": i, "triangles": l.triangles, "vertices": l.vertices, "switch": l.switch}))
        .collect();
    m.info["bodyparts"] = serde_json::to_value(&m.bodyparts)?;
    Ok(json!({
        "path": rel,
        "kind": if character { "character" } else { "prop" },
        "stem": stem,
        "model": m.info,
        "bytes": listed.iter().filter_map(|f| f["bytes"].as_u64()).sum::<u64>(),
        "files": listed,
        "lods": levels,
        "triangles": every,
        "vertices": lods.first().map_or(0, |l| l.vertices),
        "extent": extent,
        "default_triangles": shown,
        "materials": materials,
        "skin_materials": skins,
        "texture_count": textures.0,
        "texture_bytes": textures.1,
        "collision": collision.map(|(p, t)| json!({"pieces": p, "triangles": t})),
        "source": source,
        "external": root.external,
        "checks": checks,
        "verdict": verdict,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_grouped() {
        assert_eq!(
            ["0", "999", "1 000", "1 234 567"],
            [0, 999, 1000, 1234567].map(spaced)[..]
        );
    }

    #[test]
    fn a_material_lists_its_textures() {
        let d = tempfile::tempdir().unwrap();
        let vmt =
            "VertexLitGeneric\n{\n$basetexture \"a/b\"\n$bumpmap \"../../x\"\n$phong 1\n$envmap env_cubemap\n$x 1\n}";
        files::write(&d.path().join("materials/m/n.vmt"), vmt).unwrap();
        let m = material(d.path(), &["other".into(), "m".into()], "n", d.path());
        assert_eq!(
            (m.vmt.as_deref(), m.shader.as_str()),
            (Some("materials/m/n.vmt"), "VertexLitGeneric")
        );
        assert_eq!(m.flags, ["normale", "phong", "reflets"]);
        let found: Vec<_> = m
            .textures
            .iter()
            .map(|t| (t.label.as_str(), t.exists, t.stock))
            .collect();
        assert_eq!(
            found,
            [
                ("Couleur", false, true),
                ("Normale", false, true),
                ("$envmap", false, true)
            ]
        );
        assert!(material(d.path(), &[], "none", d.path()).vmt.is_none());
    }
}
