//! Textures (TEXT and TEXD): full chains, previews and the index of the Textures workbench.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use omni_formats::{texture, vtf};

use super::{roles, Glacier};
use crate::ir::TextureData;
use crate::naming::parse_ioi;
use crate::progress::Say;
use crate::texcatalog::{MaterialRow, TextureIndex, TextureRow};
use crate::text::{key, rx};

rx!(rx_hint, r"\]\((as[a-z]+)\)");

fn hint_role(hint: &str) -> &'static str {
    match hint {
        "ascolormap" => "base",
        "asnormalmap" | "ascompoundnormal" => "normal",
        "asheightmap" => "height",
        "asmask" => "mask",
        "asspecularmap" => "spec",
        "asroughnessmap" => "srm",
        "asemissivemap" => "emissive",
        _ => "",
    }
}

const LEAF_ROLE: [(&str, &str); 14] = [
    ("normal", "normal"),
    ("diffuse", "base"),
    ("albedo", "base"),
    ("basecolor", "base"),
    ("color", "base"),
    ("srm", "srm"),
    ("spec", "spec"),
    ("rough", "srm"),
    ("emissive", "emissive"),
    ("mask", "mask"),
    ("height", "height"),
    ("ao", "ao"),
    ("alpha", "alpha"),
    ("detail", "detail_normal"),
];

/// Role of a texture from its file name and usage hint. The file name is more specific than the hint (an emissive map is
/// loaded "as colour").
fn named_role(leaf: &str, name: &str) -> &'static str {
    let leaf = leaf.to_lowercase();
    let of_leaf = |base: bool| {
        let ok = |r: &&(&str, &str)| leaf.contains(r.0) && (base || r.1 != "base");
        LEAF_ROLE.iter().find(ok).map_or("", |r| r.1)
    };
    let hint = rx_hint()
        .captures(name)
        .map_or("", |m| m.get(1).map_or("", |g| hint_role(g.as_str())));
    [of_leaf(false), hint, of_leaf(true)]
        .into_iter()
        .find(|r| !r.is_empty())
        .unwrap_or("")
}

impl Glacier {
    /// The large mips, in a resource of their own.
    fn large_mips(&self, h: u64) -> Option<Vec<u8>> {
        self.archive
            .read("TEXD", self.archive.first_ref("TEXT", h, "TEXD")?)
            .ok()
    }

    /// Raw mips, largest first; those missing from both files are skipped.
    pub fn texture(&self, h: u64) -> Result<Option<TextureData>> {
        if !self.archive.has("TEXT", h) {
            return Ok(None);
        }
        let text = self.archive.read("TEXT", h)?;
        let texd = self.large_mips(h);
        let (hd, mips) = texture::decode_mips(&text, texd.as_deref()).map_err(|e| anyhow!(e))?;
        Ok(Some(TextureData {
            key: key(h),
            fmt: super::archive::format_name(hd.fmt),
            width: hd.width,
            height: hd.height,
            mips,
        }))
    }

    pub(super) fn preview(&self, h: u64, channel: &str, max_dim: usize, normal: bool) -> Result<Vec<u8>> {
        let text = self.archive.read("TEXT", h)?;
        let hd = texture::parse_header(&text).map_err(|e| anyhow!(e))?;
        // the TEXT holds the small mips: the TEXD (big ones) is only read when the preview needs them
        let full = hd.width.max(hd.height);
        let small = full.checked_shr(hd.first_text_mip).unwrap_or(0) as usize;
        let texd = if small >= max_dim.min(full as usize) {
            None
        } else {
            self.large_mips(h)
        };
        let (w, h, px) = texture::top_rgba(&text, texd.as_deref(), max_dim, normal).map_err(|e| anyhow!(e))?;
        vtf::png(&px, w, h, channel, max_dim).map_err(|e| anyhow!(e))
    }

