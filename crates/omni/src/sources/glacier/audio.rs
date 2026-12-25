//! Every sound of a Glacier 2 game, with readable paths and tags.
//!
//! Where the audio lives:
//!
//! * WWES  streamed Wwise media, one .wem per resource (dialogue lines).
//! * WWEM  memory-resident Wwise media (sound effects, music, ambiences), one .wem per resource.
//! * WWEV  Wwise events: name, media embedded in the event, then references to WWEM (+ an optional prefetch copy of their
//!   first bytes, skipped: the full WWEM is exported).
//! * WBNK  sound banks: the Wwise hierarchy (HIRC) and sometimes embedded media (DIDX index + DATA).
//! * WSGB / WSWB  state / switch groups (their names and the names of their values).
//!
//! How names are found, best first (the export keeps the best one, the others go to the index as aliases):
//!
//! * 0  the resource's own game path from the hash list (`sound/originals/voices/english(us)/...`).
//! * 1  the dialogue (DLGE) that plays a line: `voices/<language>/<conversation>/<Wwise label>`. A DLGE references each line
//!   once per language slot; the slot is the low bits of the reference flags (1 = english(us), confirmed by the hash list;
//!   0 = the neutral "xx" track of Glacier, a separate recording).
//! * 2  the event (WWEV) that plays a media: `events/<event prefix>/<event name>/<Wwise label or media id>`.
//! * 3  media embedded in a bank: the bank hierarchy says which events reach it (event ids are FNV-1 hashes of the WWEV
//!   names) and which switch/state values select it on the way (FNV-1 of the WSGB/WSWB names):
//!   `events/<prefix>/<event>/<state>/.../<label or id>`. Bank names are recovered the same way (the bank id in its header is
//!   the FNV-1 of its name). Media no event reaches: `banks/<bank name>/<label or id>`.
//! * 9  nothing references it: `_unnamed/<type>/<hash>`.
//!
//! The Wwise label is the original file name stored in the media itself (RIFF LIST/labl).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use omni_formats::{scan, wwise};
use serde_json::{Map, Value};

use super::bytes::u32_at;
use super::Glacier;
use crate::files;
use crate::ir::{SoundMeta, SoundRef};
use crate::memo::{Pack, Unpack};
use crate::progress::Say;
use crate::sources::Source;
use crate::text::{key, latin1, rx};

rx!(rx_illegal, r#"[<>:"|?*\x00-\x1f]"#);
rx!(rx_brackets, r"^\[|\]\.[a-z_]+$");
rx!(rx_scheme, r"^[a-z]+:/");
rx!(rx_audio, r"\.(wav|wem|ogg)$");
rx!(rx_conversation, r"/conversations/(.+?)\.sweetdialog");
rx!(rx_speaker, r"^[a-z]+\d*[a-z]*\d+$");
rx!(rx_letter, "[a-z]");

fn clean(s: &str) -> String {
    let s = rx_illegal().replace_all(s, "_");
    let s = s.trim_matches([' ', '.']);
    if s.is_empty() { "_" } else { s }.into()
}

fn joined(parts: &[&str]) -> String {
    let all: Vec<String> = parts.iter().filter(|x| !x.is_empty()).map(|x| clean(x)).collect();
    all.join("/")
}

fn before<'a>(s: &'a str, cut: &str) -> &'a str {
    s.split(cut).next().unwrap_or(s)
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `[assembly:/_knt/sound/originals/voices/english(us)/a/b.wav].wes` -> `voices/english(us)/a/b`.
fn game_path(name: &str) -> String {
    let p = rx_brackets().replace_all(before(name, "]("), "");
    let p = rx_scheme().replace(&p, "");
    let p = ["_knt/sound/originals/", "_knt/sound/", "_pro/sound/"]
        .iter()
        .find_map(|x| p.strip_prefix(x))
        .unwrap_or(&p);
    let p = rx_audio().replace(before(p, "?"), "");
    joined(&p.split('/').collect::<Vec<_>>())
}

/// Dialogue event name -> conversation folder (`ai_dialog/mercmrm04`).
fn conversation(name: &str) -> String {
    let Some(m) = rx_conversation().captures(before(name, "](")) else {
        return String::new();
    };
    let parts: Vec<&str> = m.get(1).map_or("", |m| m.as_str()).split('/').collect();
    joined(&parts[..parts.len() - 1])
}

