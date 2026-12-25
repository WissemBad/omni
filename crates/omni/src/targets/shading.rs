//! What a neutral material looks like, as images any target can encode (Source VMT/VTF, glTF).
//!
//! Every target reads the game's material the same way: the albedo after the shader's colour constants, the alpha
//! meaning (cut-out, blended, or other data), the tangent-space normal, and the surface terms (specular level,
//! roughness, metallic, occlusion) from whatever maps the game has. Game-independent: it only reads the IR.
//!
//! Colour rules taken from the source shaders (details in [`colour_model`]):
//!   * fabric / grey-pattern materials: the base map is a neutral grey (its RGB only carries a faint variation), the
//!     colour comes from BaseColor x the weave colours; their base alpha is a baked ambient occlusion (applied with the
//!     material's AmbientOcclusion strength), not an opacity.
//!   * colour constants are sRGB-encoded, combined in linear space; multipliers are neutral at 0.5.
//!   * colour-mask materials: base x ConstantColorRGB_01, then each mask channel blends to the next constant.
//!   * hair (Glacier hair shader): the base alpha is the strand coverage -> alpha test.
//!   * eyes (eye shader): the base alpha is the iris mask of the cornea shader, not an opacity -> opaque.
//!
//! Surface rules:
//!   * packed maps follow the layout their class declares (`TextureRef::channels`); an SRM is R specular level, G
//!     roughness, B metallic, remapped by Roughness_Min/Max; gloss channels are inverted into roughness.
//!   * specular/gloss maps: RGB = specular colour (sRGB; ~4 % reflectance for dielectrics), alpha = gloss.
//!   * Unreal: packed occlusion-roughness-metal (channel order from the slot) or separate roughness/metal maps.
//!   * no map but specular constants (fabric Specular_Color + Roughness, hair RoughnessMin/Max, eye cornea): constants.
//!
//! Normals: the game's maps point green up (OpenGL), like glTF; Source 1 needs green down (`flip_y`).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use indexmap::IndexMap;
use parking_lot::Mutex;

use super::image::{self, byte, lin, lin8, srgb, Rgba};
use crate::ir::{Material, TextureData, TextureRef};
use crate::sources::Source;
use crate::text;

type Texture = Option<Arc<TextureData>>;
type Rgb = [f32; 3];

/// The last game textures read: the materials of a model share them.
pub struct TextureCache<'a> {
    source: &'a dyn Source,
    limit: usize,
    map: Mutex<IndexMap<String, Texture>>,
}

