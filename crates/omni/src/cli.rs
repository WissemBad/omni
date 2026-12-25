//! `omni-cli`: the same games and the same exports as the interface, from a console.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::catalog::{self, Asset, Catalog, Filter};
use crate::instance::{self, Server};
use crate::progress::Task;
use crate::sources::glacier::outfit::body_type;
use crate::sources::{self, Source};
use crate::subset::{self, Hooks};
use crate::targets::audio::{self, SoundOptions};
use crate::targets::source::character::{build_character, build_parts, CharacterOptions, CharacterResult};
use crate::targets::source::deploy;
use crate::targets::source::playermodel::Body;
use crate::{config, files, games, pipeline, preview, progress, relocate, settings, windows};

#[derive(Parser)]
#[command(name = "omni-cli", version, about = "Game assets to Garry's Mod and glTF")]
struct Cli {
    /// The game: its id in the library
    #[arg(long, global = true, default_value = games::BUILTIN)]
    source: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The interface in the default browser
    Ui {
        #[arg(long, default_value_t = instance::PORT)]
        port: u16,
        /// Open the browser (default: as set)
        #[arg(long, overrides_with = "no_open")]
        open: bool,
        #[arg(long)]
        no_open: bool,
    },
    /// Open a folder, a .mdl or a .gma in the viewer, without any game
    View {
        target: Option<PathBuf>,
        #[arg(long, default_value_t = instance::PORT)]
        port: u16,
    },
    /// The games of the library; `games add <folder>` adds one and prepares it
    Games {
        #[command(subcommand)]
        action: Option<GamesAction>,
    },
    /// List models by name, or by id
    Search {
        #[arg(default_value = "")]
        text: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Read the list of the game's models again
    Index,
    /// Convert models for Garry's Mod
    Convert {
        #[arg(long, num_args = 1..)]
        hash: Vec<String>,
        /// Models whose name contains this text
        #[arg(long = "match")]
        matching: Option<String>,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[command(flatten)]
        props: PropArgs,
    },
    /// Convert a random selection of models, several at a time
    Batch {
        #[arg(long = "match", default_value = "")]
        matching: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// 0 = one per core
        #[arg(long, default_value_t = 4)]
        workers: usize,
        /// Leave larger meshes out (0 = no limit)
        #[arg(long, default_value_t = 0)]
        max_kb: i64,
        #[command(flatten)]
        props: PropArgs,
    },
    /// Write models as .glb (Blender, any glTF tool)
    Gltf {
        #[arg(required = true)]
        hash: Vec<String>,
        /// Largest texture
        #[arg(long, default_value_t = 4096)]
        size: usize,
    },
    /// Write the light .glb the interface shows
    Preview {
        #[arg(required = true)]
        hash: Vec<String>,
    },
    /// Build a player model from character parts (an id, or a piece of path)
    Pm {
        name: String,
        #[arg(required = true)]
        parts: Vec<String>,
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long, value_enum, default_value_t = Template::Male)]
        template: Template,
        #[command(flatten)]
        character: CharacterArgs,
    },
    /// List the characters of the game
    Outfits {
        #[arg(default_value = "")]
        text: String,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Build a player model from a character (variations become bodygroups and skins)
    PmOutfit {
        /// Its id, or a fragment that matches a single one
        family: String,
        /// Variation numbers to keep, separated by commas (default: all)
        #[arg(long, value_delimiter = ',')]
        variants: Vec<i64>,
        #[arg(long, default_value = "")]
        name: String,
        #[arg(long, default_value = "")]
        title: String,
        #[command(flatten)]
        character: CharacterArgs,
    },
    /// Export the sounds of the game to a folder tree
    Sounds {
        /// Default: the sounds folder of the game
        #[arg(long)]
        out: Option<PathBuf>,
        /// auto: Vorbis kept as it is in .ogg files, the others in lossless .flac
        #[arg(long, default_value = "auto", value_parser = audio::FORMATS)]
        format: String,
        /// Only the sounds whose path contains this text
        #[arg(long = "match", default_value = "")]
        matching: String,
        /// Stop after this number of sounds (0 = all)
        #[arg(long, default_value_t = 0)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        workers: usize,
        /// Rewrite files already exported (new names, new tags)
        #[arg(long)]
        force: bool,
        /// With --force: remove the files of an earlier naming
        #[arg(long)]
        clean: bool,
    },
    /// Convert only the models listed in a text file (one .mdl per line) into an addon of their own
    Subset {
        list: PathBuf,
        /// Addon folder to write
        out: PathBuf,
        #[arg(long, default_value_t = 0)]
        workers: usize,
        /// Only say what each line is
        #[arg(long)]
        dry_run: bool,
    },
    /// Link the addon of the game in Garry's Mod
    Deploy {
        #[arg(long)]
        remove: bool,
    },
    /// Pack the addon of the game in a .gma
    Gma,
    /// Show the Omni folder; `home set <folder>` and `home reset` move it
    Home {
        #[command(subcommand)]
        action: Option<HomeAction>,
    },
    /// Check omni's reading of the game's entities against the game's own class schemas
    Schema {
        /// Also check the properties of this number of outfit templates
        #[arg(long, default_value_t = 0)]
        audit: usize,
    },
}