/// `vox_cc_light_elbowdown_lh_civukf08_civukf08_003` -> `civukf08` (line names end with speaker[_speaker]_NNN).
fn speaker(label: &str) -> String {
    let low = label.to_lowercase();
    let t: Vec<&str> = low.split('_').collect();
    let number = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
    match t.as_slice() {
        [_, .., who, n] if number(n) && rx_speaker().is_match(who) => who.to_string(),
        _ => "_misc".into(),
    }
}

#[derive(Default, Debug, PartialEq)]
struct Event {
    name: String,
    /// (media id, offset, size) of the media embedded in the event
    embedded: Vec<(u32, usize, usize)>,
    /// (index in the references, media id)
    media: Vec<(usize, u32)>,
}

fn parse_event(d: &[u8]) -> anyhow::Result<Event> {
    let word = |o: usize| u32_at(d, o);
    let n = word(0)? as usize;
    let text = d.get(4..4 + n).unwrap_or(d.get(4..).unwrap_or(&[]));
    let mut e = Event {
        name: latin1(text.split(|c| *c == 0).next().unwrap_or(&[])),
        ..Default::default()
    };
    let mut o = 4 + n + 1 + 4 + 4; // u8, f32 max attenuation, u32
    let count = word(o)?;
    o += 4;
    for _ in 0..count {
        let (id, size) = (word(o)?, word(o + 8)? as usize);
        e.embedded.push((id, o + 12, size));
        o += 12 + size;
    }
    let count = word(o)?;
    o += 4;
    for _ in 0..count {
        e.media.push((word(o)? as usize, word(o + 4)?));
        o += 16 + word(o + 12)? as usize; // the prefetched first bytes of the referenced media are skipped
    }
    Ok(e)
}

/// (media id, offset, size) of the media embedded in a bank (DIDX + DATA).
fn bank_media(d: &[u8]) -> Vec<(u32, usize, usize)> {
    let word = |o: usize| u32_at(d, o).unwrap_or(0);
    let (mut index, mut data) = (Vec::new(), None);
    let mut o = d.windows(4).position(|w| w == b"BKHD").unwrap_or(d.len());
    while o + 8 <= d.len() {
        let size = word(o + 4) as usize;
        match &d[o..o + 4] {
            b"DIDX" => {
                let n = (size / 12).min(d.len() / 12);
                let at = |k: usize| o + 8 + 12 * k;
                index = (0..n)
                    .map(|k| (word(at(k)), word(at(k) + 4) as usize, word(at(k) + 8) as usize))
                    .collect();
            }
            b"DATA" => data = Some(o + 8),
            _ => {}
        }
        o += 8 + size;
    }
    match data {
        Some(data) => index.into_iter().map(|(id, off, n)| (id, data + off, n)).collect(),
        None => Vec::new(),
    }
}

/// Wwise short id of a name (FNV-1 32 bits of the lower-cased name).
fn fnv1(name: &str) -> u32 {
    let step = |h: u32, c: u8| h.wrapping_mul(16_777_619) ^ c as u32;
    name.to_lowercase().bytes().fold(2_166_136_261, step)
}

fn label_of(d: &[u8], at: usize, size: usize) -> String {
    let end = at.saturating_add(size).min(d.len());
    scan::wem_label_of(d.get(at..end).unwrap_or(&[]))
}

/// FNV-1 id -> name of every switch/state group and value.
fn wwise_names(src: &Glacier) -> HashMap<u32, String> {
    static R: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let r = R.get_or_init(|| regex::bytes::Regex::new(r"(?-u)[A-Za-z][A-Za-z0-9_\- ]{2,63}").expect("valid pattern"));
    let mut out = HashMap::new();
    for kind in ["WSGB", "WSWB", "WSGT", "WSWT"] {
        let all: Vec<u64> = src.archive.index(kind).keys().copied().collect();
        for d in src.archive.read_many(kind, &all).into_iter().flatten() {
            for m in r.find_iter(&d) {
                let s = latin1(m.as_bytes());
                out.entry(fnv1(&s)).or_insert(s);
            }
        }
    }
    out
}

