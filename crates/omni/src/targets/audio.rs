//! Export every sound of a game to a named folder tree.
//!
//! 1. hash:    every sound's bytes are hashed (SHA-1); identical sounds reached several ways are stored once. Bank
//!    copies of the first bytes of a streamed music (prefetch stubs: a few KB claiming minutes of audio) are skipped:
//!    the full media is exported from its own resource.
//! 2. name:    the copy keeps the best name proposed by the source (lowest priority, then shortest path); the other names
//!    are kept as aliases in the index.
//! 3. convert: in parallel; files already exported are skipped, so an interrupted export resumes where it stopped. Tags
//!    (title, album, artist, language, genre) go into the files when asked.
//! 4. index:   `index.csv` (file, sha1, codec, channels, rate, seconds, sources, aliases, title, album, genre, language)
//!    + `summary.json`.
//!
//! Formats: `auto` rewraps the game's Vorbis packets as a standard .ogg (bit-identical audio) and decodes any other codec
//! to lossless .flac; `flac` and `wav` decode everything.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{anyhow, ensure, Error, Result};
use indexmap::IndexMap;
use omni_formats::audio::{convert, wem_info, WemInfo, VORBIS};
use rayon::prelude::*;
use rayon::ThreadPoolBuilder;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::csv::{self, Row};
use crate::ir::SoundRef;
use crate::progress::Task;
use crate::sources::Source;
use crate::text::{float, round_to};
use crate::{files, logs};

pub const FORMATS: [&str; 3] = ["auto", "flac", "wav"];
/// Windows MAX_PATH: keep room for the output root.
const MAX_REL: usize = 180;
const EXTS: [&str; 3] = [".ogg", ".flac", ".wav"];
/// Written by omni 1.x.
const OLD_EXT: &str = ".mp3";
const FIELDS: [&str; 12] = [
    "file", "sha1", "codec", "channels", "rate", "seconds", "sources", "aliases", "title", "album", "genre", "language",
];

#[derive(Clone, Debug)]
pub struct SoundOptions {
    pub format: String,
    pub workers: usize,
    /// Only the paths that contain this text.
    pub matching: String,
    /// 0 = all.
    pub limit: usize,
    pub tags: bool,
    pub skip_stubs: bool,
    /// all | english | neutral | a language folder
    pub languages: String,
    /// Rewrite files already exported (new tags, new names).
    pub force: bool,
    /// Then remove the audio files of the folder the new index does not list (left by an earlier naming).
    pub clean: bool,
}

impl Default for SoundOptions {
    fn default() -> Self {
        SoundOptions {
            format: "auto".into(),
            workers: crate::settings::cpus(),
            matching: String::new(),
            limit: 0,
            tags: true,
            skip_stubs: true,
            languages: "all".into(),
            force: false,
            clean: false,
        }
    }
}

fn first(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Shorten over-long paths (component by component, then the stem with a hash tag).
fn fit(rel: &str, sha: &str) -> String {
    let mut parts: Vec<String> = rel.split('/').map(|p| first(p, 80)).collect();
    let rel = parts.join("/");
    if rel.chars().count() <= MAX_REL {
        return rel;
    }
    let stem = parts.pop().unwrap_or_default();
    let folder = parts.join("/");
    let room = MAX_REL.saturating_sub(folder.chars().count() + 10).max(16);
    parts.push(format!("{}_{}", first(&stem, room), first(sha, 8)));
    parts.join("/")
}

/// `<base><ext>`: the stem of a sound may hold dots.
fn named(base: &Path, ext: &str) -> PathBuf {
    files::with_suffix(base, ext)
}

/// Exact duration from the FLAC STREAMINFO block (sample rate 20 bits, total samples 36 bits).
fn flac_seconds(path: &Path) -> Option<f64> {
    let mut h = [0u8; 42];
    std::io::Read::read_exact(&mut std::fs::File::open(path).ok()?, &mut h).ok()?;
    if !h.starts_with(b"fLaC") {
        return None;
    }
    let rate = u32::from_be_bytes([0, h[18], h[19], h[20]]) >> 4;
    let total = u64::from(h[21] & 0x0F) << 32 | u64::from(u32::from_be_bytes([h[22], h[23], h[24], h[25]]));
    (rate > 0 && total > 0).then(|| total as f64 / f64::from(rate))
}

/// Seconds of a sound whose header says how many samples it has.
fn seconds(i: &WemInfo) -> Option<f64> {
    i.samples
        .filter(|s| *s > 0 && i.rate > 0)
        .map(|s| s as f64 / f64::from(i.rate))
}

/// A prefetch copy: Vorbis claiming more than ~4 s of audio in less than 1 kbit/s of data.
fn is_stub(i: &WemInfo, stored: usize) -> bool {
    let size = i.data_size.min(stored); // what is really there (stubs declare more)
    i.codec == VORBIS && size > 0 && seconds(i).is_some_and(|s| s > 4.0 && size as f64 * 8.0 / s < 1000.0)
}

fn tags(r: &SoundRef) -> Vec<(String, String)> {
    let names = ["title", "album", "artist", "genre", "language", "comment"];
    let mut out: Vec<(String, String)> = names
        .iter()
        .filter_map(|k| Some((k.to_string(), r.meta.get(*k).filter(|v| !v.is_empty())?.clone())))
        .collect();
    out.push(("source".into(), r.source_id.clone()));
    out.push(("encoded_by".into(), "omni".into()));
    out
}

/// One sound of the export: its content, its path and the references that lead to it (best first).
struct Planned<'a> {
    sha: String,
    rel: String,
    refs: Vec<&'a SoundRef>,
}