#[derive(Subcommand)]
enum GamesAction {
    Add { folder: PathBuf },
    Remove { id: String },
}

#[derive(Subcommand)]
enum HomeAction {
    Set { folder: PathBuf },
    Reset,
}

#[derive(Clone, Copy, ValueEnum)]
enum Quality {
    /// The game's own resolution, normal maps 2048
    Max,
    /// 4096, normal maps 2048
    High,
    /// 2048, normal maps 1024
    Balanced,
    /// 1024, normal maps 512
    Light,
}

#[derive(Clone, Copy, ValueEnum)]
enum Collision {
    /// The game's own shapes, else one hull per part
    Game,
    /// Computed from the mesh
    Parts,
    /// A single hull
    Hull,
    /// Precise decomposition, slow
    #[value(alias = "coacd")]
    Precise,
}

#[derive(Clone, Copy, ValueEnum)]
enum Template {
    Male,
    Female,
}

#[derive(Args)]
struct PropArgs {
    #[arg(long)]
    no_physics: bool,
    /// Keep only the highest level of detail
    #[arg(long)]
    no_lods: bool,
    #[arg(long, value_enum, default_value_t = Collision::Game)]
    collision: Collision,
    /// Default: as set
    #[arg(long, value_enum)]
    tex_quality: Option<Quality>,
    /// Uncompressed normal maps (four times larger)
    #[arg(long)]
    lossless_normals: bool,
}

#[derive(Args)]
struct CharacterArgs {
    #[arg(long, default_value_t = 2)]
    lod: u32,
    #[arg(long, default_value_t = 60_000)]
    max_tris: usize,
    /// Default: as set
    #[arg(long, value_enum)]
    tex_quality: Option<Quality>,
}

fn name_of(v: impl ValueEnum) -> String {
    v.to_possible_value()
        .map(|p| p.get_name().to_string())
        .unwrap_or_default()
}

/// The saved settings, with the texture quality asked for.
fn saved(quality: Option<Quality>) -> Value {
    let mut st = settings::load();
    if let Some(q) = quality {
        st["textures"]["quality"] = name_of(q).into();
    }
    st
}

impl PropArgs {
    fn options(&self) -> crate::targets::source::build::BuildOptions {
        let mut st = saved(self.tex_quality);
        st["props"]["physics"] = (!self.no_physics).into();
        st["props"]["lods"] = (!self.no_lods).into();
        st["props"]["collision"] = match self.collision {
            Collision::Precise => "coacd".into(), // its name in the settings since 1.0
            c => name_of(c).into(),
        };
        st["textures"]["lossless_normals"] = self.lossless_normals.into();
        pipeline::prop_options(&st, &Default::default())
    }
}