const PREFIXES: [&str; 22] = [
    "", "cin_", "sm_", "env_", "mx_", "veh_", "veh_npc_", "amb_", "vo_", "ui_", "sfx_", "fol_", "wpn_", "fa_", "gad_",
    "npc_", "char_", "mix_", "dlg_", "music_", "level_", "global_",
];

/// Bank -> its name: game path when the hash list has it, else the name whose FNV-1 is the bank id, searched among words
/// of event names and mission names, with the usual prefixes. Kept in `cache` once found.
fn bank_names(src: &Glacier, ids: &[(u64, u32)], events: &[String], cache: &Path) -> HashMap<u64, String> {
    let mut known: Map<String, Value> = match files::read_json(cache) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let mut out = HashMap::new();
    let mut want: HashMap<u32, u64> = HashMap::new();
    for (h, id) in ids {
        let n = src.names.name(*h);
        if !n.is_empty() {
            out.insert(*h, last(&game_path(&n)).replace(".wwisesoundbank", ""));
        } else if let Some(n) = known.get(&id.to_string()).and_then(Value::as_str) {
            out.insert(*h, n.into());
        } else {
            want.insert(*id, *h);
        }
    }
    if want.is_empty() {
        return out;
    }
    let mut words: BTreeSet<String> = src.characters().values().map(|c| c.mission.clone()).collect();
    for e in events {
        let low = e.to_lowercase();
        words.extend(low.split('_').map(String::from));
        words.extend(low.match_indices('_').map(|(i, _)| low[..i].to_string()));
        words.insert(low);
    }
    for w in words.iter().filter(|w| rx_letter().is_match(w)) {
        for p in PREFIXES {
            let name = format!("{p}{w}");
            let id = fnv1(&name);
            if let Some(h) = want.get(&id).filter(|h| !out.contains_key(*h)) {
                out.insert(*h, name.clone());
                known.insert(id.to_string(), name.into());
            }
        }
    }
    if let Err(e) = files::write_json(cache, &Value::Object(known)) {
        log::debug!("{}: {e}", cache.display());
    }
    out
}

fn meta<const N: usize>(tags: [(&str, &str); N]) -> SoundMeta {
    tags.map(|(k, v)| (k.to_string(), v.to_string())).into_iter().collect()
}

fn or<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() {
        b
    } else {
        a
    }
}

/// `events/<prefix>/<event>`
fn event_folder(event: &str) -> String {
    let group = match event.split_once('_') {
        Some((g, _)) => clean(&g.to_lowercase()),
        None => "misc".into(),
    };
    format!("events/{group}/{}", clean(event))
}

