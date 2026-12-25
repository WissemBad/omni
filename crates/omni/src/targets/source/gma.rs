//! Read Garry's Mod addon archives (`.gma`, the Workshop format written by `gmad`).
//!
//! Layout (version 3): `GMAD`, a version byte, a SteamID and a timestamp (u64 each), a list of required content strings
//! ending with an empty one, then the name, description and author (NUL-terminated), the addon version (i32), the file
//! table (u32 index, path, i64 size, u32 CRC, ended by index 0), and the file contents in table order.
//!
//! Old Workshop items are stored as `*_legacy.bin`: the same archive compressed with LZMA ("alone" format).
//!
//! An archive comes from anywhere (the Workshop): every path is checked to stay inside the destination and every size
//! against the archive's own length before anything is written.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use crate::files;

const MAGIC: &[u8] = b"GMAD";
const MAX_NAME: usize = 1024;
const MAX_TEXT: u64 = 65536;
/// A legacy archive decompresses to 4 GiB at most.
const MAX_LEGACY: u64 = 4 << 30;
const CUT: &str = "archive .gma tronquée";

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub offset: u64,
}

#[derive(Debug)]
pub struct Gma {
    pub name: String,
    pub description: String,
    pub author: String,
    pub entries: Vec<Entry>,
}

struct Reader(BufReader<File>);

impl Reader {
    fn text(&mut self) -> Result<String> {
        let mut out = Vec::new();
        self.0.by_ref().take(MAX_TEXT + 1).read_until(0, &mut out)?;
        if out.pop() != Some(0) {
            bail!(if out.len() as u64 >= MAX_TEXT {
                "chaîne trop longue dans l’archive .gma"
            } else {
                CUT
            });
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0; N];
        self.0.read_exact(&mut b).context(CUT)?;
        Ok(b)
    }
}

/// A relative path inside the archive (lower case, `/`), or an error.
fn safe(path: &str) -> Result<String> {
    let p = path.replace('\\', "/");
    let p = p.trim();
    let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let ok =
        !parts.is_empty() && p.len() <= MAX_NAME && !p.starts_with('/') && !p.contains(':') && !parts.contains(&"..");
    ensure!(ok, "chemin refusé dans l’archive .gma : {path:?}");
    Ok(parts.join("/").to_lowercase())
}

/// The header and the file table; contents are not read.
pub fn read_index(path: &Path) -> Result<Gma> {
    let total = files::size(path);
    let mut f = Reader(BufReader::new(File::open(path)?));
    if f.take::<4>().ok().as_ref().map(|b| &b[..]) != Some(MAGIC) {
        bail!("ce n’est pas une archive .gma (en-tête GMAD absent)");
    }
    let [version] = f.take()?;
    ensure!(version <= 3, "version d’archive .gma inconnue : {version}");
    f.take::<16>()?; // SteamID and timestamp
    if version > 1 {
        while !f.text()?.is_empty() {} // required content, ended by an empty string
    }
    let mut g = Gma {
        name: f.text()?,
        description: f.text()?,
        author: f.text()?,
        entries: Vec::new(),
    };
    f.take::<4>()?; // version of the addon
    let mut rows = Vec::new();
    while u32::from_le_bytes(f.take()?) != 0 {
        let name = f.text()?;
        let size = i64::from_le_bytes(f.take()?);
        f.take::<4>()?; // CRC32 of the file
        let size = u64::try_from(size).context("taille négative dans l’archive .gma")?;
        rows.push((safe(&name)?, size));
    }
    let mut offset = f.0.stream_position()?;
    for (path, size) in rows {
        let end = offset.checked_add(size).filter(|e| *e <= total);
        let end = end.context("archive .gma tronquée : un fichier dépasse la fin")?;
        g.entries.push(Entry { path, size, offset });
        offset = end;
    }
    Ok(g)
}

pub fn is_legacy(path: &Path) -> bool {
    let mut b = [0u8; 3];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && &b == b"]\0\0"
}