impl<'a> TextureCache<'a> {
    pub fn new(source: &'a dyn Source) -> TextureCache<'a> {
        TextureCache {
            source,
            limit: 24,
            map: Mutex::default(),
        }
    }

    pub fn get(&self, key: &str) -> Result<Texture> {
        if let Some(t) = self.map.lock().get(key) {
            return Ok(t.clone());
        }
        let t = self.source.load_texture(key)?.map(Arc::new);
        let mut map = self.map.lock();
        if map.len() >= self.limit {
            map.shift_remove_index(0);
        }
        map.insert(key.into(), t.clone());
        Ok(t)
    }

    /// The texture when it is a real map, not the 1x1/4x4 placeholder a class uses for a slot left empty.
    pub fn usable(&self, r: Option<&TextureRef>) -> Result<Texture> {
        match r {
            Some(r) => Ok(self.get(&r.key)?.filter(|t| usable(t))),
            None => Ok(None),
        }
    }
}

pub fn usable(tex: &TextureData) -> bool {
    tex.width > 4
}

fn param(mat: &Material, name: &str) -> Option<f64> {
    mat.param(name)?.first().copied()
}

fn rgb3(mat: &Material, name: &str) -> Option<Rgb> {
    let v = mat.param(name)?;
    (v.len() >= 3).then(|| [v[0] as f32, v[1] as f32, v[2] as f32])
}

/// Glacier hair shader (strand cards): recognised by its hair-specific texture slots.
fn is_hair(mat: &Material) -> bool {
    let slots = mat.textures.iter().map(|t| &t.slot).chain(&mat.unknown_slots);
    slots.into_iter().any(|s| s.to_lowercase().starts_with("maphair"))
}

fn is_eye(mat: &Material) -> bool {
    mat.params.keys().any(|k| k.starts_with("EyeShader_"))
}

/// A mip of at most `size` pixels (the smallest one when all are larger).
fn small(tex: &TextureData, size: usize) -> Result<Rgba> {
    image::decode_top(tex, size)
}

/// A base map with (almost) no colour of its own: the colour then comes from a material constant.
fn is_grey_pattern(tex: &TextureData) -> bool {
    let Some(a) = Some(tex).filter(|t| usable(t)).and_then(|t| small(t, 64).ok()) else {
        return false;
    };
    let spread: Vec<f32> = a
        .pixels()
        .map(|p| f32::from(p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap()))
        .collect();
    let all: Vec<f32> = a.pixels().flat_map(|p| [p[0], p[1], p[2]]).map(f32::from).collect();
    image::mean(&spread) < 6.0 && image::std(&all) < 25.0
}

/// True when the texture actually uses transparency (checked on a ~128 px mip, cheap).
fn has_alpha(tex: &TextureData) -> Result<bool> {
    if matches!(tex.fmt.as_str(), "BC4" | "BC5" | "RG8" | "A8") {
        return Ok(false);
    }
    let a = small(tex, 128)?;
    // Real opacity (leaves, hair strands, grilles, labels) is bimodal: pixels are either clear or opaque. A smooth
    // alpha channel (cloth, skin, eyes, shoes) carries other data (roughness, occlusion, masks), not coverage.
    let share = |f: fn(u8) -> bool| a.pixels().filter(|p| f(p[3])).count() as f64 / (a.w * a.h).max(1) as f64;
    let clear = share(|v| v < 40);
    let solid = share(|v| v > 215);
    Ok(clear > 0.005 && clear + solid > 0.9)
}

// ------------------------------------------------------------------------------------------------ colour

/// Albedo = base map (optionally normalised to an average of 1) x factor, in linear space, x baked occlusion from the
/// base alpha. `factor` gathers the shader colour constants.
#[derive(Clone, Debug)]
pub struct ColourModel {
    kind: &'static str,
    /// Linear RGB multiplier.
    factor: Rgb,
    /// Grey pattern map: keep only its variation.
    normalise: bool,
    /// Strength of the occlusion stored in the base alpha.
    ao: Option<f64>,
    /// The base alpha is an occlusion, never an opacity.
    ao_alpha: bool,
}

impl ColourModel {
    fn plain(kind: &'static str, factor: Rgb) -> Option<ColourModel> {
        // constants that leave the map unchanged: the map is then copied as is
        let neutral = factor.iter().all(|f| (f64::from(f - 1.0)).abs() <= 0.01001);
        (!neutral).then_some(ColourModel {
            kind,
            factor,
            normalise: false,
            ao: None,
            ao_alpha: false,
        })
    }

    fn signature(&self) -> String {
        format!(
            "('{}', {}, {}, {})",
            self.kind,
            text::tuple(self.factor.map(f64::from)),
            if self.normalise { "True" } else { "False" },
            self.ao.map_or("None".into(), text::float),
        )
    }

    fn apply(&self, mut a: Rgba, keep_alpha: bool) -> Rgba {
        let lin8 = lin8();
        let scale = if self.normalise {
            Some(self.average(&a).max(0.02))
        } else {
            None
        };
        a.edit(|p, _| {
            for c in 0..3 {
                let mut v = lin8[p[c] as usize];
                if let Some(s) = scale {
                    v /= s;
                }
                v *= self.factor[c];
                if let Some(ao) = self.ao {
                    v *= 1.0 - ao as f32 * (1.0 - f32::from(p[3]) / 255.0);
                }
                p[c] = byte(srgb(v) * 255.0 + 0.5);
            }
            if !keep_alpha {
                p[3] = 255;
            }
        });
        a
    }