impl CharacterArgs {
    fn options(&self) -> CharacterOptions {
        CharacterOptions {
            lod: self.lod,
            max_tris: self.max_tris,
            ..pipeline::character_options(&saved(self.tex_quality), &Default::default())
        }
    }
}

// ---- what the commands share ---------------------------------------------------------------------------------
/// The list of models of a game, read when it is not there yet.
fn models(source: &Arc<dyn Source>) -> Result<Arc<Catalog>> {
    let cat = catalog::of(source.id())?;
    if cat.count() == 0 {
        cat.build(false, || source.catalog_rows())?;
    }
    Ok(cat)
}

fn named(source: &Arc<dyn Source>, text: &str, limit: i64) -> Result<Vec<Asset>> {
    let filter = Filter {
        q: text.into(),
        ..Default::default()
    };
    models(source)?.search(&filter, limit, 0)
}

/// Ids as the sources write them.
fn upper(keys: &[String]) -> Vec<String> {
    keys.iter().map(|k| k.to_uppercase()).collect()
}

fn print(v: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// Reports of a long step, one line each.
fn told<T>(run: impl FnOnce(&Task) -> Result<T>) -> Result<T> {
    run(&Task {
        say: &|m| println!("{m}"),
        stage: &|label, _| println!("{label}"),
        ..progress::quiet()
    })
}

fn failed_if(r: &CharacterResult) -> Result<()> {
    print(r);
    ensure!(r.status == "OK", "{}", r.errors.join(" ; "));
    Ok(())
}

/// A part of a character: its id, or pieces of its path (`kit_magnolia_tux/pants_kit_magnolia`). Every piece must
/// appear in the path, the last one preferably as the exact name of the part.
fn part(source: &Arc<dyn Source>, text: &str) -> Result<String> {
    let low = text.trim().to_lowercase();
    if low.len() == 16 && low.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(low.to_uppercase());
    }
    let pieces: Vec<&str> = low.split('/').filter(|p| !p.is_empty()).collect();
    let leaf = pieces.last().context("nom de pièce vide")?;
    let filter = Filter {
        skinned: Some(true),
        named_only: false,
        ..Default::default()
    };
    let rank = |a: Asset| {
        let path = if a.name.is_empty() { &a.rel } else { &a.name }.to_lowercase();
        let last = path.rsplit('/').next().unwrap_or_default();
        let exact = last == *leaf || last.starts_with(&format!("{leaf}."));
        pieces
            .iter()
            .all(|p| path.contains(p))
            .then_some((!exact, path.len(), a.key))
    };
    let best = models(source)?
        .search(&filter, -1, 0)?
        .into_iter()
        .filter_map(rank)
        .min();
    Ok(best
        .with_context(|| format!("aucune pièce ne correspond à « {text} »"))?
        .2)
}

fn show_result(done: &AtomicUsize, total: usize, r: &Value) {
    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let errors: Vec<String> = r["errors"].as_array().into_iter().flatten().map(text).collect();
    let seconds = r["seconds"].as_f64().or(r["seconds"]["total"].as_f64()).unwrap_or(0.0);
    let (status, key, model) = (text(&r["status"]), text(&r["key"]), text(&r["model"]));
    println!(
        "[{n}/{total}] {status:7} {key} {model} {seconds}s {}",
        errors.join(" ; ")
    );
}

// ---- commands ------------------------------------------------------------------------------------------------
fn ui(port: u16, page: &str, open: bool) -> Result<()> {
    let show = |url: &str| {
        if open {
            if let Err(e) = windows::open_url(&format!("{url}{page}")) {
                eprintln!("{e:#}");
            }
        }
    };
    if let Some(url) = instance::running(port) {
        println!("omni tourne déjà : {url}");
        show(&url);
        return Ok(());
    }
    let server = Server::start(port)?;
    println!(
        "omni : {}  (Ctrl+C ou « Arrêter omni » dans les réglages pour quitter)",
        server.url
    );
    show(&server.url);
    server.wait();
    Ok(())
}

