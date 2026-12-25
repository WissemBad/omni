//! Extract only the models named in a text file, into an addon of their own.
//!
//! The usual workflow: export everything, sort through it, note the `.mdl` of the models worth keeping (one per line) and
//! have omni extract just those, with their textures, into a small addon instead of a 50 GB one.
//!
//! A line is a path as Garry's Mod knows it (`models/<namespace>/<game>/props/chair.mdl`). It is traced back to what it
//! was made from without needing the export: the game is the folder after the namespace, the rest is the reverse of the
//! naming the conversion uses (the prop catalog for props, the outfit family for playermodels). The models are then
//! converted again, with the current settings, into the folder the user chose.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::Result;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::naming::slug;
use crate::pipeline::{character_options, prop_options, Batch};
use crate::progress::{Cancel, Say};
use crate::sources;
use crate::targets::source::build::prop_of_path;
use crate::targets::source::deploy::write_addon_json;
use crate::{catalog, settings};

pub use omni_formats::modellist::parse;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Prop,
    Character,
    #[serde(rename = "")]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    /// `models/....mdl` as read from the list.
    pub model: String,
    /// Id of the game.
    pub source: String,
    pub kind: Kind,
    /// Prop key, or character (outfit family) id.
    pub key: String,
    pub title: String,
    pub error: String,
}

impl Entry {
    pub fn ok(&self) -> bool {
        self.error.is_empty()
    }
}

/// What a path of a game is: kind, key and title. `Ok(None)` when the game has no such model.
trait Lookup {
    fn find(&mut self, game: &str, inner: &str) -> Option<(Kind, String, String)>;
}

/// The games of the library. Characters and catalogs are read once, when the first path needs them.
struct Library<'a> {
    cfg: &'a Config,
    /// Model file name -> (id, title) of a character, the way the player models are named.
    characters: HashMap<String, HashMap<String, (String, String)>>,
}

impl Library<'_> {
    fn character(&mut self, game: &str, name: &str) -> Option<(Kind, String, String)> {
        if !self.characters.contains_key(game) {
            let src = sources::get(game).ok()?;
            let mut all = HashMap::new();
            for c in src.characters().values() {
                let title = if c.title.is_empty() { &c.id } else { &c.title };
                all.entry(slug(&src.character_name(c), 40))
                    .or_insert_with(|| (c.id.clone(), title.clone()));
            }
            self.characters.insert(game.into(), all);
        }
        let (id, title) = self.characters[game].get(name)?.clone();
        Some((Kind::Character, id, title))
    }
}

impl Lookup for Library<'_> {
    fn find(&mut self, game: &str, inner: &str) -> Option<(Kind, String, String)> {
        if let Some(name) = inner.strip_prefix("pm/") {
            return self.character(game, name);
        }
        let cat = catalog::of(game).ok()?;
        if cat.count() == 0 {
            let src = sources::get(game).ok()?;
            cat.build(false, || src.catalog_rows()).ok()?;
        }
        let r = prop_of_path(&cat, self.cfg, game, inner)?;
        let title = r["rel"].as_str()?.rsplit('/').next()?.to_string();
        Some((Kind::Prop, r["key"].as_str()?.into(), title))
    }
}

/// Trace every model path back to its source. `default` is tried first when the path names no game.
pub fn resolve(lines: &[String], cfg: &Config, default: &str) -> Vec<Entry> {
    let mut library = Library {
        cfg,
        characters: HashMap::new(),
    };
    trace(lines, &sources::ids(), default, &mut library)
}

fn trace(lines: &[String], games: &[String], default: &str, lookup: &mut impl Lookup) -> Vec<Entry> {
    let known = |g: &str| games.iter().any(|i| i == g);
    let mut order: Vec<&str> = if known(default) { vec![default] } else { Vec::new() };
    order.extend(games.iter().map(String::as_str).filter(|g| *g != default));
    let mut one = |model: &String| {
        let path = model.strip_suffix(".mdl").unwrap_or(model);
        let segs: Vec<&str> = path.strip_prefix("models/").unwrap_or(path).split('/').collect();
        let found = if let Some(i) = segs.iter().position(|s| known(s)) {
            // models/<namespace>/<game>/<inner>
            lookup.find(segs[i], &segs[i + 1..].join("/")).map(|f| (segs[i], f))
        } else {
            // no game in the path: every namespace depth, every game
            let tries = order.iter().flat_map(|g| (0..segs.len()).map(move |j| (*g, j)));
            let mut found = None;
            for (g, j) in tries {
                found = lookup.find(g, &segs[j..].join("/")).map(|f| (g, f));
                if found.is_some() {
                    break;
                }
            }
            found
        };
        match found {
            Some((game, (kind, key, title))) => Entry {
                model: model.clone(),
                source: game.into(),
                kind,
                key,
                title,
                error: String::new(),
            },
            None => Entry {
                model: model.clone(),
                source: String::new(),
                kind: Kind::Unknown,
                key: String::new(),
                title: String::new(),
                error: "modèle introuvable dans les jeux de la bibliothèque".into(),
            },
        }
    };
    lines.iter().map(&mut one).collect()
}