    /// Average linear level of the map, on a grid of about 64 x 64 pixels.
    fn average(&self, a: &Rgba) -> f32 {
        let (sy, sx) = ((a.h / 64).max(1), (a.w / 64).max(1));
        let mut v = Vec::new();
        for y in (0..a.h).step_by(sy) {
            for x in (0..a.w).step_by(sx) {
                let p = &a.px[(y * a.w + x) * 4..][..3];
                v.extend(p.iter().map(|c| lin8()[*c as usize]));
            }
        }
        // summed in the pieces that are contiguous in the image
        let run = match (sx, sy) {
            (1, 1) => v.len(),
            (1, _) => a.w * 3,
            _ => 3,
        };
        let total = v.chunks(run.max(1)).fold(0.0f32, |s, c| s + image::sum(c));
        (f64::from(total) / v.len().max(1) as f64) as f32
    }
}

fn clip_lin(c: Rgb) -> Rgb {
    c.map(|x| lin(x.max(0.0)))
}

/// How the game's shader colours the base map, from the material constants. Conventions (consistent over the outfits
/// checked): colour constants are sRGB-encoded and multiplied in linear space; the *Mult / *_Multiplier constants are
/// 0.5 when neutral (x2 inside the shader: gloves 0.8 = brighter, boots 4.0 = a near-black leather dyed tan).
///
/// ```text
/// fabric / grey-pattern maps   BaseColor x mean(WeaveColor, WeftColor) x 2*BaseColorMult, map normalised,
///                              base alpha = baked occlusion (AmbientOcclusion strength), BaseColorSaturation
/// basic shader                 BaseColor_Modulate x 2*BaseColor_Multiplier
/// hair                         BaseColor x 2*BaseColorMult
/// skin                         SkinColor (BaseColorMult belongs to the skin shading, not the albedo)
/// ```
///
/// `None` when the constants leave the map unchanged.
fn colour_model(mat: &Material, base: &TextureData, hair: bool, alpha_cut: bool) -> Option<ColourModel> {
    let mult = |name: &str| param(mat, name).unwrap_or(0.5) as f32;
    let base_color = rgb3(mat, "BaseColor");
    if hair {
        let f = clip_lin(base_color?).map(|x| x * 2.0 * mult("BaseColorMult"));
        return ColourModel::plain("hair", f);
    }
    if mat.has("class:skin") {
        let skin = rgb3(mat, "SkinColor")?;
        ColourModel::plain("skin", skin)?; // a white skin colour changes nothing
        return Some(ColourModel {
            kind: "skin",
            factor: skin.map(lin),
            normalise: false,
            ao: None,
            ao_alpha: false,
        });
    }
    if let Some(bc) = base_color.filter(|_| mat.has("class:fabric") || is_grey_pattern(base)) {
        let mut f = clip_lin(bc);
        if let (Some(w), Some(wf)) = (rgb3(mat, "WeaveColor"), rgb3(mat, "WeftColor")) {
            let (w, wf) = (clip_lin(w), clip_lin(wf));
            for c in 0..3 {
                f[c] = f[c] * 0.5 * (w[c] + wf[c]);
            }
        }
        f = f.map(|x| x * 2.0 * mult("BaseColorMult"));
        let sat = param(mat, "BaseColorSaturation").unwrap_or(1.0);
        if (sat - 1.0).abs() > 1e-3 {
            let luma: f64 = f
                .iter()
                .zip([0.2126f32, 0.7152, 0.0722])
                .map(|(a, b)| f64::from(a * b))
                .sum();
            let luma = luma as f32;
            f = f.map(|x| luma + (x - luma) * sat.max(0.0) as f32);
        }
        let opaque = param(mat, "Alpha_Discard").unwrap_or(0.0) <= 0.0 && !alpha_cut;
        return Some(ColourModel {
            kind: "fabric",
            factor: f,
            normalise: true,
            ao: param(mat, "AmbientOcclusion").filter(|_| opaque),
            ao_alpha: true,
        });
    }
    let f = clip_lin(rgb3(mat, "BaseColor_Modulate")?).map(|x| x * 2.0 * mult("BaseColor_Multiplier"));
    ColourModel::plain("modulate", f)
}

/// ConstantColorRGB_01 and the colours of the mask channels of a colour-mask material.
struct Tint {
    mask: TextureRef,
    base: Rgb,
    channels: Vec<Rgb>,
}

/// The decisions about a material's base colour: which map, how the shader colours it, what its alpha means.
#[derive(Default)]
pub struct Look {
    pub base_ref: Option<TextureRef>,
    pub base_tex: Texture,
    colour: Option<ColourModel>,
    tint: Option<Tint>,
    /// Names the coloured variant (two materials with the same map and constants share one texture).
    pub key: String,
    pub alpha_test: bool,
    pub translucent: bool,
    pub decal: bool,
    pub overlay: bool,
    pub glass: bool,
    pub hair: bool,
    pub eye: bool,
    /// sRGB colour of a material without a base map (procedural shaders).
    pub constant: [f64; 3],
    pub notes: Vec<String>,
}

impl Look {
    pub fn uses_alpha(&self) -> bool {
        self.alpha_test || self.translucent
    }

