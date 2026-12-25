//! Glacier resources, from the game's packages (read in place, no extraction) or from an extracted tree
//! `Assets/Sorted/chunkN/<TYPE>/<HASH>.<TYPE>(.meta)`: the parsers and builders see no difference.
//!
//! Listing a type folder of an extracted tree (230 000 dialogue files...) takes seconds on the first launch: each
//! listing is cached in `cache/archive/<TYPE>.json` and reused while the folders' modification times are unchanged
//! (adding or removing a file updates them).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use omni_formats::rpkg_store::Store;
use omni_formats::{scan, texture};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::{files, text};

/// The resources of one type: hash -> chunk number (extracted tree) or size in bytes (packages).
pub type Index = IndexMap<u64, u32>;
/// (hash, flag) of each resource another one refers to, in the order of the file.
pub type Refs = Vec<(u64, u8)>;

enum Place {
    Tree {
        root: PathBuf,
        chunks: Vec<String>,
        cache: PathBuf,
    },
    Packages {
        store: Arc<Store>,
        files: Vec<PathBuf>,
    },
}

pub struct Archive {
    place: Place,
    index: Mutex<HashMap<String, Arc<Index>>>,
    /// Makes the TEXT of another game readable by the decoders of 007 (HITMAN 3 differs only by its header).
    text_hook: Option<fn(Vec<u8>) -> Vec<u8>>,
}

/// Opening a file costs milliseconds under a real-time antivirus: many threads, whatever the number of cores.
fn io() -> &'static rayon::ThreadPool {
    static P: OnceLock<rayon::ThreadPool> = OnceLock::new();
    P.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(32)
            .thread_name(|i| format!("io-{i}"))
            .build()
            .expect("threads can be created")
    })
}

impl Archive {
    /// An extracted tree.
    pub fn tree(root: &Path, cache: &Path) -> Archive {
        let mut chunks: Vec<String> = files::children(root)
            .into_iter()
            .filter(|p| p.is_dir())
            .map(|p| files::file_name(&p))
            .collect();
        // chunk2 before chunk10: a resource present in several chunks comes from the lowest-numbered one
        chunks.sort_by_key(|n| {
            let d: String = n.chars().filter(char::is_ascii_digit).collect();
            (d.parse().unwrap_or(1u32 << 30), n.clone())
        });
        Archive::new(
            Place::Tree {
                root: root.into(),
                chunks,
                cache: cache.join("archive"),
            },
            None,
        )
    }

    /// The packages of a game (base chunks and patches).
    pub fn packages(files: &[PathBuf], text_hook: Option<fn(Vec<u8>) -> Vec<u8>>) -> Result<Archive> {
        let store = Arc::new(Store::open(files).map_err(|e| anyhow!(e))?);
        let files = files.to_vec();
        Ok(Archive::new(Place::Packages { store, files }, text_hook))
    }

    fn new(place: Place, text_hook: Option<fn(Vec<u8>) -> Vec<u8>>) -> Archive {
        Archive {
            place,
            index: Mutex::default(),
            text_hook,
        }
    }

    /// No package and nothing extracted.
    pub fn is_empty(&self) -> bool {
        matches!(&self.place, Place::Tree { chunks, .. } if chunks.is_empty())
    }

    pub fn store(&self) -> Option<Arc<Store>> {
        match &self.place {
            Place::Packages { store, .. } => Some(store.clone()),
            Place::Tree { .. } => None,
        }
    }

    /// Folder of the packages or of the tree.
    pub fn root(&self) -> String {
        match &self.place {
            Place::Tree { root, .. } => root.display().to_string(),
            Place::Packages { files, .. } => files
                .first()
                .and_then(|p| p.parent())
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        }
    }

    /// Changes when the resources of a type may have changed.
    pub fn signature(&self, kind: &str) -> Value {
        match &self.place {
            Place::Tree { root, chunks, .. } => chunks
                .iter()
                .map(|c| (c, root.join(c).join(kind)))
                .filter(|(_, d)| d.is_dir())
                .map(|(c, d)| json!([c, files::mtime_ns(&d)]))
                .collect(),
            Place::Packages { files, .. } => files::signature(files),
        }
    }

