//! Game sources: what a game gives, whatever its engine, and the registry that opens them.
//!
//! Everything a source returns is the neutral representation of [`crate::ir`] or a plain description. Keys are strings
//! chosen by the source (Glacier and Unreal both use 16 hexadecimal digits). Two kinds of sources: the built-in one
//! (007 First Light, set up by the first-run wizard) and the games of the library, opened in place from their files.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use omni_formats::aloc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::catalog::Asset;
use crate::games::{self, Game};
use crate::ir::{Material, Model, Params, SoundRef, TextureData};
use crate::naming::slug;
use crate::progress::Say;
use crate::texcatalog::TextureIndex;

pub mod glacier;
pub mod unreal;

pub type Materials = IndexMap<String, Material>;
/// Material variant of a prop: material of the mesh -> (material that replaces it, parameters set on it).
pub type Variant = IndexMap<String, (String, Params)>;
pub type Characters = IndexMap<String, Character>;

/// The game's own collision of a mesh.
pub struct Collision {
    pub shapes: aloc::Collision,
    /// Id of the resource they come from.
    pub resource: String,
    /// The shapes used when the object is simulated (else those of the static object).
    pub dynamic: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CharacterVariant {
    pub v: i64,
    pub key: String,
    pub name: String,
}

/// One entry of the character browser.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Character {
    pub id: String,
    pub title: String,
    pub kind: String,
    /// The level the outfit belongs to, and the first word after it when the name has one.
    pub mission: String,
    pub role: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reward: Option<bool>,
    pub variants: Vec<CharacterVariant>,
    /// The game's own name of a James Bond outfit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

pub trait Source: Send + Sync {
    fn id(&self) -> &str;
    fn title(&self) -> &str;

    /// Every convertible mesh.
    fn catalog_rows(&self) -> Result<Vec<Asset>>;
    fn load_model(&self, key: &str, lod: u32) -> Result<(Model, Materials)>;
    fn load_material(&self, key: &str) -> Result<Material>;
    /// The material with parameters set by an entity of the game; its key and name tell the variants apart.
    fn load_material_variant(&self, key: &str, _params: &Params) -> Result<Material> {
        self.load_material(key)
    }
    fn load_texture(&self, key: &str) -> Result<Option<TextureData>>;
    /// PNG preview; `channel`: rgb, rgba, r, g, b or a.
    fn texture_png(&self, key: &str, channel: &str, max_dim: usize, normal: bool) -> Result<Vec<u8>>;
    /// The path of a resource in the game, when it is known.
    fn resource_path(&self, _key: &str) -> String {
        String::new()
    }
    fn texture_index(&self, say: Say) -> Result<TextureIndex>;
    fn prop_variants(&self, _key: &str) -> Result<Vec<Variant>> {
        Ok(Vec::new())
    }
    fn load_collision(&self, _key: &str) -> Option<Collision> {
        None
    }
    fn characters(&self) -> Arc<Characters>;
    fn character(&self, id: &str) -> Option<Character> {
        self.characters().get(id).cloned()
    }
    /// Name of the model a character becomes.
    fn character_name(&self, c: &Character) -> String {
        slug(c.variants.first().map_or(&c.id, |v| &v.name), 40)
    }
    /// Every sound with a readable path; `fresh` ignores the list kept on disk.
    fn list_sounds(&self, say: Say, fresh: bool) -> Result<Vec<SoundRef>>;
    fn read_sound(&self, sound: &SoundRef) -> Result<Vec<u8>> {
        sound.read_file()
    }
    /// Builds the shared caches once, before many threads ask for them.
    fn warm_up(&self) {}
    /// 007 First Light: characters are outfit families made of parts, assembled from the game's templates.
    fn outfits(&self) -> Option<&glacier::Glacier> {
        None
    }
    /// Lets go of the files a download is about to replace.
    fn close(&self) {}
}

pub const CAPABILITIES: [&str; 4] = ["props", "characters", "textures", "sounds"];

static OPEN: Mutex<Option<HashMap<String, Arc<dyn Source>>>> = Mutex::new(None);

/// Library games omni has a source for (the built-in game excluded: it keeps its own setup).
fn library() -> Vec<Game> {
    let known = |g: &Game| g.profile == "hitman3" || g.engine == "unreal";
    let mut all = games::load();
    all.retain(|g| g.id != games::BUILTIN && g.supported && known(g));
    all
}

pub fn ids() -> Vec<String> {
    let mut out = vec![games::BUILTIN.to_string()];
    out.extend(library().into_iter().map(|g| g.id));
    out
}

/// The library entry of a source, `None` for the built-in game.
fn find(id: &str) -> Result<Option<Game>> {
    if id == games::BUILTIN || id == "glacier" {
        return Ok(None);
    }
    let found = library().into_iter().find(|g| g.id == id);
    found
        .map(Some)
        .ok_or_else(|| anyhow!("unknown source '{id}' (known: {})", ids().join(", ")))
}

pub fn get(id: &str) -> Result<Arc<dyn Source>> {
    let game = find(id)?;
    let id = game.as_ref().map_or(games::BUILTIN, |g| &g.id).to_string();
    let mut open = OPEN.lock();
    let open = open.get_or_insert_default();
    if let Some(s) = open.get(&id) {
        return Ok(s.clone());
    }
    let s: Arc<dyn Source> = match &game {
        None => Arc::new(glacier::Glacier::bond()?),
        Some(g) if g.engine == "unreal" => Arc::new(unreal::Unreal::open(g)),
        Some(g) => Arc::new(glacier::Glacier::hitman(g)?),
    };
    open.insert(id, s.clone());
    Ok(s)
}

/// id, title, description and capabilities, without opening the game.
pub fn describe(id: &str) -> Result<Value> {
    let Some(g) = find(id)? else {
        return Ok(
            json!({"id": games::BUILTIN, "title": glacier::BOND_TITLE, "description": "Glacier 2 (IO Interactive)",
                         "capabilities": CAPABILITIES}),
        );
    };
    let description = if g.engine == "unreal" {
        format!(
            "Unreal Engine {}",
            g.version.as_deref().filter(|v| !v.is_empty()).unwrap_or("5")
        )
    } else {
        "Glacier 2 (IO Interactive) · HITMAN 3".into()
    };
    let caps = if g.capabilities.is_empty() {
        CAPABILITIES.map(String::from).to_vec()
    } else {
        g.capabilities
    };
    let title = if g.title.is_empty() { &g.id } else { &g.title };
    Ok(json!({"id": g.id, "title": title, "description": description, "capabilities": caps, "engine": g.engine}))
}

/// Forget the open sources: each is opened again (new game folder, new names) at its next use.
pub fn reset() {
    for (_, s) in OPEN.lock().take().into_iter().flatten() {
        s.close();
    }
    unreal::game::forget(None);
}

/// A cached JSON list, reused while `sig` is the same.
pub(crate) fn cached<T: Serialize + for<'a> Deserialize<'a>>(
    file: &Path,
    sig: &Value,
    build: impl FnOnce() -> Vec<T>,
) -> Vec<T> {
    let old = crate::files::read_json(file).filter(|d| d["sig"] == *sig);
    if let Some(items) = old.and_then(|mut d| serde_json::from_value(d["items"].take()).ok()) {
        return items;
    }
    let items = build();
    // an empty list is not kept: names or resources may not be ready yet
    if !items.is_empty() {
        let text = json!({"sig": sig, "items": items}).to_string();
        if let Err(e) = crate::files::write(file, text) {
            log::debug!("{}: {e}", file.display());
        }
    }
    items
}