    /// A decal whose base colour is opaque (or missing) would paint a solid patch over the surface.
    pub fn drop(&self) -> bool {
        self.decal && !(self.base_tex.is_some() && self.uses_alpha())
    }

    /// The base colour at the largest game size that fits `max_size`; the alpha is kept only when it is an opacity.
    /// Without a base map: a small image of the material's constant colour.
    pub fn albedo(&self, cache: &TextureCache, max_size: usize) -> Result<Rgba> {
        let Some(tex) = &self.base_tex else {
            let c = self.constant.map(|x| (x * 255.0 + 0.5).clamp(0.0, 255.0) as u8);
            return Ok(Rgba::filled(4, 4, [c[0], c[1], c[2], 255]));
        };
        let mut a = image::decode_top(tex, max_size)?;
        if let Some(c) = &self.colour {
            return Ok(c.apply(a, self.uses_alpha()));
        }
        if let Some(t) = &self.tint {
            if let Some(mask) = cache.get(&t.mask.key)? {
                let m = image::resize(&image::decode_top(&mask, max_size)?, a.w, a.h);
                a.edit(|p, i| {
                    let mut tint = [1.0f32; 3];
                    for (ch, col) in t.channels.iter().enumerate() {
                        let k = f32::from(m.px[i * 4 + ch]) / 255.0;
                        for c in 0..3 {
                            tint[c] = tint[c] * (1.0 - k) + col[c] * k;
                        }
                    }
                    for c in 0..3 {
                        p[c] = byte(f32::from(p[c]) * tint[c] * t.base[c]);
                    }
                });
            }
        }
        Ok(if self.uses_alpha() { a } else { a.opaque() })
    }
}

/// `ConstantColorRGB_02` -> 2.
fn constant_index(name: &str) -> Option<i64> {
    name.strip_prefix("ConstantColorRGB_")?.split('_').next()?.parse().ok()
}

fn tint(mat: &Material, cache: &TextureCache) -> Result<Option<(Tint, String)>> {
    let mut cols: BTreeMap<i64, [f64; 3]> = BTreeMap::new();
    for (k, v) in &mat.params {
        if let (Some(i), [r, g, b, ..]) = (constant_index(k), v.as_slice()) {
            cols.insert(i, [*r, *g, *b]);
        }
    }
    let mut best: Option<(&TextureRef, u64)> = None;
    for t in mat.textures.iter().filter(|t| t.role == "mask") {
        if let Some(m) = cache.usable(Some(t))? {
            let area = u64::from(m.width) * u64::from(m.height);
            if best.is_none_or(|b| area > b.1) {
                best = Some((t, area));
            }
        }
    }
    let identity = cols.values().flatten().all(|x| (x - 1.0).abs() < 1e-3);
    let Some((mask, _)) = best.filter(|_| !identity) else {
        return Ok(None);
    };
    let list: Vec<String> = cols
        .iter()
        .map(|(k, v)| format!("({k}, {})", text::tuple(*v)))
        .collect();
    let tag = text::sha1_tag(&format!("('{}', [{}])", mask.key, list.join(", ")), 6);
    let f = |c: [f64; 3]| c.map(|x| x as f32);
    let base = cols.remove(&1).map_or([1.0; 3], f);
    let t = Tint {
        mask: mask.clone(),
        base,
        channels: cols.into_values().take(3).map(f).collect(),
    };
    Ok(Some((t, format!("_t{tag}"))))
}

pub fn look(mat: &Material, cache: &TextureCache) -> Result<Look> {
    let hint = if mat.source_name.is_empty() {
        &mat.name
    } else {
        &mat.source_name
    }
    .to_lowercase();
    let mut lk = Look {
        decal: mat.has("decal") || hint.contains("decal"),
        alpha_test: mat.has("alpha_test"),
        translucent: mat.has("translucent"),
        glass: hint.contains("glass") || mat.has("class:glass"),
        hair: is_hair(mat),
        eye: is_eye(mat),
        constant: [0.55; 3],
        ..Default::default()
    };
    lk.overlay = lk.decal || mat.has("overlay");
    if lk.hair {
        lk.alpha_test = true; // strand cards: the base alpha is the strand coverage
    }
    if lk.eye {
        lk.alpha_test = false; // the base alpha is the iris mask of the cornea shader
        lk.translucent = false;
    }
    lk.base_ref = mat.texture("base").cloned();
    if let Some(r) = &lk.base_ref {
        lk.base_tex = cache.get(&r.key)?;
    }
    let Some(base) = lk.base_tex.clone() else {
        if let Some(bc) = mat.param("BaseColor").filter(|b| !b.is_empty()) {
            let c = if bc.len() >= 3 {
                [bc[0], bc[1], bc[2]]
            } else {
                [bc[0]; 3]
            };
            lk.constant = c.map(|x| x.clamp(0.0, 1.0));
        }
        return Ok(lk);
    };

    // colour-mask tint (basicmaterial_colormask): base x c01 x mask(R,G,B) -> next 3 constants
    if mat.has("class:colormask") {
        if let Some((t, key)) = tint(mat, cache)? {
            lk.tint = Some(t);
            lk.key = key;
        }
    }
    // shader colour constants (BaseColor, weave, modulate, multipliers)
    if lk.key.is_empty() {
        lk.colour = colour_model(mat, &base, lk.hair, lk.uses_alpha());
        if let Some(c) = &lk.colour {
            lk.key = format!("_c{}", text::sha1_tag(&c.signature(), 6));
        }
    }
    let other_alpha = lk.uses_alpha() || lk.eye || lk.colour.as_ref().is_some_and(|c| c.ao_alpha);
    if !other_alpha && has_alpha(&base)? {
        if lk.glass || lk.decal {
            lk.translucent = true;
        } else {
            lk.alpha_test = true;
        }
        lk.notes.push("alpha detected in base texture".into());
    }
    Ok(lk)
}

// ------------------------------------------------------------------------------------------------ normal

/// Tangent-space normal map (Z rebuilt for X/Y-only formats), green up unless `flip_y`. `None` for a placeholder (flat
/// normal, nothing to add).
pub fn normal(tex: &TextureData, max_size: usize, flip_y: bool) -> Result<Option<Rgba>> {
    if !usable(tex) {
        return Ok(None);
    }
    let mut a = image::decode_top(tex, max_size)?;
    omni_formats::texture::normal_map(&mut a.px, omni_formats::texture::two_channel(&tex.fmt), flip_y);
    Ok(Some(a))
}

// ------------------------------------------------------------------------------------------------ surface

/// Per-pixel specular level, roughness, metallic (0..1, same size) and occlusion; `reference` is the texture they come
/// from (`None` for constants).
pub struct Surface {
    pub w: usize,
    pub h: usize,
    pub spec: Vec<f32>,
    pub rough: Vec<f32>,
    pub metal: Vec<f32>,
    pub ao: Option<Vec<f32>>,
    pub reference: Option<TextureRef>,
}

/// (specular level, roughness, metallic) from material constants when there is no specular map.
fn constant_spec(mat: &Material, hair: bool, eye: bool) -> Option<[f64; 3]> {
    if eye {
        return Some([0.5, 0.1, 0.0]); // wet cornea: smooth dielectric
    }
    if hair {
        if let (Some(a), Some(b)) = (param(mat, "RoughnessMin"), param(mat, "RoughnessMax")) {
            return Some([0.5, 0.5 * (a + b), 0.0]);
        }
    }
    // fabric shaders (sheen colour + roughness)
    let (c, r) = (mat.param("Specular_Color")?, param(mat, "Roughness")?);
    let c = &c[..c.len().min(3)];
    Some([c.iter().sum::<f64>() / c.len().max(1) as f64, r, 0.0])
}

/// A packed surface map read with the channel layout its class declares (SRM by default).
fn packed(mat: &Material, r: &TextureRef, tex: &TextureData, max_size: usize) -> Result<Option<Surface>> {
    let layout = if r.channels.is_empty() { "SRM_" } else { &r.channels };
    let at = |c: char| layout.chars().take(4).collect::<Vec<_>>().iter().rposition(|l| *l == c);
    let gloss = match (at('R'), at('G')) {
        (Some(i), _) => (i, false),
        (None, Some(i)) => (i, true),
        _ => return Ok(None),
    };
    let a = image::decode_top(tex, max_size)?;
    let n = a.w * a.h;
    let mut rough = a.channel(gloss.0);
    if gloss.1 {
        rough.iter_mut().for_each(|x| *x = 1.0 - *x);
    }
    if r.role == "srm" {
        // the SRM shaders remap the stored roughness
        let lo = param(mat, "Roughness_Min").unwrap_or(0.0);
        let hi = param(mat, "Roughness_Max").unwrap_or(1.0);
        rough.iter_mut().for_each(|x| *x = lo as f32 + *x * (hi - lo) as f32);
    }
    Ok(Some(Surface {
        spec: at('S').map_or_else(|| vec![0.5; n], |i| a.channel(i)),
        metal: at('M').map_or_else(|| vec![0.0; n], |i| a.channel(i)),
        ao: at('O').map(|i| a.channel(i)),
        rough,
        w: a.w,
        h: a.h,
        reference: Some(r.clone()),
    }))
}

/// Specular/gloss workflow: RGB = specular colour (sRGB), alpha = gloss.
fn spec_gloss(mat: &Material, r: &TextureRef, tex: &TextureData, max_size: usize) -> Result<Surface> {
    let a = image::decode_top(tex, max_size)?;
    let pow: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2));
    // linear reflectance at normal incidence
    let f0: Vec<f32> = a
        .pixels()
        .map(|p| (pow[p[0] as usize] + pow[p[1] as usize] + pow[p[2] as usize]) / 3.0)
        .collect();
    let mut gloss = a.channel(3);
    if image::std(&gloss) < 0.01 && image::mean(&gloss) > 0.99 {
        // no gloss channel: material constant
        let g = param(mat, "ShaderLOD_Gloss").unwrap_or_else(|| 1.0 - param(mat, "ShaderLOD_Roughness").unwrap_or(0.5));
        gloss.fill(g as f32);
    }
    Ok(Surface {
        // 4 % (plastic, wood, paint) -> 0.5 like an SRM; metals reflect 50-100 %
        spec: f0.iter().map(|f| (f / 0.08).clamp(0.0, 1.0)).collect(),
        metal: f0.iter().map(|f| ((f - 0.04) / 0.5).clamp(0.0, 1.0)).collect(),
        rough: gloss.iter().map(|g| 1.0 - g).collect(),
        ao: None,
        w: a.w,
        h: a.h,
        reference: Some(r.clone()),
    })
}