struct Written {
    file: PathBuf,
    info: Option<WemInfo>,
    seconds: Option<f64>,
}

fn write_one(source: &dyn Source, p: &Planned, base: &Path, o: &SoundOptions) -> Result<Written> {
    let data = source.read_sound(p.refs[0])?;
    let old = EXTS
        .iter()
        .map(|e| (e, named(base, e)))
        .find(|f| !o.force && f.1.exists());
    if let Some((ext, file)) = old {
        let info = wem_info(&data);
        let seconds = if *ext == ".flac" {
            flac_seconds(&file)
        } else {
            info.as_ref().and_then(seconds)
        };
        return Ok(Written { file, info, seconds });
    }
    let tags = if o.tags { tags(p.refs[0]) } else { Vec::new() };
    let c = convert(&data, &o.format, &tags).map_err(Error::msg)?;
    if o.force {
        // another format of the same sound written earlier
        for e in EXTS.iter().chain([&OLD_EXT]).filter(|e| **e != c.ext) {
            let _ = std::fs::remove_file(named(base, e));
        }
    }
    let file = named(base, c.ext);
    files::write(&file, &c.bytes)?;
    Ok(Written {
        file,
        seconds: seconds(&c.info),
        info: Some(c.info),
    })
}

fn row(p: &Planned, w: &Written, out: &Path) -> Row {
    let best = p.refs[0];
    let info = |f: &dyn Fn(&WemInfo) -> String| w.info.as_ref().map(f).unwrap_or_default();
    let meta = |k: &str| best.meta.get(k).cloned().unwrap_or_default();
    let sources: BTreeSet<&str> = p.refs.iter().map(|r| r.source_id.as_str()).collect();
    let mut aliases: BTreeSet<&str> = p.refs.iter().map(|r| r.path.as_str()).collect();
    aliases.remove(best.path.as_str());
    let join = |s: BTreeSet<&str>, sep: &str| s.into_iter().collect::<Vec<_>>().join(sep);
    let cells = [
        files::rel(&w.file, out),
        p.sha.clone(),
        info(&|i| format!("0x{:04X}", i.codec)),
        info(&|i| i.channels.to_string()),
        info(&|i| i.rate.to_string()),
        w.seconds.map(|s| float(round_to(s, 3))).unwrap_or_default(),
        join(sources, " "),
        join(aliases, " | "),
        meta("title"),
        meta("album"),
        meta("genre"),
        meta("language"),
    ];
    FIELDS.iter().map(|f| f.to_string()).zip(cells).collect()
}

/// Remove the audio files that the index does not list, then the folders left empty.
fn sweep(out: &Path, rows: &[Row]) -> usize {
    let listed: HashSet<&str> = rows.iter().map(|r| r["file"].as_str()).collect();
    let mut removed = 0;
    let mut folders: BTreeSet<PathBuf> = BTreeSet::new();
    for f in files::walk(out) {
        folders.extend(f.ancestors().skip(1).take_while(|d| *d != out).map(Path::to_path_buf));
        let ext = files::ext(&f);
        let audio = EXTS.iter().chain([&OLD_EXT]).any(|e| *e == ext);
        if audio && !listed.contains(files::rel(&f, out).as_str()) && std::fs::remove_file(&f).is_ok() {
            removed += 1;
        }
    }
    for d in folders.iter().rev() {
        let _ = std::fs::remove_dir(d); // only succeeds on empty folders
    }
    removed
}