    pub fn index(&self, kind: &str) -> Arc<Index> {
        if let Some(i) = self.index.lock().get(kind) {
            return i.clone();
        }
        let i = Arc::new(match &self.place {
            Place::Tree { root, chunks, cache } => self.listing(root, chunks, cache, kind),
            Place::Packages { store, .. } => {
                let mut all = store.of_type(kind);
                all.sort_unstable(); // the same order on every run
                all.into_iter()
                    .filter_map(|h| Some((h, store.entry(h)?.data_size)))
                    .collect()
            }
        });
        self.index.lock().entry(kind.into()).or_insert(i).clone()
    }

    fn listing(&self, root: &Path, chunks: &[String], cache: &Path, kind: &str) -> Index {
        let file = cache.join(format!("{kind}.json"));
        let (sig, at) = (self.signature(kind), root.display().to_string());
        let hash = |n: &str| u64::from_str_radix(n, 16).ok();
        if let Some(d) = files::read_json(&file) {
            if d["sig"] == sig && d["root"] == at.as_str() {
                let mut out = Index::new();
                for (c, chunk) in chunks.iter().enumerate() {
                    for h in d["items"][chunk].as_array().into_iter().flatten() {
                        if let Some(h) = h.as_str().and_then(hash) {
                            out.entry(h).or_insert(c as u32);
                        }
                    }
                }
                return out;
            }
        }
        let mut out = Index::new();
        let mut items = Map::new();
        for (c, chunk) in chunks.iter().enumerate() {
            let Ok(rd) = std::fs::read_dir(root.join(chunk).join(kind)) else {
                continue;
            };
            let mut names: Vec<String> = rd
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter_map(|n| Some(n.strip_suffix(&format!(".{kind}"))?.to_string()))
                .filter(|n| n.len() == 16)
                .collect();
            names.sort_unstable();
            names.retain(|n| match hash(n) {
                Some(h) if !out.contains_key(&h) => {
                    out.insert(h, c as u32);
                    true
                }
                _ => false,
            });
            items.insert(chunk.clone(), names.into());
        }
        let text = json!({"root": at, "sig": sig, "items": items}).to_string();
        if let Err(e) = files::write(&file, text) {
            log::debug!("{}: {e}", file.display());
        }
        out
    }

    pub fn has(&self, kind: &str, h: u64) -> bool {
        self.index(kind).contains_key(&h)
    }

    /// Where the resource is, as stored in lists: a file path, or `rpkg:<hash>.<type>`.
    pub fn file(&self, kind: &str, h: u64) -> Option<String> {
        let at = *self.index(kind).get(&h)?;
        Some(match &self.place {
            Place::Tree { root, chunks, .. } => root
                .join(&chunks[at as usize])
                .join(kind)
                .join(format!("{h:016X}.{kind}"))
                .display()
                .to_string(),
            Place::Packages { .. } => format!("rpkg:{h:016X}.{kind}"),
        })
    }

    pub fn size(&self, kind: &str, h: u64) -> u64 {
        match &self.place {
            Place::Tree { .. } => self.file(kind, h).map_or(0, |f| files::size(Path::new(&f))),
            Place::Packages { .. } => self.index(kind).get(&h).copied().unwrap_or(0) as u64,
        }
    }

    pub fn read(&self, kind: &str, h: u64) -> Result<Vec<u8>> {
        let f = self
            .file(kind, h)
            .ok_or_else(|| anyhow!("{kind} {} not found", text::key(h)))?;
        let data = match &self.place {
            Place::Tree { .. } => std::fs::read(f)?,
            Place::Packages { store, .. } => store.read(h).map_err(|e| anyhow!(e))?,
        };
        Ok(match self.text_hook {
            Some(hook) if kind == "TEXT" => hook(data),
            _ => data,
        })
    }