fn library(action: Option<GamesAction>) -> Result<()> {
    match action {
        None => {
            for id in sources::ids() {
                let d = sources::describe(&id)?;
                let state = if games::status(&id)["ready"] == true {
                    "prêt"
                } else {
                    "à préparer"
                };
                println!("{id:<24} {:<36} {state}", d["title"].as_str().unwrap_or_default());
            }
        }
        Some(GamesAction::Add { folder }) => {
            let g = games::add(&folder)?;
            println!("{} : {}", g.id, g.title);
            ensure!(
                g.supported,
                "{}",
                g.reason.unwrap_or_else(|| "jeu non pris en charge".into())
            );
            print(&told(|t| games::prepare(&g.id, t))?);
        }
        Some(GamesAction::Remove { id }) => ensure!(games::remove(&id)?, "jeu inconnu : {id}"),
    }
    Ok(())
}

fn batch(source: &Arc<dyn Source>, assets: Vec<Asset>, workers: usize, props: &PropArgs) -> Result<()> {
    let keys: Vec<String> = assets.into_iter().map(|a| a.key).collect();
    println!("{} modèle(s)", keys.len());
    let (done, cfg) = (AtomicUsize::new(0), config::get());
    let run = pipeline::Batch {
        source: &**source,
        cfg: &cfg,
        workers,
        cancel: Default::default(),
        on_result: &|r| show_result(&done, keys.len(), r),
    };
    print(&run.props(&keys, &props.options(), None, &|_, _| {})?);
    Ok(())
}