/// Returns the summary, also written next to the index.
pub fn export(source: &dyn Source, refs: Vec<SoundRef>, out: &Path, o: &SoundOptions, task: &Task) -> Result<Value> {
    ensure!(
        FORMATS.contains(&o.format.as_str()),
        "format must be one of {}",
        FORMATS.join(", ")
    );
    let start = Instant::now();
    let mut refs = refs;
    let partial = !o.matching.is_empty() || o.limit > 0 || o.languages != "all";
    if !o.matching.is_empty() {
        let m = o.matching.to_lowercase();
        refs.retain(|r| r.path.to_lowercase().contains(&m));
    }
    if o.languages != "all" {
        let keep = match o.languages.as_str() {
            "english" => "english(us)",
            "neutral" => "xx",
            other => other,
        };
        refs.retain(|r| {
            r.path
                .strip_prefix("voices/")
                .is_none_or(|p| p.split('/').next() == Some(keep))
        });
    }
    std::fs::create_dir_all(out)?;
    let workers = o.workers.clamp(1, 61);
    let pool = |n: usize| ThreadPoolBuilder::new().num_threads(n).build();
    // a counter shared by the threads, told every 64 items
    let counter = |total: usize| {
        let done = AtomicU64::new(0);
        move || {
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            if n % 64 == 0 || n == total as u64 {
                (task.count)(n, total as u64);
            }
        }
    };

    // 1 - identical content -> one sound (header read with the hash: stubs are found on the way)
    let mut media: IndexMap<(&str, u64, i64), &SoundRef> = IndexMap::new();
    for r in &refs {
        media.entry((&r.file, r.offset, r.size)).or_insert(r);
    }
    (task.say)(&format!("hashing {} media...", media.len()));
    (task.stage)("Empreintes des médias", media.len() as u64);
    let tick = counter(media.len());
    // mostly waiting for the disk: more threads than cores
    let digests: Vec<Result<(String, Option<bool>)>> = pool((workers * 2).min(32))?.install(|| {
        let digest = |r: &&SoundRef| {
            task.cancel.check()?;
            let data = source.read_sound(r)?;
            tick();
            let sha = Sha1::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
            Ok((sha, wem_info(&data).map(|i| is_stub(&i, data.len()))))
        };
        media.par_values().map(digest).collect()
    });
    task.cancel.check()?;
    let mut errors: Vec<Value> = Vec::new();
    let (mut stubs, mut other) = (0, 0);
    let mut sha_of: HashMap<(&str, u64, i64), String> = HashMap::new();
    for ((k, r), d) in media.iter().zip(digests) {
        match d {
            Err(e) => errors.push(json!({"path": r.path, "sources": [r.source_id], "error": format!("{e:#}")})),
            // not audio: Wwise plugin data such as convolution impulse responses ("PLUG" blocks)
            Ok((_, None)) => other += 1,
            Ok((_, Some(true))) if o.skip_stubs => stubs += 1,
            Ok((sha, _)) => _ = sha_of.insert(*k, sha),
        }
    }
    let mut groups: IndexMap<&str, Vec<&SoundRef>> = IndexMap::new();
    for r in &refs {
        if let Some(sha) = sha_of.get(&(r.file.as_str(), r.offset, r.size)) {
            groups.entry(sha).or_default().push(r);
        }
    }
    (task.say)(&format!(
        "{} references -> {} unique sounds ({stubs} prefetch stubs, {other} non-audio media skipped)",
        refs.len(),
        groups.len()
    ));

    // 2 - best name per sound, unique (case-insensitive) output paths
    let mut groups: Vec<(&str, Vec<&SoundRef>)> = groups.into_iter().collect();
    groups.sort_by_cached_key(|(_, rs)| rs.iter().map(|r| (r.priority, r.path.clone())).min());
    let mut taken: HashSet<String> = HashSet::new();
    let mut plan: Vec<Planned> = Vec::new();
    for (sha, mut rs) in groups {
        rs.sort_by_key(|r| (r.priority, r.path.chars().count(), &r.path));
        let rel = fit(&rs[0].path, sha);
        let mut name = rel.clone();
        let mut n = 2;
        while !taken.insert(name.to_lowercase()) {
            name = format!("{rel}_{n}");
            n += 1;
        }
        plan.push(Planned {
            sha: sha.into(),
            rel: name,
            refs: rs,
        });
    }
    if o.limit > 0 {
        plan.truncate(o.limit);
    }

    // 3 - convert
    (task.say)(&format!("converting {} sounds with {workers} threads", plan.len()));
    (task.stage)("Conversion des sons", plan.len() as u64);
    let tick = counter(plan.len());
    let done: Vec<Option<Result<Written>>> = pool(workers)?.install(|| {
        let one = |p: &Planned| {
            if task.cancel.is_set() {
                return None;
            }
            let w = logs::guarded("sound", || write_one(source, p, &out.join(&p.rel), o));
            tick();
            Some(w)
        };
        plan.par_iter().map(one).collect()
    });
    let cancelled = task.cancel.is_set();
    if cancelled {
        (task.say)("export cancelled: files written so far are kept, a new export resumes from there");
    }
    let mut rows: Vec<Row> = Vec::new();
    for (p, w) in plan.iter().zip(done) {
        match w {
            Some(Ok(w)) => rows.push(row(p, &w, out)),
            Some(Err(e)) => {
                let sources: Vec<&str> = p.refs.iter().map(|r| r.source_id.as_str()).collect();
                errors.push(json!({"path": p.rel, "sources": sources, "error": format!("{e:#}")}));
            }
            None => {}
        }
    }

    // 4 - index (merged with what an earlier export of other files left, so a filtered export keeps the rest)
    let index = out.join("index.csv");
    let written = rows.len();
    let old = if partial || cancelled {
        std::fs::read_to_string(&index).unwrap_or_default()
    } else {
        String::new()
    };
    let mut merged: HashMap<String, Row> = HashMap::new();
    for r in csv::read(&old).into_iter().chain(rows) {
        if let Some(f) = r.get("file") {
            merged.insert(f.clone(), r);
        }
    }
    let mut all: Vec<Row> = merged.into_values().collect();
    all.sort_by(|a, b| a["file"].cmp(&b["file"]));
    files::write(&index, csv::write(&FIELDS, &all))?;
    let removed = if o.clean && !partial && !cancelled {
        sweep(out, &all)
    } else {
        0
    };
    if removed > 0 {
        (task.say)(&format!("{removed} files of an earlier naming removed"));
    }
    let of_type = |e: &str| all.iter().filter(|r| r["file"].ends_with(e)).count();
    let summary = json!({
        "format": o.format,
        "references": refs.len(),
        "unique": plan.len(),
        "written": written,
        "errors": errors.len(),
        "stubs_skipped": stubs,
        "non_audio": other,
        "removed": removed,
        "bytes": all.iter().map(|r| files::size(&out.join(&r["file"]))).sum::<u64>(),
        "seconds": round_to(start.elapsed().as_secs_f64(), 1),
        "engine": "rust",
        "by_type": EXTS.iter().map(|e| (e.to_string(), json!(of_type(e)))).collect::<serde_json::Map<_, _>>(),
        "cancelled": cancelled,
    });
    files::write_json(&out.join("summary.json"), &summary)?;
    let report = out.join("errors.json");
    if errors.is_empty() {
        files::remove_file(&report)?;
    } else {
        files::write_json(&report, &errors)?;
    }
    Ok(summary)
}