    /// References of a resource, `None` when they cannot be read.
    pub fn refs(&self, kind: &str, h: u64) -> Option<Refs> {
        match &self.place {
            Place::Tree { .. } => {
                let f = self.file(kind, h)?;
                scan::meta_refs_flags(&std::fs::read(f + ".meta").ok()?)
            }
            Place::Packages { store, .. } => store.entry(h).map(|e| e.refs.clone()),
        }
    }

    /// The first resource of type `to` that `h` refers to.
    pub fn first_ref(&self, kind: &str, h: u64, to: &str) -> Option<u64> {
        let refs = self.refs(kind, h)?;
        let idx = self.index(to);
        refs.into_iter().map(|r| r.0).find(|r| idx.contains_key(r))
    }

    /// `f` on every resource of a list, by many threads, in the order of the list.
    pub fn map<T: Send>(&self, hashes: &[u64], f: impl Fn(u64) -> T + Sync + Send) -> Vec<T> {
        let run = || hashes.par_iter().map(|h| f(*h)).collect();
        match &self.place {
            Place::Tree { .. } => io().install(run),
            // decompression keeps the processor busy: one thread per core
            Place::Packages { .. } => run(),
        }
    }

    pub fn read_many(&self, kind: &str, hashes: &[u64]) -> Vec<Option<Vec<u8>>> {
        self.map(hashes, |h| self.read(kind, h).ok())
    }

    pub fn refs_many(&self, kind: &str, hashes: &[u64]) -> Vec<Option<Refs>> {
        self.map(hashes, |h| self.refs(kind, h))
    }

    /// Original Wwise name of each .wem (empty when it has none).
    pub fn labels(&self, kind: &str, hashes: &[u64]) -> Vec<String> {
        self.map(hashes, |h| match &self.place {
            Place::Tree { .. } => self
                .file(kind, h)
                .map(|f| scan::wem_label(Path::new(&f), 0, -1))
                .unwrap_or_default(),
            Place::Packages { .. } => self.read(kind, h).map(|d| scan::wem_label_of(&d)).unwrap_or_default(),
        })
    }

    /// (width, height, format, mips) of a texture; the format is "?" when its header is not one omni knows.
    pub fn texture_header(&self, h: u64) -> (u32, u32, String, u32) {
        let head = match &self.place {
            Place::Tree { .. } => self.file("TEXT", h).and_then(|f| {
                let mut b = vec![0u8; 0x98];
                let mut f = std::fs::File::open(f).ok()?;
                std::io::Read::read_exact(&mut f, &mut b).ok()?;
                Some(b)
            }),
            Place::Packages { .. } => self.read("TEXT", h).ok(),
        };
        match head.and_then(|d| texture::parse_header(&d).ok()) {
            Some(hd) => (hd.width, hd.height, format_name(hd.fmt), hd.mips),
            None => (0, 0, "?".into(), 0),
        }
    }
}

pub fn format_name(fmt: u16) -> String {
    texture::format_name(fmt)
        .map(String::from)
        .unwrap_or_else(|| format!("0x{fmt:02X}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_is_listed_once() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Sorted");
        for f in [
            "chunk10/PRIM/0000000000000001.PRIM",
            "chunk2/PRIM/0000000000000001.PRIM",
            "chunk2/PRIM/x.PRIM",
        ] {
            files::write(&root.join(f), f).unwrap();
        }
        let a = Archive::tree(&root, d.path());
        assert_eq!(a.read("PRIM", 1).unwrap(), b"chunk2/PRIM/0000000000000001.PRIM");
        assert_eq!(a.index("PRIM").len(), 1);
        assert!(!a.has("TEXT", 1) && a.refs("PRIM", 1).is_none());
        // the listing comes back from its cache
        let b = Archive::tree(&root, d.path());
        assert!(d.path().join("archive/PRIM.json").exists() && b.has("PRIM", 1));
    }
}