fn schema(source: &Arc<dyn Source>, audit: usize) -> Result<()> {
    let game = source
        .outfits()
        .with_context(|| format!("{} : pas de schémas de classes", source.title()))?;
    let (outfits, all) = (&game.outfits, game.outfits.outfits(game));
    let book = outfits.schema(game);
    println!("class schemas: {} classes", book.classes.len());
    let orphans = book.without_schema(game);
    let some: Vec<&str> = orphans.iter().take(5).map(String::as_str).collect();
    println!(
        "blueprints without a class schema: {} {}",
        orphans.len(),
        some.join(", ")
    );
    let problems = outfits.problems(game);
    println!(
        "properties read by id: {}",
        if problems.is_empty() {
            "all consistent with the schemas"
        } else {
            ""
        }
    );
    problems.iter().for_each(|p| println!("  ! {p}"));
    if audit > 0 {
        let mut total = [0; 3];
        for (_, _, h, _) in all.iter().take(audit) {
            if let Some(t) = game.entities.template(game, *h) {
                let props = t.subs.iter().flat_map(|s| &s.props).chain(&t.overrides);
                book.audit(props).iter().zip(&mut total).for_each(|(n, t)| *t += n);
            }
        }
        let [ok, unknown, mismatch] = total;
        println!("outfit properties checked: {ok} ok, {unknown} unknown (material parameters, script values), {mismatch} wrong");
    }
    ensure!(problems.is_empty(), "le jeu a changé");
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    if let Command::Ui { .. } | Command::View { .. } = cli.command {
        instance::begin(false);
    } else {
        settings::apply(&settings::load());
    }
    let source = || sources::get(&cli.source);
    let cfg = config::get();
    match cli.command {
        Command::Ui { port, open, no_open } => {
            return ui(
                port,
                "/",
                !no_open && (open || settings::flag("general", "open_browser")),
            );
        }
        Command::View { target, port } => {
            let target = target.unwrap_or_default();
            ensure!(
                target.as_os_str().is_empty() || target.exists(),
                "introuvable : {}",
                target.display()
            );
            return ui(port, &instance::view_page(&target), true);
        }
        Command::Games { action } => return library(action),
        Command::Search { text, limit } => {
            let source = source()?;
            let hits = named(&source, &text, limit as i64)?;
            let by_id = models(&source)?.get(&text.to_uppercase());
            for a in hits.into_iter().chain(by_id) {
                println!("{} {} {}", a.key, a.size, a.rel);
            }
        }
        Command::Index => {
            let source = source()?;
            println!(
                "{} modèles",
                catalog::of(source.id())?.build(true, || source.catalog_rows())?
            );
        }
        Command::Convert {
            hash,
            matching,
            limit,
            props,
        } => {
            let source = source()?;
            let mut assets = Vec::new();
            for k in upper(&hash) {
                assets.push(
                    models(&source)?
                        .get(&k)
                        .with_context(|| format!("modèle inconnu : {k}"))?,
                );
            }
            if let Some(text) = matching {
                assets.extend(named(&source, &text, limit as i64)?);
            }
            ensure!(!assets.is_empty(), "aucun modèle : --hash <id>... ou --match <texte>");
            batch(&source, assets, 1, &props)?;
        }
        Command::Batch {
            matching,
            limit,
            seed,
            workers,
            max_kb,
            props,
        } => {
            let source = source()?;
            let mut pool = named(&source, &matching, -1)?;
            pool.retain(|a| !a.name.is_empty() && (max_kb == 0 || a.size <= max_kb * 1024));
            pool.sort_by_cached_key(|a| crate::text::sha1_tag(&format!("{seed} {}", a.key), 40));
            pool.truncate(limit);
            batch(&source, pool, workers, &props)?;
        }
        Command::Gltf { hash, size } => {
            let source = source()?;
            for k in upper(&hash) {
                println!("{}", crate::targets::gltf::export(&*source, &k, &cfg, size)?);
            }
        }
        Command::Preview { hash } => {
            let source = source()?;
            for k in upper(&hash) {
                let (model, materials) = source.load_model(&k, 0)?;
                let out = cfg.previews().join(source.id()).join("props").join(format!("{k}.glb"));
                let size = settings::int("viewer", "texture_size").max(64) as usize;
                preview::model(&*source, &model, &materials, &out, size)?;
                println!("{}", out.display());
            }
        }
        Command::Pm {
            name,
            parts,
            title,
            template,
            character,
        } => {
            let source = source()?;
            let keys = parts.iter().map(|p| part(&source, p)).collect::<Result<Vec<_>>>()?;
            let opts = CharacterOptions {
                name,
                title,
                body: Body::parse(&name_of(template)),
                ..character.options()
            };
            failed_if(&build_parts(&*source, &keys, &opts, &cfg)?)?;
        }
        Command::Outfits { text, limit } => {
            let all = source()?.characters();
            let low = text.to_lowercase();
            let mut found: Vec<_> = all.values().filter(|c| c.id.to_lowercase().contains(&low)).collect();
            found.sort_by(|a, b| a.id.cmp(&b.id));
            for c in found.iter().take(limit) {
                let body = if c.body.is_empty() { body_type(&c.id) } else { &c.body };
                println!("{:<70} {:3} variation(s)  {body}", c.id, c.variants.len());
            }
            println!("{} personnage(s)", found.len());
        }
        Command::PmOutfit {
            family,
            variants,
            name,
            title,
            character,
        } => {
            let source = source()?;
            let all = source.characters();
            let low = family.to_lowercase();
            let exact = all.values().find(|c| c.id.to_lowercase() == low);
            let close: Vec<_> = all.values().filter(|c| c.id.to_lowercase().contains(&low)).collect();
            let mut c = match (exact, &close[..]) {
                (Some(c), _) => c.clone(),
                (None, [c]) => (*c).clone(),
                (None, []) => bail!("aucun personnage ne correspond à « {family} »"),
                (None, many) => {
                    let ids: Vec<&str> = many.iter().take(30).map(|c| c.id.as_str()).collect();
                    bail!(
                        "{} personnages correspondent à « {family} » :\n  {}",
                        many.len(),
                        ids.join("\n  ")
                    );
                }
            };
            if !variants.is_empty() {
                c.variants.retain(|v| variants.contains(&v.v));
                ensure!(!c.variants.is_empty(), "variation(s) inconnue(s)");
            }
            let opts = CharacterOptions {
                name,
                title,
                ..character.options()
            };
            failed_if(&build_character(&*source, &c, &opts, &cfg)?)?;
        }
        Command::Sounds {
            out,
            format,
            matching,
            limit,
            workers,
            force,
            clean,
        } => {
            let source = source()?;
            let st = settings::load()["sounds"].take();
            let workers = if workers > 0 {
                workers
            } else {
                st["workers"].as_u64().unwrap_or(0) as usize
            };
            let base = cfg.sounds_dir(source.id());
            let out = out.unwrap_or_else(|| if format == "auto" { base } else { base.join(&format) });
            let opts = SoundOptions {
                format,
                workers: if workers > 0 { workers } else { settings::cpus() },
                matching,
                limit,
                tags: st["tags"] == true,
                skip_stubs: st["skip_stubs"] == true,
                force,
                clean,
                ..Default::default()
            };
            let summary = told(|t| {
                let refs = source.list_sounds(t.say, false)?;
                audio::export(&*source, refs, &out, &opts, t)
            })?;
            print(&summary);
            println!("-> {}", out.display());
        }
        Command::Subset {
            list,
            out,
            workers,
            dry_run,
        } => {
            let text = String::from_utf8_lossy(&std::fs::read(&list)?).into_owned();
            let lines = subset::parse(&text);
            ensure!(!lines.is_empty(), "aucun modèle dans la liste");
            let entries = subset::resolve(&lines, &cfg, &cli.source);
            let s = subset::summary(&entries);
            println!("{}/{} modèles retrouvés", s["found"], s["total"]);
            let games: BTreeMap<String, Value> = serde_json::from_value(s["games"].clone())?;
            for (g, n) in games {
                println!("  {g} : {} props, {} playermodels", n["props"], n["characters"]);
            }
            for e in entries.iter().filter(|e| !e.ok()) {
                println!("  ! {} : {}", e.model, e.error);
            }
            if dry_run || s["found"] == 0 {
                return Ok(());
            }
            let (done, total) = (AtomicUsize::new(0), s["found"].as_u64().unwrap_or(0) as usize);
            let hooks = Hooks {
                on_result: &|r| show_result(&done, total, r),
                on_plan: &|_, _| {},
                say: &|m| println!("{m}"),
                cancel: Default::default(),
            };
            print(&subset::run(&entries, &out, &cfg, workers, &hooks)?);
        }
        Command::Deploy { remove } => {
            let d = sources::describe(&cli.source)?;
            let (id, title) = (
                d["id"].as_str().unwrap_or_default(),
                d["title"].as_str().unwrap_or_default(),
            );
            println!(
                "{}",
                if remove {
                    deploy::undeploy(&cfg, id)?
                } else {
                    deploy::deploy(&cfg, id, title)?
                }
            );
        }
        Command::Gma => {
            let d = sources::describe(&cli.source)?;
            println!(
                "{}",
                deploy::build_gma(&cfg, d["id"].as_str().unwrap_or_default())?.display()
            );
        }
        Command::Home { action } => {
            let (folder, reset) = match action {
                None => {
                    print(&json!({"home": cfg.home(), "workspace": cfg.workspace, "exports": cfg.exports()}));
                    return Ok(());
                }
                Some(HomeAction::Set { folder }) => (files::resolve(&folder), false),
                Some(HomeAction::Reset) => (config::default_home(), true),
            };
            let report = relocate::relocate(&cfg, &folder)?;
            if reset {
                config::store_home(None)?;
            }
            println!("Dossier Omni : {} ({})", folder.display(), report.summary());
        }
        Command::Schema { audit } => schema(&source()?, audit)?,
    }
    Ok(())
}

pub fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
        let c = Cli::try_parse_from([
            "omni-cli",
            "convert",
            "--hash",
            "a",
            "b",
            "--collision",
            "coacd",
            "--source",
            "x",
        ])
        .unwrap();
        assert_eq!(c.source, "x");
        let Command::Convert { hash, props, .. } = c.command else {
            panic!()
        };
        assert_eq!(hash, ["a", "b"]);
        assert!(matches!(props.collision, Collision::Precise));
    }
}
