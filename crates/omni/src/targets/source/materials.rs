//! Neutral material -> Source VMT + VTFs (VertexLitGeneric).
//!
//! Every VMT key written here is derived from the source material's data; nothing is added "just in case":
//!
//! ```text
//! $basetexture               base colour. BC1/BC3 copied byte-for-byte; BC7 re-encoded (Source cannot read BC7).
//! $bumpmap                   normal map (BC5 -> RGB with Z rebuilt, green flipped to Source's DirectX convention).
//! $phong                     only when the material has specular data (SRM or spec map).
//! $phongexponenttexture      R = Blinn-Phong exponent converted from PBR roughness, G = metallic
//!                            (drives $phongalbedotint per pixel).
//! $normalmapalphaphongmask   specular intensity per pixel, stored in the normal map alpha.
//! $phongboost 2              lets smooth metals reach a full-strength highlight (mask max = 1).
//! $phongfresnelranges        dielectric: weak head-on, strong at grazing angles; metal: constant.
//! $phongalbedotint           metals have coloured highlights; only if the material has metal pixels.
//! $envmap + mask             reflections only for metals and glass (env_cubemap = the map's cubemaps).
//! $selfillum + mask          only when the emissive map is not black.
//! $alphatest / coverage / nocull   alpha-cut cards (foliage, grilles): single planes seen from both sides.
//! $translucent               glass and blended decals.
//! $decal                     overlay layers (game z-bias > 0): depth offset, removes z-fighting flicker.
//! ```
//!
//! How the game's material is read (colour constants, alpha meaning, packed maps, normal convention) is shared with the
//! other targets: see [`crate::targets::shading`].

use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use indexmap::IndexMap;
use omni_formats::vtf::{self, Kind};
use regex::Regex;

use super::textures::{self as tx, Encode};
use crate::ir::{Material, TextureData};
use crate::targets::image::{self, byte, Rgba};
use crate::targets::shading::{self as sh, TextureCache};
use crate::text::rx;
use crate::{config, files};

#[derive(Clone, Debug)]
pub struct Options {
    /// Base colour; 4096 = native for the few 4K textures (quality "max").
    pub max_size: usize,
    /// Normal maps: detail below ~1 px/mm is invisible in GMod, 4x lighter than 2048.
    pub max_size_normal: usize,
    /// Derived low-frequency maps (roughness/metal, emissive mask): same look, 1/4 the weight.
    pub max_size_secondary: usize,
    /// Specular mask carried in the normal map alpha.
    pub max_size_spec: usize,
    pub phong: bool,
    pub envmap: bool,
    /// BGRA8888 normal maps: no DXT block artefacts, 4x the size.
    pub lossless_normals: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            max_size: 2048,
            max_size_normal: 1024,
            max_size_secondary: 512,
            max_size_spec: 1024,
            phong: true,
            envmap: true,
            lossless_normals: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MatResult {
    pub unknown_slots: Vec<String>,
    pub notes: Vec<String>,
    pub translucent: bool,
    /// Decal layer with nothing usable to draw: its triangles are removed.
    pub drop: bool,
}

/// Source surfaceprops (sounds, impact effects, friction). Order matters: first match wins.
const SURFACE_HINTS: [(&str, &str); 13] = [
    (r"glass|window|bottle|mirror", "glass"),
    (r"tire|tyre|rubber", "rubber"),
    (r"leaf|leaves|foliage|bush|hedge|plant|flower|ivy|grass", "foliage"),
    (r"wood|plank|timber|parquet|bark|trunk|branch|crate", "wood"),
    (
        r"metal|steel|\biron|chrome|alumin|brass|copper|rust|weapon|\bgun|pipe",
        "metal",
    ),
    (r"concrete|cement|asphalt|plaster|stucco", "concrete"),
    (r"stone|rock|granite|marble|brick|cliff", "rock"),
    (r"tile|ceramic|porcelain|pottery|vase|sink|toilet", "ceramic"),
    (
        r"carpet|rug|fabric|cloth|leather|sofa|cushion|curtain|towel|blanket|textile|mattress",
        "carpet",
    ),
    (r"plastic|foam|vinyl|polymer", "plastic"),
    (r"cardboard|carton", "cardboard"),
    (r"paper|book|magazine|newspaper|poster", "paper"),
    (r"dirt|sand|gravel|soil|mud", "dirt"),
];

rx!(rx_not_word, r"[^a-z0-9]+");

/// Only the meaningful part of a game path (`.../materials/generic/metal/chrome_a.mi` -> `generic metal chrome a`), so
/// that words like "envIRONment" never match.
fn material_words(text: &str) -> String {
    let mut t = text.to_lowercase();
    for anchor in ["/materials/", "/geometry/", "assembly:/"] {
        if let Some((_, rest)) = t.split_once(anchor) {
            t = rest.to_string();
            break;
        }
    }
    format!(" {} ", rx_not_word().replace_all(&t, " "))
}

pub fn guess_surfaceprop(texts: &[&str]) -> &'static str {
    static HINTS: std::sync::OnceLock<Vec<(Regex, &str)>> = std::sync::OnceLock::new();
    let hints = HINTS.get_or_init(|| {
        SURFACE_HINTS
            .iter()
            .map(|(r, p)| (Regex::new(r).expect("valid pattern"), *p))
            .collect()
    });
    let words: Vec<String> = texts
        .iter()
        .filter(|t| !t.is_empty())
        .map(|t| material_words(t))
        .collect();
    let s = words.join(" ");
    hints.iter().find(|(r, _)| r.is_match(&s)).map_or("default", |h| h.1)
}