/// Metal/roughness workflow (Unreal): packed occlusion-roughness-metal (channel order from the slot, ORM by default) or
/// separate roughness / metallic maps; dielectric F0 4 % = specular level 0.5.
fn metal_rough(mat: &Material, cache: &TextureCache, max_size: usize) -> Result<Option<Surface>> {
    let red = |r: Option<&TextureRef>, w: usize, h: usize| -> Result<Option<Vec<f32>>> {
        let Some(t) = cache.usable(r)? else {
            return Ok(None);
        };
        let a = image::decode_top(&t, max_size)?;
        Ok(Some(image::fit(a.channel(0), a.w, a.h, w, h)))
    };
    let mut out = if let Some(r) = mat.texture("orm") {
        let Some(t) = cache.usable(Some(r))? else {
            return Ok(None);
        };
        let a = image::decode_top(&t, max_size)?;
        let slot = r.slot.to_uppercase();
        let order = if slot.len() == 3 && slot.contains('R') {
            slot
        } else {
            "ORM".into()
        };
        let ch = |c: char| order.find(c).map(|i| a.channel(i));
        let n = a.w * a.h;
        Surface {
            spec: vec![0.5; n],
            rough: ch('R').unwrap_or_else(|| vec![1.0; n]),
            metal: ch('M').unwrap_or_else(|| vec![0.0; n]),
            ao: ch('O'),
            w: a.w,
            h: a.h,
            reference: Some(r.clone()),
        }
    } else {
        let r = mat.texture("rough");
        let Some(t) = cache.usable(r)? else {
            return Ok(None);
        };
        let a = image::decode_top(&t, max_size)?;
        let n = a.w * a.h;
        Surface {
            spec: vec![0.5; n],
            rough: a.channel(0),
            metal: red(mat.texture("metal"), a.w, a.h)?.unwrap_or_else(|| vec![0.0; n]),
            ao: None,
            w: a.w,
            h: a.h,
            reference: r.cloned(),
        }
    };
    if out.ao.is_none() {
        out.ao = red(mat.texture("ao"), out.w, out.h)?;
    }
    Ok(Some(out))
}