pub fn list(src: &Glacier, say: Say) -> Vec<SoundRef> {
    let (a, names) = (&src.archive, &src.names);
    let keys = |kind: &str| -> Vec<u64> { a.index(kind).keys().copied().collect() };
    let (wes, wem) = (keys("WWES"), keys("WWEM"));
    let (dlge, wwev, wbnk) = (keys("DLGE"), keys("WWEV"), keys("WBNK"));
    let (has_wes, has_wem) = (a.index("WWES"), a.index("WWEM"));
    for list in [&wes, &dlge, &wwev, &wbnk] {
        names.prefetch(list);
    }
    let whole = |path: String, kind: &str, h: u64, priority: i32, meta: SoundMeta| SoundRef {
        path,
        file: a.file(kind, h).unwrap_or_default(),
        offset: 0,
        size: -1,
        source_id: format!("{kind}:{}", key(h)),
        priority,
        meta,
    };
    let mut refs: Vec<SoundRef> = Vec::new();
    // original names stored in every standalone media (chunk headers only)
    let mut labels: HashMap<u64, String> = HashMap::new();
    labels.extend(wes.iter().copied().zip(a.labels("WWES", &wes)));
    labels.extend(wem.iter().copied().zip(a.labels("WWEM", &wem)));
    let label = |h: u64| labels.get(&h).map_or("", String::as_str);
    say(&format!("labels read: {}", labels.len()));

    // 0 - own game path
    for h in &wes {
        let n = names.name(*h);
        if n.is_empty() {
            continue;
        }
        let path = game_path(&n);
        let lang = path
            .strip_prefix("voices/")
            .and_then(|r| r.split_once('/'))
            .map_or("", |(l, _)| l);
        let tags = meta([
            ("title", or(label(*h), last(&path))),
            ("genre", if lang.is_empty() { "" } else { "dialogue" }),
            ("language", lang),
            ("album", path.rsplit_once('/').map_or(path.as_str(), |p| p.0)),
        ]);
        refs.push(whole(path.clone(), "WWES", *h, 0, tags));
    }

    // 1 - dialogue lines
    for (h, lines) in dlge.iter().zip(a.refs_many("DLGE", &dlge)) {
        let conv = conversation(&names.name(*h));
        for (r, flag) in lines.unwrap_or_default() {
            if !has_wes.contains_key(&r) {
                continue;
            }
            let lang = match flag & 0x7F {
                0 => "xx".to_string(),
                1 => "english(us)".into(),
                n => format!("lang{n}"),
            };
            let hash = key(r);
            let stem = or(label(r), &hash);
            let who = speaker(stem);
            let folder = if conv.is_empty() {
                format!("_by_speaker/{who}")
            } else {
                conv.clone()
            };
            let tags = meta([
                ("title", stem),
                ("album", &conv),
                ("artist", if who == "_misc" { "" } else { &who }),
                ("language", &lang),
                ("genre", "dialogue"),
            ]);
            refs.push(whole(
                format!("voices/{lang}/{folder}/{}", clean(stem)),
                "WWES",
                r,
                1,
                tags,
            ));
        }
    }
    say(&format!("dialogues scanned: {} refs", refs.len()));

    // event names first (their FNV-1 ids are what the bank hierarchy references)
    let mut events: Vec<(u64, Event, Vec<(u64, u8)>, Vec<String>)> = Vec::new();
    let read = a.map(&wwev, |h| {
        let d = a.read("WWEV", h).ok()?;
        let mut e = parse_event(&d).ok()?;
        if e.name.is_empty() {
            e.name = names.name(h);
        }
        if e.name.is_empty() {
            e.name = key(h);
        }
        let labels = e.embedded.iter().map(|m| label_of(&d, m.1, m.2)).collect();
        Some((h, e, a.refs("WWEV", h).unwrap_or_default(), labels))
    });
    events.extend(read.into_iter().flatten());
    let event_names: Vec<String> = events.iter().map(|e| e.1.name.clone()).collect();
    let by_id: HashMap<u32, &String> = event_names.iter().map(|e| (fnv1(e), e)).collect();
    // Wwise hierarchy of the banks: which events (and switch/state values) reach each media id
    let banks: Vec<(u64, Vec<u8>)> = wbnk
        .iter()
        .zip(a.read_many("WBNK", &wbnk))
        .filter_map(|(h, d)| Some((*h, d?)))
        .collect();
    let switch = wwise_names(src);
    let (ids, parsed): (Vec<(u64, u32)>, Vec<wwise::Bank>) = banks
        .iter()
        .filter_map(|(h, d)| wwise::parse_bank(d).map(|b| ((*h, b.bank_id), b)))
        .unzip();
    let links = wwise::link(&parsed, &switch.keys().copied().collect());
    say(&format!(
        "bank hierarchy: {} events, {} media reached",
        links.events,
        links.media.len()
    ));
    let reached = |media: u32| links.media.get(&media).into_iter().flatten();
    let states =
        |path: &[u32]| -> Vec<String> { path.iter().filter_map(|k| switch.get(k)).map(|s| clean(s)).collect() };
    let join = |base: String, states: &[String], stem: &str| {
        let mut p = vec![base];
        p.extend(states.iter().cloned());
        p.push(clean(stem));
        p.join("/")
    };

    // 2 - events: embedded media + referenced WWEM (music under switches gets its state path)
    for (h, e, erefs, elabels) in &events {
        let base = event_folder(&e.name);
        let file = a.file("WWEV", *h).unwrap_or_default();
        let mut media: Vec<(String, u32, SoundRef)> = Vec::new();
        for (i, ((id, at, size), lab)) in e.embedded.iter().zip(elabels).enumerate() {
            let r = SoundRef {
                file: file.clone(),
                offset: *at as u64,
                size: *size as i64,
                source_id: format!("WWEV:{}#{i}", key(*h)),
                ..Default::default()
            };
            media.push((lab.clone(), *id, r));
        }
        for (i, id) in &e.media {
            if let Some((r, _)) = erefs.get(*i).filter(|r| has_wem.contains_key(&r.0)) {
                media.push((
                    label(*r).into(),
                    *id,
                    whole(String::new(), "WWEM", *r, 2, SoundMeta::new()),
                ));
            }
        }
        // unlabelled media take the event's name (numbered when the event plays several)
        let n = media.len();
        let event_id = fnv1(&e.name);
        for (k, (lab, id, r)) in media.into_iter().enumerate() {
            let on = reached(id)
                .find(|l| l.0 == event_id)
                .map(|l| states(&l.1))
                .unwrap_or_default();
            let stem = match (lab.is_empty(), on.is_empty()) {
                (false, _) => lab.clone(),
                (_, false) => format!("{id:08x}"),
                _ if n == 1 => e.name.clone(),
                _ => format!("{}_{:03}", e.name, k + 1),
            };
            let full = [std::slice::from_ref(&e.name), &on].concat().join(" ");
            refs.push(SoundRef {
                path: join(base.clone(), &on, &stem),
                priority: 2,
                meta: meta([("title", or(&lab, &full)), ("album", &e.name), ("genre", "event")]),
                ..r
            });
        }
    }
    say(&format!("events scanned: {} refs", refs.len()));

    // 3 - banks: embedded media, named through the Wwise hierarchy
    let cache = src.config.cache().join(format!("wwise_banks_{}.json", src.id));
    let bnames = if ids.is_empty() {
        HashMap::new()
    } else {
        bank_names(src, &ids, &event_names, &cache)
    };
    for (h, d) in &banks {
        let own = game_path(&names.name(*h));
        let hash = key(*h);
        let bank = clean(match bnames.get(h) {
            Some(n) if !n.is_empty() => n,
            _ => or(last(&own), &hash),
        });
        let file = a.file("WBNK", *h).unwrap_or_default();
        for (i, (id, at, size)) in bank_media(d).into_iter().enumerate() {
            let lab = label_of(d, at, size);
            let media_id = format!("{id:08x}");
            let stem = or(&lab, &media_id);
            let r = SoundRef {
                file: file.clone(),
                offset: at as u64,
                size: size as i64,
                source_id: format!("WBNK:{hash}#{i}"),
                ..Default::default()
            };
            let hit = reached(id).find_map(|l| Some((*by_id.get(&l.0)?, &l.1)));
            refs.push(match hit {
                Some((event, path)) => {
                    let on = states(path);
                    let full = format!("{event} {}", on.join(" "));
                    SoundRef {
                        path: join(event_folder(event), &on, stem),
                        priority: 3,
                        meta: meta([
                            ("title", or(&lab, full.trim())),
                            ("album", event),
                            ("genre", "event"),
                            ("comment", &format!("bank {bank}")),
                        ]),
                        ..r
                    }
                }
                None => SoundRef {
                    path: format!("banks/{bank}/{}", clean(stem)),
                    priority: 4,
                    meta: meta([("title", stem), ("album", &bank), ("genre", "bank")]),
                    ..r
                },
            });
        }
    }

    // 9 - anything not reached
    let seen: HashSet<String> = refs.iter().filter(|r| r.size < 0).map(|r| r.file.clone()).collect();
    for (kind, all) in [("WWES", &wes), ("WWEM", &wem)] {
        for h in all {
            if a.file(kind, *h).is_some_and(|f| !seen.contains(&f)) {
                let hash = key(*h);
                let stem = or(label(*h), &hash);
                let path = format!("_unnamed/{}/{}", kind.to_lowercase(), clean(stem));
                refs.push(whole(path, kind, *h, 9, meta([("title", stem)])));
            }
        }
    }
    say(&format!("total refs: {}", refs.len()));
    refs
}