pub fn summary(entries: &[Entry]) -> Value {
    let mut games: IndexMap<&str, [usize; 2]> = IndexMap::new();
    for e in entries.iter().filter(|e| e.ok()) {
        games.entry(&e.source).or_default()[usize::from(e.kind == Kind::Character)] += 1;
    }
    let found = entries.iter().filter(|e| e.ok()).count();
    let games: Map<String, Value> = games
        .into_iter()
        .map(|(g, [p, c])| (g.to_string(), json!({"props": p, "characters": c})))
        .collect();
    json!({"total": entries.len(), "found": found, "missing": entries.len() - found, "games": games})
}

pub struct Hooks<'a> {
    pub on_result: &'a (dyn Fn(&Value) + Sync),
    pub on_plan: &'a dyn Fn(HashMap<String, f64>, usize),
    pub say: Say<'a>,
    pub cancel: Cancel,
}

/// Convert the resolved entries into the addon folder `out` with the current settings. `workers`: 0 = as set.
pub fn run(entries: &[Entry], out: &Path, cfg: &Config, workers: usize, hooks: &Hooks) -> Result<Value> {
    let st = settings::load();
    std::fs::create_dir_all(out)?;
    let cfg = Config {
        addon_override: Some(out.to_path_buf()),
        ..cfg.clone()
    };
    let saved = st["props"]["workers"].as_u64().unwrap_or(0) as usize;
    let mut stats = [Map::new(), Map::new()];
    let games: BTreeSet<&str> = entries.iter().filter(|e| e.ok()).map(|e| e.source.as_str()).collect();
    let mut titles = Vec::new();
    for game in &games {
        if hooks.cancel.is_set() {
            break;
        }
        let source = sources::get(game)?;
        titles.push(source.title().to_string());
        let batch = Batch {
            source: &*source,
            cfg: &cfg,
            workers: if workers == 0 { saved } else { workers },
            cancel: hooks.cancel.clone(),
            on_result: hooks.on_result,
        };
        let of = |kind: Kind| -> Vec<String> {
            let own = entries.iter().filter(|e| e.ok() && e.source == *game && e.kind == kind);
            own.map(|e| e.key.clone()).collect()
        };
        let (props, characters) = (of(Kind::Prop), of(Kind::Character));
        if !props.is_empty() {
            (hooks.say)(&format!("{game} : {} prop(s)", props.len()));
            let s = batch.props(&props, &prop_options(&st, &hooks.cancel), None, hooks.on_plan)?;
            stats[0].insert(game.to_string(), serde_json::to_value(s)?);
        }
        if !characters.is_empty() && !hooks.cancel.is_set() {
            (hooks.say)(&format!("{game} : {} playermodel(s)", characters.len()));
            let s = batch.characters(&characters, &character_options(&st, &hooks.cancel))?;
            stats[1].insert(game.to_string(), serde_json::to_value(s)?);
        }
    }
    let title = if titles.is_empty() {
        "sélection".into()
    } else {
        titles.join(" + ")
    };
    write_addon_json(out, &format!("{title} (sélection)"))?;
    let [props, characters] = stats;
    Ok(json!({"props": props, "characters": characters, "folder": out}))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl Lookup for Fake {
        fn find(&mut self, game: &str, inner: &str) -> Option<(Kind, String, String)> {
            match (game, inner) {
                ("007fl", "props/chair") => Some((Kind::Prop, "1".into(), "chair".into())),
                ("other", "pm/eva") => Some((Kind::Character, "eva".into(), "Eva".into())),
                _ => None,
            }
        }
    }

    #[test]
    fn paths_are_traced_back() {
        let lines =
            parse("models/omni/007fl/props/chair.mdl\nmodels/x/y/pm/eva.mdl\nmodels/omni/other/props/chair.mdl\n");
        let games = ["007fl".to_string(), "other".into()];
        let all = trace(&lines, &games, "", &mut Fake);
        let short: Vec<_> = all.iter().map(|e| (e.source.as_str(), e.kind, e.ok())).collect();
        assert_eq!(
            short,
            [
                ("007fl", Kind::Prop, true),
                ("other", Kind::Character, true),
                ("", Kind::Unknown, false)
            ]
        );
        let s = summary(&all);
        assert_eq!(s["games"]["other"], json!({"props": 0, "characters": 1}));
        assert_eq!((&s["found"], &s["missing"]), (&json!(2), &json!(1)));
        assert_eq!(serde_json::to_value(&all[2]).unwrap()["kind"], "");
    }
}
