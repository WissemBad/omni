//! Valve archives (`.vpk`): a `_dir.vpk` index and numbered data files.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};

use crate::files;

/// Files wanted from an archive, in the order asked. `None` for a file it does not hold.
pub fn read(dir: &Path, wanted: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
    let index = std::fs::read(dir)?;
    let u32_at = |o: usize| -> Result<u32> {
        let b = index.get(o..o + 4).context("VPK tronqué")?;
        Ok(u32::from_le_bytes(b.try_into()?))
    };
    ensure!(u32_at(0)? == 0x55AA_1234, "ce n’est pas un VPK");
    let head = match u32_at(4)? {
        1 => 12,
        2 => 28,
        v => bail!("version de VPK inconnue : {v}"),
    };
    let data = head + u32_at(8)? as usize;
    let mut o = head;
    let text = |o: &mut usize| -> Result<String> {
        let rest = index.get(*o..).context("VPK tronqué")?;
        let n = rest.iter().position(|b| *b == 0).context("VPK tronqué")?;
        *o += n + 1;
        Ok(String::from_utf8_lossy(&rest[..n]).into_owned())
    };
    let mut out = vec![None; wanted.len()];
    loop {
        let ext = text(&mut o)?;
        if ext.is_empty() {
            return Ok(out);
        }
        loop {
            let folder = text(&mut o)?;
            if folder.is_empty() {
                break;
            }
            loop {
                let name = text(&mut o)?;
                if name.is_empty() {
                    break;
                }
                // CRC, preload size (u16), archive (u16), offset, length, terminator (u16)
                let sizes = u32_at(o + 4)?;
                let (preload, archive) = ((sizes & 0xFFFF) as usize, sizes >> 16);
                let (offset, length) = (u32_at(o + 8)?, u32_at(o + 12)? as usize);
                o += 18;
                let path = if folder == " " {
                    format!("{name}.{ext}")
                } else {
                    format!("{folder}/{name}.{ext}")
                };
                if let Some(i) = wanted.iter().position(|w| *w == path) {
                    let mut content = index.get(o..o + preload).context("VPK tronqué")?.to_vec();
                    if archive == 0x7FFF {
                        let at = data + offset as usize;
                        content.extend(index.get(at..at + length).context("VPK tronqué")?);
                    } else {
                        let base = files::stem(dir);
                        let base = base.strip_suffix("_dir").unwrap_or(&base).to_string();
                        let mut f = std::fs::File::open(dir.with_file_name(format!("{base}_{archive:03}.vpk")))?;
                        f.seek(SeekFrom::Start(offset.into()))?;
                        f.take(length as u64).read_to_end(&mut content)?;
                    }
                    out[i] = Some(content);
                }
                o += preload;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_of_a_vpk() {
        let d = tempfile::tempdir().unwrap();
        let mut tree = Vec::new();
        let mut entry = |name: &str, preload: &[u8], archive: u16, offset: u32, length: u32| {
            tree.extend(name.as_bytes());
            tree.push(0);
            tree.extend(0u32.to_le_bytes());
            tree.extend((preload.len() as u16).to_le_bytes());
            tree.extend(archive.to_le_bytes());
            tree.extend(offset.to_le_bytes());
            tree.extend(length.to_le_bytes());
            tree.extend(0xFFFFu16.to_le_bytes());
            tree.extend(preload);
        };
        entry("mdl\0models\0m_anm", b"ab", 3, 1, 2);
        entry("f_anm", b"", 0x7FFF, 1, 3);
        tree.extend([0, 0, 0]);
        let mut b = 0x55AA_1234u32.to_le_bytes().to_vec();
        b.extend(1u32.to_le_bytes());
        b.extend((tree.len() as u32).to_le_bytes());
        b.extend(&tree);
        b.extend(b"-xyz");
        let dir = d.path().join("garrysmod_dir.vpk");
        std::fs::write(&dir, b).unwrap();
        std::fs::write(d.path().join("garrysmod_003.vpk"), b"-cd-").unwrap();
        let names = ["models/m_anm.mdl", "models/f_anm.mdl", "models/z_anm.mdl"].map(String::from);
        let got = read(&dir, &names).unwrap();
        assert_eq!(got, [Some(b"abcd".to_vec()), Some(b"xyz".to_vec()), None]);
    }
}