/// PBR roughness -> Blinn-Phong exponent (alpha = r², n = 2/alpha² - 2), clamped to Source's 1..150.
fn roughness_to_exponent(r: f32) -> f32 {
    let r = r.clamp(0.05, 1.0);
    let a = r * r;
    (2.0 / (a * a) - 2.0).clamp(1.0, 150.0)
}

fn vmt_vec(v: [f64; 3]) -> String {
    format!("[{:.3} {:.3} {:.3}]", v[0], v[1], v[2])
}

/// An already converted texture can be reused, unless the material now needs an alpha channel that the file does not
/// have, or it was written at another quality setting (`size`: largest side expected, 0 = any).
fn fresh(path: &Path, alpha: bool, size: usize) -> bool {
    let mut head = [0u8; 57];
    let mut ok = false;
    for i in 0..20 {
        match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)) {
            Ok(()) => {
                ok = true;
                break;
            }
            // another worker is replacing it right now (Windows): wait for it
            Err(e) if e.kind() == ErrorKind::PermissionDenied => std::thread::sleep(Duration::from_millis(10 + i * 5)),
            Err(_) => return false,
        }
    }
    let u16_at = |o: usize| usize::from(u16::from_le_bytes([head[o], head[o + 1]]));
    let u32_at = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
    if !ok || (head[56] > 1 && u32_at(20) & vtf::FLAG_ANISOTROPIC == 0) {
        return false; // missing, or written before the anisotropic flag
    }
    if alpha && u32_at(52) == vtf::DXT1 {
        return false;
    }
    size == 0 || u16_at(16).max(u16_at(18)) == size
}

/// Largest side of the biggest game mip that fits `max_size` (the size the converted file will have).
fn top(tex: &TextureData, max_size: usize) -> usize {
    tex.mips
        .get(image::top_index(tex, max_size))
        .map_or(0, |m| m.0.max(m.1) as usize)
}

/// Last `n` characters of a texture key, lower case.
fn tail(key: &str, n: usize) -> String {
    key[key.len().saturating_sub(n)..].to_lowercase()
}

/// The specular terms of a material, reduced to what Source can draw.
struct Phong {
    surf: sh::Surface,
    mask: Vec<f32>,
    metal_mean: f64,
    rough_mean: f32,
    mask_mean: f64,
    /// Uniform surfaces need no per-pixel maps: a constant costs nothing (and halves the normal map: DXT1, not DXT5).
    flat_mask: bool,
    flat_surface: bool,
}

impl Phong {
    fn of(mut surf: sh::Surface) -> Phong {
        surf.rough.iter_mut().for_each(|r| *r = r.clamp(0.0, 1.0));
        // highlight intensity: dielectrics scale with their specular level, metals are always strong; rough surfaces
        // spread the same energy over a wide lobe, so their peak is dimmer.
        let mask: Vec<f32> = (0..surf.rough.len())
            .map(|i| {
                let (spec, metal, gloss) = (surf.spec[i], surf.metal[i], 1.0 - surf.rough[i]);
                ((1.0 - metal) * spec * gloss.powf(1.5) + metal * gloss.powf(0.75)).clamp(0.0, 1.0)
            })
            .collect();
        Phong {
            metal_mean: image::mean(&surf.metal).into(),
            rough_mean: image::mean(&surf.rough),
            mask_mean: image::mean(&mask).into(),
            flat_mask: image::std(&mask) < 0.04,
            flat_surface: image::std(&surf.rough) < 0.04 && image::std(&surf.metal) < 0.04,
            mask,
            surf,
        }
    }
}