/// The surface terms from whatever the material has, or `None` when it says nothing about them.
pub fn surface(mat: &Material, cache: &TextureCache, max_size: usize, lk: &Look) -> Result<Option<Surface>> {
    let srm = mat.texture("srm");
    if let (Some(r), Some(t)) = (srm, cache.usable(srm)?) {
        if let Some(s) = packed(mat, r, &t, max_size)? {
            return Ok(Some(s));
        }
    }
    let spec = mat.texture("spec");
    if let (Some(r), Some(t)) = (spec, cache.usable(spec)?) {
        return spec_gloss(mat, r, &t, max_size).map(Some);
    }
    if let Some(s) = metal_rough(mat, cache, max_size)? {
        return Ok(Some(s));
    }
    Ok(constant_spec(mat, lk.hair, lk.eye).map(|[spec, rough, metal]| Surface {
        w: 4,
        h: 4,
        spec: vec![spec as f32; 16],
        rough: vec![rough as f32; 16],
        metal: vec![metal as f32; 16],
        ao: None,
        reference: None,
    }))
}

// ----------------------------------------------------------------------------------------------- emissive

/// The emissive map when it is not black (the class placeholder of a material that does not glow).
pub fn emissive(mat: &Material, cache: &TextureCache, max_size: usize) -> Result<Option<Rgba>> {
    let Some(t) = cache.usable(mat.texture("emissive"))? else {
        return Ok(None);
    };
    let a = image::decode_top(&t, max_size)?;
    let total: u64 = a.pixels().map(|p| u64::from(*p[..3].iter().max().unwrap())).sum();
    Ok((total as f64 / (a.w * a.h).max(1) as f64 > 6.0).then_some(a))
}
