//! Texture slot -> render role for the materials of Glacier games.
//!
//! Two slot generations exist in the MATI files:
//!
//! * "named" slots (`mapTex_Basecolor` / `mapTex_SRM` / `mapTex_Normal` ...) are explicit.
//! * "generic" slots (`mapTexture2D_01` ...) depend on the material class and are better identified from the referenced
//!   texture's own name (`diffuse_b.tex`, `specular_a.tex` ...) or its type annotation (`(asnormalmap)`,
//!   `(ascompoundnormal)`), then from the slot default.
//!
//! Unresolved slots are returned as role `other` and listed in the report so this table can grow.

use crate::text::rx;

fn named(slot: &str) -> Option<&'static str> {
    Some(match slot {
        "maptex_basecolor" | "maprad_tex_basecolor" | "mapred_tex_basecolor" | "mapbasecolortexture" => "base",
        "maptex_srm" | "mapred_tex_srm" => "srm",
        "maptex_normal" | "mapred_tex_normal" => "normal",
        "maptex_emissive" => "emissive",
        "maptex_detail" | "mapred_tex_detail" => "detail",
        "maptex_micronormal" | "mapmicrobumptexture" => "detail_normal",
        "maptex_translucency" => "translucency",
        "maptexture2dheightmap_01" => "height",
        // hair / cloth simulation inputs: BC5 like normal maps, but not surface normals (wind noise, strand flow)
        s if ignored(s) => "other",
        _ => return None,
    })
}

/// Slots the converter deliberately leaves out (they are not unknown: the report must not count them).
pub fn ignored(slot: &str) -> bool {
    matches!(slot, "mapwindheight" | "mapwindnormal" | "mapdirectiontexture")
}

/// Defaults of the generic scheme.
fn generic(slot: &str, family: &str) -> Option<&'static str> {
    Some(match (slot, family) {
        // colour-mask materials keep a grey albedo in slot 03 and the tint mask in 04
        ("maptexture2d_03", "colormask") => "base",
        ("maptexture2d_01", _) => "base",
        ("maptexture2dnormal_01", _) => "normal",
        ("maptexture2d_03" | "maptexture2dlinear_01", _) => "spec",
        ("maptexture2d_02" | "maptexture2d_04", _) => "mask",
        ("maptexture2dcompoundnormal_01" | "maptexture2dcompoundnormal_02", _) => "detail_normal",
        _ => return None,
    })
}

/// Start of a texture's file name -> role.
const LEAVES: [(&[&str], &str); 9] = [
    (&["diffuse", "albedo", "basecolor", "color", "colour"], "base"),
    (&["normal", "nrm", "nm"], "normal"),
    (&["srm"], "srm"),
    (&["specular", "spec", "gloss"], "spec"),
    (&["emissive", "emission", "glow", "illum"], "emissive"),
    (&["mask", "gradient"], "mask"),
    (&["detail"], "detail"),
    (&["height", "disp", "bump"], "height"),
    (&["opacity", "alpha"], "alpha"),
];

/// What a packed map keeps in one channel, from the word the class uses for it.
fn channel(word: &str) -> char {
    match word.to_lowercase().as_str() {
        "specularlevel" | "specular" | "spec" => 'S',
        "roughness" => 'R',
        "gloss" | "glossiness" => 'G',
        "metal" | "metallic" | "metalness" => 'M',
        "ao" | "occlusion" | "ambientocclusion" => 'O',
        "emissive" => 'E',
        "colormask" => 'C',
        _ => '_', // SpecularCavity, RoughnessGrease: modulators
    }
}

rx!(rx_channel, r"(?:^map|_)([RGBA])_+([A-Za-z]+)");
rx!(rx_ao, r"(^map|_)ao(_|$)");
rx!(rx_layer, r"^map[a-z0-9]+(?:_[a-z0-9]+)*?_tex_");
rx!(rx_annotation, r"\(as([a-z]+)\)");
rx!(rx_leaf, r"\?/([^/\]]+?)\.tex");

/// Channel layout of a packed surface map, from the name its class gives the slot
/// (`mapSpecular_R_SpecularLevel_G_Roughness_B_Metallic` -> `SRM_`, `mapR_Specular_G_Gloss_B_Emissive` -> `SGE_`,
/// `mapSpecular_R_Metal_G_Roughness_B_AO` -> `MRO_`): one letter per RGBA channel among S specular level, R roughness,
/// G gloss, M metallic, O occlusion, E emissive, C colour mask, `_` anything else. Empty when the name describes no
/// specular, roughness/gloss or metal channel.
pub fn packed_channels(meaning: &str) -> String {
    let mut out = ['_'; 4];
    for c in rx_channel().captures_iter(meaning) {
        if let Some(i) = "RGBA".find(&c[1]) {
            out[i] = channel(&c[2]);
        }
    }
    let known = ['S', 'R', 'G', 'M'].iter().filter(|c| out.contains(c)).count();
    if known >= 2 {
        out.iter().collect()
    } else {
        String::new()
    }
}