/// Decompress a `*_legacy.bin` Workshop item into the `.gma` it holds.
pub fn unpack_legacy(path: &Path, out: &Path) -> Result<()> {
    let tmp = files::scratch(out);
    let run = || -> Result<()> {
        let src = BufReader::new(File::open(path)?);
        let mut lzma = lzma_rust2::LzmaReader::new_mem_limit(src, u32::MAX, None)?.take(MAX_LEGACY + 1);
        let n = std::io::copy(&mut lzma, &mut File::create(&tmp)?)?;
        ensure!(n <= MAX_LEGACY, "archive .gma trop grande une fois décompressée");
        let mut head = [0; 4];
        let _ = File::open(&tmp)?.read(&mut head)?;
        ensure!(head == MAGIC, "ce fichier du Workshop ne contient pas d’archive .gma");
        std::fs::rename(&tmp, out)?;
        Ok(())
    };
    let r = run();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The addon's title: gmad stores a JSON description whose title may be the name itself.
pub fn title(g: &Gma, fallback: &str) -> String {
    let described = || {
        let d: Value = serde_json::from_str(&g.description).ok()?;
        Some(d.get("title")?.as_str()?.trim().to_string())
    };
    let name = g.name.trim().to_string();
    let name = if name.is_empty() {
        described().unwrap_or_default()
    } else {
        name
    };
    if name.is_empty() {
        fallback.into()
    } else {
        name
    }
}

/// Write the models and materials of an archive under `dest` (replaced as a whole); returns how many files.
pub fn extract(path: &Path, dest: &Path) -> Result<usize> {
    let g = read_index(path)?;
    let tmp = files::with_suffix(dest, ".part");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let mut f = File::open(path)?;
    let mut n = 0;
    for e in &g.entries {
        if !e.path.starts_with("models/") && !e.path.starts_with("materials/") {
            continue;
        }
        let out = tmp.join(&e.path);
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d)?;
        }
        f.seek(SeekFrom::Start(e.offset))?;
        let mut w = File::create(&out)?;
        let written = std::io::copy(&mut (&f).take(e.size), &mut w)?;
        w.flush()?;
        ensure!(written == e.size, CUT);
        n += 1;
    }
    let _ = std::fs::remove_dir_all(dest);
    std::fs::rename(&tmp, dest)?;
    Ok(n)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn archive(list: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = b"GMAD\x03".to_vec();
        b.extend([0; 16]);
        b.push(0);
        b.extend(b"\0{\"title\": \"Chaises\"}\0author\0");
        b.extend(1i32.to_le_bytes());
        for (i, (name, data)) in list.iter().enumerate() {
            b.extend((i as u32 + 1).to_le_bytes());
            b.extend(name.as_bytes());
            b.push(0);
            b.extend((data.len() as i64).to_le_bytes());
            b.extend([0; 4]);
        }
        b.extend(0u32.to_le_bytes());
        list.iter().for_each(|(_, d)| b.extend(*d));
        b
    }

    #[test]
    fn reads_and_extracts() {
        let d = tempfile::tempdir().unwrap();
        let (a, out) = (d.path().join("a.gma"), d.path().join("out"));
        let list: [(&str, &[u8]); 3] = [
            ("Models/A.mdl", b"mdl"),
            ("lua/x.lua", b"no"),
            ("materials/m.vmt", b"vmt!"),
        ];
        std::fs::write(&a, archive(&list)).unwrap();
        let g = read_index(&a).unwrap();
        assert_eq!(title(&g, "a"), "Chaises");
        assert_eq!(g.author, "author");
        assert_eq!(extract(&a, &out).unwrap(), 2);
        assert_eq!(std::fs::read(out.join("models/a.mdl")).unwrap(), b"mdl");
        assert_eq!(std::fs::read(out.join("materials/m.vmt")).unwrap(), b"vmt!");
        assert!(!out.join("lua").exists());
    }

    #[test]
    fn refuses_what_would_leave_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.gma");
        for bad in ["../x.mdl", "models/../../x", "/etc/x", "C:/x", "models\\..\\x", ""] {
            std::fs::write(&a, archive(&[(bad, b"x")])).unwrap();
            assert!(read_index(&a).is_err(), "{bad}");
        }
        let full = archive(&[("models/a.mdl", b"0123456789")]);
        std::fs::write(&a, &full[..full.len() - 3]).unwrap();
        assert!(read_index(&a).is_err());
        std::fs::write(&a, b"PK").unwrap();
        assert!(read_index(&a).is_err());
    }

    #[test]
    fn legacy_items_are_unpacked() {
        let d = tempfile::tempdir().unwrap();
        let (a, out) = (d.path().join("a_legacy.bin"), d.path().join("a.gma"));
        let data = archive(&[("models/a.mdl", b"mdl")]);
        let opts = lzma_rust2::LzmaOptions::with_preset(6);
        let mut w = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &opts, None).unwrap();
        w.write_all(&data).unwrap();
        std::fs::write(&a, w.finish().unwrap()).unwrap();
        assert!(is_legacy(&a));
        unpack_legacy(&a, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert!(!is_legacy(&out));
    }
}