/// Write `<root>/<vmt_cd>/<name>.vmt`; textures go to `<root>/<cd>/tex` (shared by every model of the source). `cd`
/// e.g. `omni/007fl`.
pub fn convert(
    mat: &Material,
    cache: &TextureCache,
    root: &Path,
    cd: &str,
    opts: &Options,
    vmt_cd: &str,
) -> Result<MatResult> {
    let quality = config::get().encoder;
    let tex_dir = root.join(cd).join("tex");
    let file = |name: &str| tex_dir.join(format!("{name}.vtf"));
    let shown = |name: &str| format!("{cd}/tex/{name}");
    let mut vmt: IndexMap<&str, String> = IndexMap::new();

    let lk = sh::look(mat, cache)?;
    let mut res = MatResult {
        unknown_slots: mat.unknown_slots.clone(),
        notes: lk.notes.clone(),
        drop: lk.drop(),
        ..Default::default()
    };

    // ---- base colour ---------------------------------------------------------------
    if let (Some(r), Some(tex)) = (&lk.base_ref, &lk.base_tex) {
        let uses_alpha = lk.uses_alpha();
        // re-encoded anyway: fix the alpha mips
        let coverage = lk.alpha_test && !matches!(tex.fmt.as_str(), "BC1" | "BC3");
        let name = format!("b_{}{}{}", tail(&r.key, 8), lk.key, if coverage { "_c" } else { "" });
        let path = file(&name);
        if !fresh(&path, uses_alpha, top(tex, opts.max_size))
            && (!lk.key.is_empty() || coverage || !tx::passthrough(tex, &path, opts.max_size, uses_alpha)?)
        {
            let mut e = Encode::new(Kind::Srgb, uses_alpha, quality);
            e.coverage = if coverage { 0.5 } else { 0.0 };
            e.write(&lk.albedo(cache, opts.max_size)?, &path)?;
        }
        vmt.insert("$basetexture", shown(&name));
    } else {
        vmt.insert("$basetexture", "models/debug/debugwhite".into());
        vmt.insert("$color2", vmt_vec(lk.constant));
        res.notes.push("no base texture".into());
    }

    // ---- specular data -------------------------------------------------------------------------
    let phong = if opts.phong && !lk.decal {
        sh::surface(mat, cache, opts.max_size_spec, &lk)?.map(Phong::of)
    } else {
        None
    };

    // ---- normal (+ specular mask in alpha) ---------------------------------------------------
    let nrm_ref = mat.texture("normal");
    let nrm_tex = cache.usable(nrm_ref)?;
    if nrm_tex.is_some() || phong.is_some() {
        let per_pixel = phong.as_ref().filter(|p| !p.flat_mask);
        let of_mask = per_pixel.and_then(|p| p.surf.reference.as_ref());
        // "_y": green flipped to Source's convention (files written before that are not reused)
        let name = format!(
            "n_{}_{}_y{}",
            nrm_ref
                .filter(|_| nrm_tex.is_some())
                .map_or("flat0000".into(), |r| tail(&r.key, 8)),
            of_mask.map_or("0000".into(), |r| tail(&r.key, 4)),
            if opts.lossless_normals { "_l" } else { "" }
        );
        let path = file(&name);
        let size = nrm_tex.as_ref().map_or(0, |t| top(t, opts.max_size_normal));
        if !fresh(&path, false, size) {
            let mut img = match &nrm_tex {
                Some(t) => sh::normal(t, opts.max_size_normal, true)?.unwrap_or_default(),
                None => {
                    let (w, h) = phong.as_ref().map_or((4, 4), |p| (p.surf.w, p.surf.h));
                    Rgba::filled(w, h, [128, 128, 255, 255])
                }
            };
            if let Some(p) = per_pixel {
                let full: Vec<u8> = p.mask.iter().map(|m| byte(m * 255.0 + 0.5)).collect();
                let full = image::resize_gray(&full, p.surf.w, p.surf.h, img.w, img.h);
                img.edit(|px, i| px[3] = full[i]);
            }
            let mut e = Encode::new(Kind::Normal, per_pixel.is_some(), quality);
            e.lossless = opts.lossless_normals;
            e.write(&img, &path)?;
        }
        vmt.insert("$bumpmap", shown(&name));
    }

    if let Some(p) = phong.as_ref().filter(|p| p.mask.iter().any(|m| *m > 0.02)) {
        match &p.surf.reference {
            Some(r) if !p.flat_surface => {
                let layout = r.channels.trim_matches('_').to_lowercase();
                let name = format!(
                    "x_{}_{}",
                    tail(&r.key, 8),
                    if layout.is_empty() { "3" } else { &layout }
                );
                let path = file(&name);
                if !path.exists() {
                    let mut img = Rgba::filled(p.surf.w, p.surf.h, [0, 0, 0, 255]);
                    img.edit(|px, i| {
                        px[0] = byte(roughness_to_exponent(p.surf.rough[i]) / 150.0 * 255.0 + 0.5);
                        px[1] = byte(p.surf.metal[i] * 255.0 + 0.5);
                    });
                    let mut e = Encode::new(Kind::Linear, false, quality);
                    e.max_size = opts.max_size_secondary;
                    e.write(&img, &path)?;
                }
                vmt.insert("$phongexponenttexture", shown(&name));
            }
            _ => {
                let e = roughness_to_exponent(p.rough_mean).round_ties_even();
                vmt.insert("$phongexponent", format!("{e:.0}"));
            }
        }
        vmt.insert("$phong", "1".into());
        if p.flat_mask {
            vmt.insert("$phongboost", format!("{:.2}", (2.0 * p.mask_mean).max(0.1)));
        } else {
            vmt.insert("$normalmapalphaphongmask", "1".into());
            vmt.insert("$phongboost", "2".into());
        }
        let ranges = if p.metal_mean > 0.5 { "[1 1 1]" } else { "[0.1 0.5 1]" };
        vmt.insert("$phongfresnelranges", ranges.into());
        if p.metal_mean > 0.05 {
            vmt.insert("$phongalbedotint", "1".into());
        }
        if opts.envmap && p.metal_mean >= 0.15 {
            vmt.insert("$envmap", "env_cubemap".into());
            if !p.flat_mask {
                vmt.insert("$normalmapalphaenvmapmask", "1".into());
            }
            let mask = if p.flat_mask { p.mask_mean } else { 1.0 };
            let k = 0.6 * p.metal_mean * (1.0 - f64::from(p.rough_mean)) * mask;
            vmt.insert("$envmaptint", vmt_vec([k; 3]));
        }
    }
    if lk.glass && lk.translucent && opts.envmap && !vmt.contains_key("$envmap") {
        vmt.insert("$envmap", "env_cubemap".into());
        vmt.insert("$envmaptint", "[0.3 0.3 0.3]".into());
    }

    // ---- emissive ---------------------------------------------------------------------------
    if let Some(r) = mat.texture("emissive") {
        let name = format!("s_{}", tail(&r.key, 8));
        let path = file(&name);
        let mut lit = path.exists();
        if !lit {
            if let Some(mut e) = sh::emissive(mat, cache, opts.max_size_secondary)? {
                e.edit(|p, _| {
                    let v = p[0].max(p[1]).max(p[2]);
                    p.copy_from_slice(&[v, v, v, 255]);
                });
                Encode::new(Kind::Linear, false, quality).write(&e, &path)?;
                lit = true;
            }
        }
        if lit {
            vmt.insert("$selfillum", "1".into());
            vmt.insert("$selfillummask", shown(&name));
        }
    }

    // ---- blending ----------------------------------------------------------------------------
    if lk.alpha_test {
        vmt.insert("$alphatest", "1".into());
        vmt.insert("$allowalphatocoverage", "1".into());
        vmt.insert("$nocull", "1".into());
    } else if lk.translucent {
        vmt.insert("$translucent", "1".into());
        res.translucent = true;
    }
    if mat.has("two_sided") {
        vmt.insert("$nocull", "1".into()); // the game draws both faces (leaves, cloth, thin panels)
    }
    if lk.overlay {
        vmt.insert("$decal", "1".into());
    }

    let mut body = String::from("\"VertexLitGeneric\"\n{\n");
    for (k, v) in &vmt {
        body += &format!("\t\"{k}\" \"{v}\"\n");
    }
    body += "}\n";
    files::write(&root.join(vmt_cd).join(format!("{}.vmt", mat.name)), body)?;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_from_the_meaningful_words() {
        for (t, want) in [
            (
                "[assembly:/_pro/environment/materials/generic/metal/chrome_a.mi]",
                "metal",
            ),
            ("[assembly:/_pro/environment/materials/generic/floor_a.mi]", "default"),
            ("Oak_Table_Wood", "wood"),
            ("window_frame_wood", "glass"),
        ] {
            assert_eq!(guess_surfaceprop(&[t]), want, "{t}");
        }
    }

    #[test]
    fn exponents() {
        assert_eq!(roughness_to_exponent(1.0), 1.0);
        assert_eq!(roughness_to_exponent(0.0), 150.0);
        assert_eq!(roughness_to_exponent(0.5).round_ties_even(), 30.0);
    }
}