/// Role of a texture from what its material class calls the slot (`mapSpecular`, `mapEmissive`,
/// `mapSpecular_R_SpecularLevel_G_Roughness_B_Metallic`...): the class is the authority for the generic slot names,
/// whose meaning changes from one class to the next.
fn semantic(slot: &str, meaning: &str) -> &'static str {
    let s = meaning.to_lowercase();
    let has = |w: &str| s.contains(w);
    if !packed_channels(meaning).is_empty() {
        "srm"
    } else if slot.to_lowercase().contains("compoundnormal") && has("detail") {
        "detail_normal"
    } else if s.starts_with("mapdetail") {
        // tiled detail layers: DetailNormal, DetailR_BaseColorG_Dirt...
        if has("normal") {
            "detail_normal"
        } else {
            "detail"
        }
    } else if has("normal") && !has("detail") {
        "normal"
    } else if has("specularocclusion") {
        "other"
    } else if has("diffuseid") {
        "mask"
    } else if has("basecolor") || has("diffuse") || has("albedo") {
        "base" // before the height and alpha a colour map may carry in A
    } else if has("mask") || has("lut") {
        "mask"
    } else if has("emissive") || has("emmisve") {
        "emissive"
    } else if has("translucen") {
        "translucency"
    } else if has("height") && !has("wind") {
        "height"
    } else if has("detail") {
        "detail"
    } else if rx_ao().is_match(&s) || (has("occlusion") && !has("spec")) {
        "ao"
    } else if has("specular") {
        "spec"
    } else if has("alpha") || has("opacity") {
        "alpha"
    } else {
        "other"
    }
}

/// Family of a material class, from its name.
pub fn class_family(class: &str) -> &'static str {
    let c = class.to_lowercase();
    [
        "colormask",
        "hardalpha",
        "glass",
        "skin",
        "fabric",
        "decal",
        "foliage",
        "relief",
        "zmapped",
        "detail",
    ]
    .into_iter()
    .find(|k| c.contains(k))
    .unwrap_or("basic")
}

/// Explicit slot names first, then what the material class calls the slot (`meaning`, read from the class itself),
/// then the texture's own file name (diffuse_a / specular_a / normal_a ...), then the slot position.
pub fn resolve(slot: &str, family: &str, texture: &str, fmt: &str, meaning: &str) -> &'static str {
    let low = slot.to_lowercase();
    let s = rx_layer().replace(&low, "maptex_"); // mapRED_Tex_SRM, mapGREEN_DIRT_Tex_Basecolor ...
    if let Some(r) = named(&s) {
        return r;
    }
    if !meaning.is_empty() {
        return semantic(slot, meaning);
    }
    match rx_annotation().captures(texture).as_ref().map(|m| &m[1]) {
        Some("normalmap") => return "normal",
        Some("compoundnormal") => return "detail_normal",
        _ => {}
    }
    if let Some(leaf) = rx_leaf().captures(texture).map(|m| m[1].to_lowercase()) {
        if !leaf.starts_with("default") {
            let hit = |l: &&(&[&str], &str)| l.0.iter().any(|p| leaf.starts_with(p));
            if let Some((_, role)) = LEAVES.iter().find(hit) {
                return role;
            }
        }
    }
    if let Some(r) = generic(&s, family) {
        return r;
    }
    if fmt == "BC5" || (s.contains("normal") && !s.contains("micro")) {
        return "normal";
    }
    "other"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_class_beats_the_texture_file_name() {
        // slot 04 of a basic material is the emissive map even when the placeholder texture is called diffuse_a
        let leaf = "[assembly:/constants/color_black.texture?/diffuse_a.tex](ascolormap).tex";
        for (slot, family, tex, meaning, role) in [
            ("mapTexture2D_04", "basic", leaf, "mapEmissive", "emissive"),
            ("mapTexture2D_04", "basic", leaf, "", "base"),
            ("mapTexture2D_03", "basic", "", "mapSpecular", "spec"),
            ("mapTexture2D_02", "colormask", "", "mapRGB_Mask", "mask"),
            (
                "mapTexture2DLinear_01",
                "basic",
                "",
                "mapSpecular_R_SpecularLevel_G_Roughness_B_Metallic",
                "srm",
            ),
            (
                "mapTexture2DCompoundNormal_01",
                "basic",
                "",
                "mapDetail",
                "detail_normal",
            ),
            ("mapTexture2D_01", "basic", "", "mapDiffuse_A_SpecOcclusion", "base"),
            ("mapTexture2D_02", "basic", "", "mapImperfect_Details_Mask", "mask"),
            ("mapTexture2D_02", "basic", "", "mapBrokenGlassUVOffset", "other"),
            ("mapTex_Basecolor", "basic", "", "mapDiffuse", "base"),
            ("mapGREEN_DIRT_Tex_Basecolor", "basic", "", "", "base"),
            ("mapTexture2D_03", "colormask", "", "", "base"),
        ] {
            assert_eq!(resolve(slot, family, tex, "", meaning), role, "{slot} {meaning}");
        }
        assert_eq!(resolve("mapSomething", "basic", "", "BC5", ""), "normal");
    }

    #[test]
    fn packed_maps_say_what_each_channel_holds() {
        for (name, layout) in [
            ("mapSpecular_R_SpecularLevel_G_Roughness_B_Metallic", "SRM_"),
            ("mapR_Specular_G_Gloss_B_Emissive", "SGE_"),
            ("mapSpecular_R_Metal_G_Roughness_B_AO", "MRO_"),
            ("mapSpecular", ""),
        ] {
            assert_eq!(packed_channels(name), layout);
        }
    }
}
