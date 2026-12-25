//! Batches: many models converted side by side by a few threads. One model never stops a batch: its failure, a panic
//! included, is one line of the report.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::Result;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::Config;
use crate::progress::{is_cancelled, Cancel};
use crate::sources::Source;
use crate::targets::gltf;
use crate::targets::source::build::{build_model, BuildOptions};
use crate::targets::source::character::{build_character, CharacterOptions};
use crate::targets::source::collision::Method;
use crate::targets::source::materials;
use crate::{catalog, files, logs, settings, text};

const MAX_WORKERS: usize = 61;
/// Player models built side by side: each holds a whole family (about 1 GB at peak).
const CHARACTER_WORKERS: usize = 8;

/// Threads of a batch; 0 = one per core.
pub fn clamp_workers(n: usize) -> usize {
    (if n == 0 { settings::cpus() } else { n }).clamp(1, MAX_WORKERS)
}

/// Player models built side by side with this number of threads.
pub fn character_workers(n: usize) -> usize {
    clamp_workers(n).min(CHARACTER_WORKERS)
}

/// Largest size kept: base colour, normal, derived maps (roughness/metal, emissive).
fn quality(name: &str) -> [usize; 3] {
    match name {
        "high" => [4096, 2048, 2048],
        "balanced" => [2048, 1024, 512],
        "light" => [1024, 512, 256],
        // the game's own resolution for everything but normal maps
        _ => [8192, 2048, 4096],
    }
}

pub fn material_options(name: &str, lossless_normals: bool) -> materials::Options {
    let [base, normal, derived] = quality(name);
    materials::Options {
        max_size: base,
        max_size_normal: normal,
        max_size_secondary: derived,
        max_size_spec: normal,
        lossless_normals,
        ..Default::default()
    }
}

/// How the saved settings (`settings::load`) convert the materials.
fn saved_materials(st: &Value) -> materials::Options {
    let t = &st["textures"];
    material_options(
        t["quality"].as_str().unwrap_or("max"),
        t["lossless_normals"] == json!(true),
    )
}

pub fn prop_options(st: &Value, cancel: &Cancel) -> BuildOptions {
    let p = &st["props"];
    BuildOptions {
        physics: p["physics"] != json!(false),
        lods: p["lods"] != json!(false),
        collision: Method::parse(p["collision"].as_str().unwrap_or("game")),
        mat: saved_materials(st),
        cancel: cancel.clone(),
    }
}

pub fn character_options(st: &Value, cancel: &Cancel) -> CharacterOptions {
    CharacterOptions {
        max_tris: st["characters"]["max_tris"].as_u64().unwrap_or(60_000) as usize,
        mat: saved_materials(st),
        cancel: cancel.clone(),
        ..Default::default()
    }
}

/// What a batch did.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub struct Stats {
    pub ok: usize,
    pub partial: usize,
    pub failed: usize,
    pub skipped: usize,
    #[serde(rename = "cancelled", skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(rename = "seconds")]
    pub seconds: f64,
    #[serde(rename = "report")]
    pub report: PathBuf,
}

pub struct Batch<'a> {
    pub source: &'a dyn Source,
    pub cfg: &'a Config,
    pub workers: usize,
    pub cancel: Cancel,
    /// One call per model, never two at once.
    pub on_result: &'a (dyn Fn(&Value) + Sync),
}

fn failed(key: &str, why: String) -> Value {
    json!({"key": key, "status": "FAILED", "model": "", "errors": [why], "notes": [], "seconds": {}})
}

