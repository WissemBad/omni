//! Every compiled model of a folder, scanned again in the background when the list is old.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use super::Root;
use crate::{config, files};

/// Seconds a list is good for.
const FRESH: f64 = 20.0;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub folder: String,
    /// prop | character in the addon of omni, model elsewhere.
    pub kind: &'static str,
    pub mtime: f64,
    pub bytes: u64,
    pub title: String,
    #[serde(skip)]
    low: String,
}

#[derive(Default)]
struct List {
    rows: Arc<Vec<Row>>,
    scanned: f64,
}

pub struct Index {
    source: String,
    pub root: Root,
    list: Mutex<List>,
    /// Held during a scan: two never run side by side.
    scanning: Mutex<()>,
    busy: AtomicBool,
    materials: Mutex<Option<Value>>,
    counted: AtomicBool,
}

/// Name a file shares with the other files of its model.
fn model_stem(name: &str) -> &str {
    let ends = [
        ".dx90.vtx",
        ".dx80.vtx",
        ".sw.vtx",
        ".xbox.vtx",
        ".mdl",
        ".vvd",
        ".vtx",
        ".phy",
        ".ani",
    ];
    ends.iter().find_map(|e| name.strip_suffix(e)).unwrap_or(name)
}

impl Index {
    pub fn new(source: &str, root: Root) -> Arc<Index> {
        Arc::new(Index {
            source: source.into(),
            root,
            list: Mutex::default(),
            scanning: Mutex::new(()),
            busy: AtomicBool::new(false),
            materials: Mutex::new(None),
            counted: AtomicBool::new(false),
        })
    }

    pub fn scan(&self) {
        let _one = self.scanning.lock();
        self.read();
    }