    /// Every texture, the materials that use them (with the slot and its role) and the meshes that use those materials.
    /// Names: the names list when it has the texture, else the first material using it and the slot.
    pub(super) fn index_textures(&self, say: Say) -> Result<TextureIndex> {
        let a = &self.archive;
        let (text, mati) = (a.index("TEXT"), a.index("MATI"));
        let keys = |kind: &str| -> Vec<u64> { a.index(kind).keys().copied().collect() };
        let (textures, materials, meshes) = (keys("TEXT"), keys("MATI"), keys("PRIM"));
        self.names.prefetch(&textures);
        self.names.prefetch(&materials);
        let mut out = TextureIndex::default();

        let heads = a.map(&textures, |h| {
            let hd = a.texture_header(h);
            let bytes = if hd.2 == "?" { 0 } else { a.size("TEXT", h) };
            let large = a.first_ref("TEXT", h, "TEXD").map_or(0, |d| a.size("TEXD", d));
            (hd, bytes + large)
        });
        say(&format!("{} texture headers read", heads.len()));

        let parsed = a.map(&materials, |h| {
            let refs = a.refs("MATI", h).unwrap_or_default();
            (a.read("MATI", h).ok().and_then(|d| self.parse_material(&d)), refs)
        });
        // texture -> first (material name, slot, role) using it
        let mut first: HashMap<u64, (String, String, &str)> = HashMap::new();
        for (h, (m, refs)) in materials.iter().zip(parsed) {
            let (class, class_name) = self.material_class(&refs);
            let fam = roles::class_family(&class_name);
            let slots = self.class_slots(class);
            let name = self.material_name(*h);
            for (slot, i) in m.iter().flat_map(|m| &m.textures) {
                let Some((t, _)) = refs.get(*i as usize).filter(|r| text.contains_key(&r.0)) else {
                    continue;
                };
                let meaning = slots.get(&slot.to_lowercase()).map_or("", String::as_str);
                let role = roles::resolve(slot, fam, &self.names.name(*t), "", meaning);
                first.entry(*t).or_insert_with(|| (name.clone(), slot.clone(), role));
                out.tex_mat.push((key(*t), key(*h), slot.clone(), role.into()));
            }
            out.materials.push(MaterialRow {
                key: key(*h),
                name,
                cls: fam.into(),
                source: self.names.name(*h),
            });
        }
        say(&format!(
            "{} materials, {} texture slots",
            out.materials.len(),
            out.tex_mat.len()
        ));

        for (h, refs) in meshes.iter().zip(a.refs_many("PRIM", &meshes)) {
            let used = refs.unwrap_or_default().into_iter().filter(|r| mati.contains_key(&r.0));
            out.mat_model.extend(used.map(|r| (key(r.0), key(*h))));
        }
        say(&format!("{} mesh/material links", out.mat_model.len()));

        for (h, ((width, height, fmt, mips), bytes)) in textures.iter().zip(heads) {
            let name = self.names.name(*h);
            let (mut role, mut folder, mut title) = ("", "unnamed".to_string(), String::new());
            if !name.is_empty() {
                let p = parse_ioi(&name);
                role = named_role(&p.leaf, &name);
                folder = if p.dirs.is_empty() {
                    "misc".into()
                } else {
                    p.dirs[..p.dirs.len().min(3)].join("/")
                };
                title = if p.container.is_empty() {
                    p.leaf
                } else {
                    format!("{}/{}", p.container, p.leaf)
                };
            }
            if let Some((material, slot, r)) = first.get(h) {
                if role.is_empty() {
                    role = r;
                }
                if title.is_empty() {
                    title = format!("{material} · {slot}");
                }
            }
            out.textures.push(TextureRow {
                key: key(*h),
                name: if title.is_empty() { format!("{h:016x}") } else { title },
                folder,
                fmt,
                width,
                height,
                mips,
                bytes,
                role: if role.is_empty() { "other" } else { role }.into(),
                named: !name.is_empty(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_from_names() {
        assert_eq!(named_role("bond_emissive_color", "x](ascolormap).tex"), "emissive");
        assert_eq!(named_role("bond_color", "x](asmask).tex"), "mask");
        assert_eq!(named_role("bond_color", "x].tex"), "base");
        assert_eq!(named_role("bond", "x].tex"), "");
    }
}