impl Batch<'_> {
    /// Mesh size of props, for the order of the batch and the estimate of the time left.
    fn sizes(&self, keys: &[String]) -> HashMap<String, f64> {
        let Ok(c) = catalog::of(self.source.id()) else {
            return HashMap::new();
        };
        let size = |k: &String| Some((k.clone(), c.get(k)?.size as f64));
        keys.iter().filter_map(size).collect()
    }

    /// Convert props, the biggest first: a big model started last kept one worker busy for minutes while the others had
    /// nothing left to do. `on_plan` receives the mesh sizes and the number of threads.
    pub fn props(
        &self,
        keys: &[String],
        opts: &BuildOptions,
        report: Option<PathBuf>,
        on_plan: &dyn Fn(HashMap<String, f64>, usize),
    ) -> Result<Stats> {
        let sizes = self.sizes(keys);
        let mut order = keys.to_vec();
        order.sort_by(|a, b| {
            let of = |k: &String| sizes.get(k).copied().unwrap_or(0.0);
            of(b).total_cmp(&of(a))
        });
        on_plan(sizes, self.threads(keys.len()));
        let opts = BuildOptions {
            cancel: self.cancel.clone(),
            ..opts.clone()
        };
        self.run("run", report, &order, |key| {
            Ok(serde_json::to_value(build_model(self.source, key, self.cfg, &opts)?)?)
        })
    }

    /// Build the player models of the characters `ids`, all their variations.
    pub fn characters(&self, ids: &[String], opts: &CharacterOptions) -> Result<Stats> {
        let opts = CharacterOptions {
            cancel: self.cancel.clone(),
            ..opts.clone()
        };
        let batch = Batch {
            workers: character_workers(self.workers),
            cancel: self.cancel.clone(),
            ..*self
        };
        batch.run("pm", None, ids, |id| {
            let Some(c) = self.source.character(id) else {
                return Ok(failed(id, format!("unknown character {id}")));
            };
            let r = build_character(self.source, &c, &opts, self.cfg)?;
            Ok(
                json!({"key": id, "status": r.status, "model": r.model, "errors": r.errors, "notes": r.notes,
                      "seconds": r.seconds}),
            )
        })
    }

    /// Write the .glb of models.
    pub fn gltf(&self, keys: &[String], size: usize) -> Result<Stats> {
        self.run("gltf", None, keys, |key| {
            let t = Instant::now();
            let model = gltf::export(self.source, key, self.cfg, size)?;
            let seconds = text::round_to(t.elapsed().as_secs_f64(), 2);
            Ok(json!({"key": key, "status": "OK", "model": model, "errors": [], "seconds": {"total": seconds}}))
        })
    }

    fn threads(&self, items: usize) -> usize {
        clamp_workers(self.workers).min(items.max(1))
    }

    fn run(
        &self,
        name: &str,
        report: Option<PathBuf>,
        keys: &[String],
        work: impl Fn(&str) -> Result<Value> + Sync,
    ) -> Result<Stats> {
        let start = Instant::now();
        let report = report.unwrap_or_else(|| {
            self.cfg
                .reports()
                .join(format!("{name}_{}.jsonl", logs::stamp().replace('-', "_")))
        });
        std::fs::create_dir_all(report.parent().unwrap_or(Path::new(".")))?;
        if let Err(e) = logs::guarded("warm-up", || {
            self.source.warm_up();
            Ok(())
        }) {
            log::warn!(target: "omni.pipeline", "warm-up skipped: {e:#}");
        }
        let out = Mutex::new((std::fs::File::create(&report)?, Stats::default()));
        let next = AtomicUsize::new(0);
        let worker = || {
            while let Some(key) = keys.get(next.fetch_add(1, Ordering::Relaxed)) {
                if self.cancel.is_set() {
                    return;
                }
                let r = match logs::guarded("conversion", || work(key)) {
                    Ok(r) => r,
                    Err(e) if is_cancelled(&e) => return,
                    Err(e) => failed(key, format!("{e:#}")),
                };
                let mut out = out.lock();
                match r["status"].as_str() {
                    Some("OK") => out.1.ok += 1,
                    Some("PARTIAL") => out.1.partial += 1,
                    Some("SKIPPED") => out.1.skipped += 1,
                    _ => out.1.failed += 1,
                }
                let _ = writeln!(out.0, "{r}");
                (self.on_result)(&r);
            }
        };
        std::thread::scope(|s| -> std::io::Result<()> {
            for i in 0..self.threads(keys.len()) {
                std::thread::Builder::new()
                    .name(format!("convert-{i}"))
                    .stack_size(8 << 20)
                    .spawn_scoped(s, worker)?;
            }
            Ok(())
        })?;
        let mut stats = out.into_inner().1;
        stats.cancelled = self.cancel.is_set();
        stats.seconds = text::round_to(start.elapsed().as_secs_f64(), 1);
        stats.report = report;
        Ok(stats)
    }
}

/// Lines of a report.
pub fn read_report(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Every batch report of the workspace, the most recent first.
pub fn reports(cfg: &Config) -> Vec<PathBuf> {
    let mut all = files::children(&cfg.reports());
    all.retain(|f| files::ext(f) == ".jsonl");
    all.sort_by_key(|f| std::cmp::Reverse(files::mtime_ns(f)));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Asset;
    use crate::ir::{Material, Model, SoundRef, TextureData};
    use crate::progress::Say;
    use crate::sources::{Characters, Materials};
    use crate::texcatalog::TextureIndex;
    use anyhow::bail;
    use std::sync::Arc;

    struct Nothing;
    impl Source for Nothing {
        fn id(&self) -> &str {
            "nothing"
        }
        fn title(&self) -> &str {
            "Nothing"
        }
        fn catalog_rows(&self) -> Result<Vec<Asset>> {
            Ok(Vec::new())
        }
        fn load_model(&self, _: &str, _: u32) -> Result<(Model, Materials)> {
            bail!("no model")
        }
        fn load_material(&self, _: &str) -> Result<Material> {
            bail!("no material")
        }
        fn load_texture(&self, _: &str) -> Result<Option<TextureData>> {
            Ok(None)
        }
        fn texture_png(&self, _: &str, _: &str, _: usize, _: bool) -> Result<Vec<u8>> {
            bail!("no texture")
        }
        fn texture_index(&self, _: Say) -> Result<TextureIndex> {
            bail!("no texture")
        }
        fn characters(&self) -> Arc<Characters> {
            Arc::default()
        }
        fn list_sounds(&self, _: Say, _: bool) -> Result<Vec<SoundRef>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_failure_never_stops_a_batch() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::at(d.path());
        let seen = Mutex::new(Vec::new());
        let batch = Batch {
            source: &Nothing,
            cfg: &cfg,
            workers: 3,
            cancel: Cancel::default(),
            on_result: &|r| seen.lock().push(r["key"].as_str().unwrap().to_string()),
        };
        let keys: Vec<String> = (0..10).map(|i| i.to_string()).collect();
        let work = |k: &str| match k {
            "3" => panic!("broken"),
            "4" => bail!("no"),
            "5" => Ok(json!({"key": k, "status": "SKIPPED"})),
            _ => Ok(json!({"key": k, "status": "OK"})),
        };
        let s = batch.run("t", None, &keys, work).unwrap();
        assert_eq!((s.ok, s.failed, s.skipped), (7, 2, 1));
        assert_eq!(read_report(&s.report).len(), 10);
        assert_eq!(seen.lock().len(), 10);
        let v = serde_json::to_value(&s).unwrap();
        assert!(v["OK"] == 7 && v["PARTIAL"] == 0 && v.get("cancelled").is_none());
        batch.cancel.set();
        let s = batch.run("t", None, &keys, work).unwrap();
        assert!(s.cancelled && s.ok == 0);
    }
}