/// One sound as a file a browser plays: the game's Vorbis as is, anything else decoded to WAV.
pub fn playable(source: &dyn Source, r: &SoundRef) -> Result<(Vec<u8>, &'static str)> {
    let data = source.read_sound(r)?;
    let info = wem_info(&data).ok_or_else(|| anyhow!("ce média n’est pas un son"))?;
    if info.codec == VORBIS {
        let c = convert(&data, "auto", &[]).map_err(Error::msg)?;
        if c.ext == ".ogg" {
            return Ok((c.bytes, "audio/ogg"));
        }
    }
    Ok((convert(&data, "wav", &[]).map_err(Error::msg)?.bytes, "audio/wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_keep_a_hash() {
        assert_eq!(fit("events/door", "0123456789"), "events/door");
        let long = format!("{}/{}/{}", "a".repeat(100), "b".repeat(100), "c".repeat(100));
        let f = fit(&long, "0123456789ab");
        assert!(f.chars().count() <= 190 && f.ends_with("_01234567"), "{f}");
        assert!(f.starts_with(&"a".repeat(80)) && f.contains(&format!("/{}/", "b".repeat(80))));
    }

    #[test]
    fn stubs_claim_more_than_they_hold() {
        let i = WemInfo {
            codec: VORBIS,
            rate: 48000,
            samples: Some(48000 * 60),
            data_size: 1_000_000,
            ..Default::default()
        };
        assert!(is_stub(&i, 5000));
        assert!(!is_stub(&i, 1_000_000));
    }
}