    fn read(&self) {
        let ours = !self.root.external;
        let addon = &self.root.path;
        let prefix = format!("models/{}/", config::get().ns(&self.source));
        let titles = if ours {
            files::read_json(&addon.join("pm_registry.json"))
        } else {
            None
        }
        .unwrap_or_default();
        let mut rows = Vec::new();
        let mut left: Vec<(PathBuf, String)> = vec![match ours {
            true => (addon.join("models"), "models".into()),
            false => (addon.clone(), String::new()),
        }];
        while let Some((dir, rel)) = left.pop() {
            // model name -> (size of its files, date of its .mdl)
            let mut models: BTreeMap<String, (u64, Option<f64>)> = BTreeMap::new();
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let (Ok(kind), Ok(meta)) = (e.file_type(), e.metadata()) else {
                    continue;
                };
                if kind.is_dir() {
                    if ours || !name.eq_ignore_ascii_case("materials") {
                        left.push((e.path(), if rel.is_empty() { name } else { format!("{rel}/{name}") }));
                    }
                    continue;
                }
                let m = models.entry(model_stem(&name).into()).or_default();
                m.0 += meta.len();
                if name.ends_with(".mdl") {
                    m.1 = Some(meta.modified().map(files::seconds).unwrap_or_default());
                }
            }
            for (name, (bytes, mtime)) in models {
                let Some(mtime) = mtime else { continue };
                let path = if rel.is_empty() {
                    format!("{name}.mdl")
                } else {
                    format!("{rel}/{name}.mdl")
                };
                let inner = [prefix.as_str(), "models/"]
                    .iter()
                    .find_map(|p| path.strip_prefix(p))
                    .unwrap_or(&path);
                let kind = match (ours, inner.starts_with("pm/")) {
                    (false, _) => "model",
                    (true, true) => "character",
                    (true, false) => "prop",
                };
                let folder = inner.rsplit_once('/').map_or("", |(f, _)| f).to_string();
                let title = titles[&path].as_str().unwrap_or_default().to_string();
                rows.push(Row {
                    low: format!("{path} {title}").to_lowercase(),
                    path,
                    name,
                    folder,
                    kind,
                    mtime,
                    bytes,
                    title,
                });
            }
        }
        rows.sort_by(|a, b| b.mtime.total_cmp(&a.mtime).then_with(|| a.path.cmp(&b.path)));
        *self.list.lock() = List {
            rows: Arc::new(rows),
            scanned: files::now(),
        };
    }

    /// The first call reads the folder; the next ones start a scan in the background when the list is old.
    pub fn refresh(self: &Arc<Self>) {
        if self.scanned() == 0.0 {
            let _one = self.scanning.lock();
            if self.scanned() == 0.0 {
                self.read();
            }
        } else if files::now() - self.scanned() > FRESH && !self.busy.swap(true, Ordering::SeqCst) {
            let me = self.clone();
            std::thread::spawn(move || {
                me.scan();
                me.busy.store(false, Ordering::SeqCst);
            });
        }
        if !self.counted.swap(true, Ordering::SeqCst) {
            let me = self.clone();
            std::thread::spawn(move || me.count_materials());
        }
    }

    fn count_materials(&self) {
        let (mut vmt, mut vtf, mut bytes) = (0, 0, 0);
        for f in files::walk(&self.root.path.join("materials")) {
            match files::ext(&f).as_str() {
                ".vmt" => vmt += 1,
                ".vtf" => {
                    vtf += 1;
                    bytes += files::size(&f);
                }
                _ => {}
            }
        }
        *self.materials.lock() = Some(json!({"materials": vmt, "textures": vtf, "texture_bytes": bytes}));
    }

    /// 0 before the first scan.
    pub fn scanned(&self) -> f64 {
        self.list.lock().scanned
    }
    pub fn rows(&self) -> Arc<Vec<Row>> {
        self.list.lock().rows.clone()
    }

    /// The models that match, all kinds together. `sort`: recent, name or size.
    pub fn query(&self, q: &str, folder: &str, sort: &str) -> Vec<Row> {
        let q = q.to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        let below = format!("{folder}/");
        let keep = |r: &&Row| {
            (folder.is_empty() || r.folder == folder || r.folder.starts_with(&below))
                && words.iter().all(|w| r.low.contains(w))
        };
        let mut hits: Vec<Row> = self.rows().iter().filter(keep).cloned().collect();
        match sort {
            "name" => hits.sort_by(|a, b| a.path.cmp(&b.path)),
            "size" => hits.sort_by_key(|r| std::cmp::Reverse(r.bytes)),
            _ => {}
        }
        hits
    }

    /// The first three levels of folders, with their number of models.
    pub fn categories(&self) -> Vec<Value> {
        let mut n: BTreeMap<String, usize> = BTreeMap::new();
        for r in self.rows().iter() {
            let top: Vec<&str> = r.folder.split('/').take(3).collect();
            let name = if r.folder.is_empty() {
                "racine".into()
            } else {
                top.join("/")
            };
            *n.entry(name).or_default() += 1;
        }
        n.into_iter().map(|(cat, n)| json!({"cat": cat, "n": n})).collect()
    }

    pub fn stats(&self) -> Value {
        let rows = self.rows();
        let of = |kind: &str| rows.iter().filter(|r| r.kind == kind).count();
        let mut out = json!({
            "models": rows.len(), "props": of("prop"), "characters": of("character"),
            "bytes": rows.iter().map(|r| r.bytes).sum::<u64>(), "latest": rows.first().map_or(0.0, |r| r.mtime),
            "scanned": self.scanned(), "path": self.root.path.display().to_string(), "external": self.root.external,
        });
        if let (Some(out), Some(Value::Object(m))) = (out.as_object_mut(), self.materials.lock().clone()) {
            out.extend(m);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_listed() {
        let d = tempfile::tempdir().unwrap();
        for p in [
            "a/b/c/d/x.v2.mdl",
            "a/b/c/d/x.v2.vvd",
            "a/b/c/d/x.v2.dx90.vtx",
            "y.mdl",
            "materials/z.mdl",
            "a/n.vvd",
        ] {
            files::write(&d.path().join(p), "xx").unwrap();
        }
        let i = Index::new(
            "view",
            Root {
                id: "r".into(),
                path: d.path().into(),
                label: "r".into(),
                external: true,
            },
        );
        i.refresh();
        let names: Vec<String> = i.query("", "", "name").into_iter().map(|r| r.path).collect();
        assert_eq!(names, ["a/b/c/d/x.v2.mdl", "y.mdl"]);
        let hit = i.query("X.V2", "a/b", "").remove(0);
        assert_eq!((hit.bytes, hit.kind, hit.folder.as_str()), (6, "model", "a/b/c/d"));
        assert_eq!(
            i.categories(),
            [json!({"cat": "a/b/c", "n": 1}), json!({"cat": "racine", "n": 1})]
        );
    }
}
