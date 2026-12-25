//! User settings, stored in `<workspace>/config/settings.json` and read by the backend itself (conversions, sound
//! export, previews, paths), so the interface and the command line all apply the same choices.
//!
//! Values are merged over [`defaults`] section by section: a new setting gets its default on old files, an unknown or
//! ill-typed value is ignored.

use std::sync::OnceLock;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::{config, files};

pub fn cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8)
}

pub fn defaults() -> &'static Value {
    static D: OnceLock<Value> = OnceLock::new();
    D.get_or_init(|| {
        json!({
            "general": {
                "open_browser": true,       // `omni-cli ui` opens the interface
                "port": 8770,
                "onboarded": false,         // the welcome tour was seen (or skipped)
                "namespace": "omni"         // addon folder of models and materials: models/<namespace>/<game>/
            },
            "paths": {                      // "" = automatic
                "game": "",                 // folder of the game that holds Runtime/*.rpkg (extraction)
                "exports": "",              // where the exports go (default <Omni folder>/exports)
                "gmod": "",                 // Garry's Mod folder (Steam default)
                "studiomdl": ""             // cestudiomdl.exe (default: downloaded into <workspace>/tools)
            },
            "textures": {
                "quality": "max",           // max | high | balanced | light (see pipeline::quality)
                "encoder": 2,               // DXT effort: 0 fast, 1 good, 2 best
                "lossless_normals": false   // BGRA8888 normal maps (4x heavier, no block artefacts)
            },
            "props": {
                "physics": true,
                "lods": true,               // the game's lower levels of detail become $lod models
                "collision": "game",        // game | parts | hull | coacd
                "workers": (cpus() / 2).clamp(1, 16),
                "gltf": false               // also a .glb per model (exports/<game>/gltf)
            },
            "characters": {
                "max_tris": 60000,
                "preview_size": 512         // texture size of the 3D preview of a character
            },
            "sounds": {
                "format": "auto",           // auto | flac | wav
                "workers": cpus(),
                "tags": true,               // title / album / language... written into each file
                "skip_stubs": true,         // skip bank copies of the first bytes of streamed music
                "languages": "all"          // all | english | neutral
            },
            "viewer": {
                "texture_size": 1024        // textures of the 3D previews
            },
            "updates": {
                "check": true               // look for a newer release at launch (GitHub)
            }
        })
    })
}

fn merge(base: &Value, over: &Value) -> Value {
    let mut out = base.clone();
    let Some(over) = over.as_object() else {
        return out;
    };
    for (section, values) in over {
        let (Some(dst), Some(values)) = (out.get_mut(section).and_then(Value::as_object_mut), values.as_object())
        else {
            continue;
        };
        for (k, v) in values {
            let Some(d) = dst.get_mut(k) else { continue };
            match d {
                Value::Bool(_) if v.is_boolean() => *d = v.clone(),
                Value::Number(_) => {
                    if let Some(n) = v.as_f64() {
                        *d = json!(n as i64);
                    }
                }
                Value::String(_) if v.is_string() => *d = v.clone(),
                _ => {}
            }
        }
    }
    // the formats of 1.x that needed ffmpeg
    if matches!(out["sounds"]["format"].as_str(), Some("mp3" | "ogg")) {
        out["sounds"]["format"] = json!("auto");
    }
    out
}

type Stamp = (std::path::PathBuf, i64);
static CACHE: Mutex<Option<(Stamp, Value)>> = Mutex::new(None);
static SAVE: Mutex<()> = Mutex::new(());

pub fn load() -> Value {
    let f = config::get().settings_file();
    let stamp = (f.clone(), files::mtime_ns(&f));
    let mut c = CACHE.lock();
    if let Some((s, v)) = c.as_ref() {
        if *s == stamp {
            return v.clone();
        }
    }
    let v = merge(defaults(), &files::read_json(&f).unwrap_or(Value::Object(Map::new())));
    *c = Some((stamp, v.clone()));
    v
}

pub fn get(section: &str, key: &str) -> Value {
    load()[section][key].clone()
}
pub fn text(section: &str, key: &str) -> String {
    get(section, key).as_str().unwrap_or_default().to_string()
}
pub fn flag(section: &str, key: &str) -> bool {
    get(section, key).as_bool().unwrap_or_default()
}
pub fn int(section: &str, key: &str) -> i64 {
    get(section, key).as_i64().unwrap_or_default()
}

/// Keep numeric settings in a range the machine accepts (0 or 500 workers would hang or crash a batch).
fn bounded(section: &mut Map<String, Value>) {
    for (key, lo, hi) in [("workers", 1, 61), ("port", 1024, 65535)] {
        if let Some(v) = section.get(key) {
            match v.as_f64() {
                Some(n) => {
                    section.insert(key.into(), json!((n as i64).clamp(lo, hi)));
                }
                None => {
                    section.shift_remove(key);
                }
            }
        }
    }
}

/// Merge `patch` (any subset of sections/keys) into the stored settings.
pub fn save(patch: &Value) -> std::io::Result<Value> {
    let merged = {
        let _one = SAVE.lock(); // concurrent writes would otherwise overwrite each other's keys
        let mut patch = patch.clone();
        if let Some(o) = patch.as_object_mut() {
            for v in o.values_mut().filter_map(Value::as_object_mut) {
                bounded(v);
            }
        }
        let merged = merge(&load(), &patch);
        files::write_json(&config::get().settings_file(), &merged)?;
        *CACHE.lock() = None;
        merged
    };
    apply(&merged);
    Ok(merged)
}

pub fn reset() -> std::io::Result<Value> {
    files::remove_file(&config::get().settings_file())?;
    *CACHE.lock() = None;
    let s = load();
    apply(&s);
    Ok(s)
}

/// True on a fresh install: the tour was not seen and nothing exists yet (an update of an older version, which
/// already has settings, exports or game caches, never shows it).
pub fn first_run() -> bool {
    if flag("general", "onboarded") {
        return false;
    }
    let c = config::get();
    let used = c.settings_file().exists()
        || !files::children(&c.workspace.join("games")).is_empty()
        || !files::children(&c.exports()).is_empty();
    !used
}

/// Push the settings the configuration carries (paths, addon folder, encoder effort).
pub fn apply(s: &Value) {
    config::update(|c| {
        c.refresh(&s["paths"]);
        c.namespace = config::clean_namespace(s["general"]["namespace"].as_str().unwrap_or(""));
        c.encoder = s["textures"]["encoder"].as_u64().unwrap_or(2).min(2) as u8;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_ill_typed_values_are_ignored() {
        let m = merge(
            defaults(),
            &json!({"props": {"physics": "yes", "workers": 3.7, "nope": 1}, "x": {}, "sounds": {"format": "mp3"},
                    "paths": {"gmod": "D:/g", "ffmpeg": "x"}}),
        );
        assert_eq!(m["props"]["physics"], true);
        assert_eq!(m["props"]["workers"], 3);
        assert_eq!(m["sounds"]["format"], "auto");
        assert_eq!(m["paths"]["gmod"], "D:/g");
        assert!(m.get("x").is_none() && m["paths"].get("ffmpeg").is_none());
    }

    #[test]
    fn numbers_are_bounded() {
        let mut s = json!({"workers": 500, "port": "x"});
        bounded(s.as_object_mut().unwrap());
        assert_eq!(s, json!({"workers": 61}));
    }
}