const CACHE_VERSION: u32 = 1;

/// The list (a minute to build: every media header is read) as kept on disk until the audio resources change.
pub fn save(file: &Path, sig: &str, refs: &[SoundRef]) {
    let mut p = Pack::default();
    p.u32(CACHE_VERSION).text(sig).u32(refs.len() as u32);
    for r in refs {
        p.text(&r.path)
            .text(&r.file)
            .i64(r.offset as i64)
            .i64(r.size)
            .text(&r.source_id);
        p.i64(r.priority as i64).u32(r.meta.len() as u32);
        for (k, v) in &r.meta {
            p.text(k).text(v);
        }
    }
    if let Err(e) = files::write(file, p.0) {
        log::debug!("{}: {e}", file.display());
    }
}

pub fn load(file: &Path, sig: &str) -> Option<Vec<SoundRef>> {
    let d = std::fs::read(file).ok()?;
    let mut u = Unpack(&d);
    if u.u32()? != CACHE_VERSION || u.text()? != sig {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..u.u32()? {
        let mut r = SoundRef {
            path: u.text()?,
            file: u.text()?,
            offset: u.i64()? as u64,
            size: u.i64()?,
            source_id: u.text()?,
            priority: u.i64()? as i32,
            ..Default::default()
        };
        for _ in 0..u.u32()? {
            r.meta.insert(u.text()?, u.text()?);
        }
        out.push(r);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_come_from_the_game() {
        let n = "[assembly:/_knt/sound/originals/voices/english(us)/a/b.wav].wes";
        assert_eq!(game_path(n), "voices/english(us)/a/b");
        assert_eq!(
            game_path("[assembly:/_knt/sound/banks/cin_ivy.wwisesoundbank].pc_wbnk"),
            "banks/cin_ivy.wwisesoundbank"
        );
        let d = "[assembly:/_knt/conversations/ai_dialog/mercmrm04/line_01.sweetdialog](x).pc_dlge";
        assert_eq!(conversation(d), "ai_dialog/mercmrm04");
        assert_eq!(conversation("[assembly:/x/conversations/a.sweetdialog].pc"), "");
        assert_eq!(clean(" a:b?. "), "a_b_");
        assert_eq!(clean(".."), "_");
    }

    #[test]
    fn speakers_and_ids() {
        assert_eq!(speaker("vox_cc_light_elbowdown_lh_civukf08_civukf08_003"), "civukf08");
        assert_eq!(speaker("door_open_1"), "_misc");
        assert_eq!(fnv1("Play_Music"), fnv1("play_music"));
        assert_eq!(fnv1(""), 2_166_136_261);
    }

    fn words(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn events_list_their_media() {
        let mut d = [words(&[5]), b"Play\0".to_vec(), vec![0], words(&[0, 0])].concat();
        d.extend([words(&[1, 77, 77, 3]), b"abc".to_vec()].concat());
        d.extend([words(&[2, 0, 88, 88, 2]), b"zz".to_vec(), words(&[1, 99, 99, 0])].concat());
        let e = parse_event(&d).unwrap();
        assert_eq!(
            (e.name.as_str(), e.media.as_slice()),
            ("Play", [(0, 88), (1, 99)].as_slice())
        );
        let (id, at, n) = e.embedded[0];
        assert_eq!((id, &d[at..at + n]), (77, b"abc".as_slice()));
        assert!(parse_event(&d[..d.len() - 1]).is_err());
    }

    #[test]
    fn media_of_a_bank() {
        let d = [
            b"xxBKHD".to_vec(),
            words(&[4, 9]),
            b"DIDX".to_vec(),
            words(&[12, 7, 1, 2]),
            b"DATA".to_vec(),
            words(&[4]),
            b"abcd".to_vec(),
        ]
        .concat();
        let m = bank_media(&d);
        assert_eq!((m.len(), m[0].0, &d[m[0].1..m[0].1 + m[0].2]), (1, 7, b"bc".as_slice()));
    }

    #[test]
    fn the_list_comes_back_from_disk() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.bin");
        let r = SoundRef {
            path: "events/é".into(),
            size: -1,
            offset: 3,
            meta: meta([("title", "t"), ("album", "")]),
            ..Default::default()
        };
        save(&f, "sig", std::slice::from_ref(&r));
        assert_eq!(load(&f, "sig"), Some(vec![r]));
        assert_eq!(load(&f, "other"), None);
    }
}
