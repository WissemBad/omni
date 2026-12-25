//! What a texture is for, from the names Unreal projects give to parameters and files.

use std::sync::OnceLock;

use regex::Regex;

use crate::text::rx;

/// Role from a parameter or texture name (lower case, separators removed); first match wins.
const WORDS: [(&str, &str); 11] = [
    ("normal", "normal|nrm|nmap|bump"),
    (
        "orm",
        "occ.*rough|rough.*metal|metal.*rough|^orm|orm$|^arm$|arm$|aorm|^rma|rma$|^mra|mra$|packed|maskrgb",
    ),
    ("emissive", "emiss|emit|glow|illum"),
    ("rough", "rough|roug$|gloss"),
    ("metal", "metal"),
    ("ao", "ambientocclusion|occlusion|^ao$|cavity"),
    ("alpha", "opacity|alpha|transparen"),
    ("height", "height|displace|parallax"),
    ("spec", "specular|spec$"),
    ("mask", "mask|tint|colorid|id$"),
    (
        "base",
        "basecolor|base|albedo|diffuse|color|colour|tex|texture|main|skin|cloth",
    ),
];

rx!(rx_suffix, "_([A-Za-z]+)$");
rx!(rx_packed, "_([A-Za-z]{3})$");
rx!(rx_split, r"[_\s-]");
rx!(rx_flat, "[^a-z0-9]");

/// Role of the suffix of a texture name (`T_Rock_N`).
fn suffix(s: &str) -> Option<&'static str> {
    Some(match s {
        "d" | "bc" | "b" | "c" | "col" | "diff" | "a" | "albedo" | "basecolor" | "diffuse" | "color" => "base",
        "n" | "nm" | "nrm" | "normal" | "norm" => "normal",
        "orm" | "arm" | "rma" | "mra" | "mro" => "orm",
        "r" | "rough" | "roughness" => "rough",
        "m" | "metal" | "metallic" => "metal",
        "e" | "emissive" | "em" => "emissive",
        "ao" | "o" | "occlusion" => "ao",
        "mask" | "msk" => "mask",
        "op" | "opacity" | "alpha" => "alpha",
        "h" | "height" => "height",
        "s" | "spec" | "specular" => "spec",
        _ => return None,
    })
}

/// Role of a texture from its suffix, else the parameter name, else the last words of the texture name. `other` when
/// nothing tells (the caller may still promote it to the base colour).
pub fn role_of(param: &str, texture: &str, bc5: bool) -> &'static str {
    let or_normal = |r| if r == "base" && bc5 { "normal" } else { r };
    let leaf = texture.rsplit('/').next().unwrap_or("");
    let leaf = leaf.rsplit_once('.').map_or(leaf, |l| l.0);
    if let Some(r) = rx_suffix().captures(leaf).and_then(|m| suffix(&m[1].to_lowercase())) {
        return or_normal(r);
    }
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let all = R.get_or_init(|| WORDS.iter().map(|w| Regex::new(w.1).expect("valid pattern")).collect());
    let words: Vec<&str> = rx_split().split(leaf).filter(|w| !w.is_empty()).collect();
    let last = words.last().copied().unwrap_or("");
    let last2 = if words.len() > 1 {
        words[words.len() - 2..].concat()
    } else {
        String::new()
    };
    for text in [param, last, &last2] {
        let low = text.to_lowercase();
        let flat = rx_flat().replace_all(&low, "");
        if let Some(i) = all.iter().position(|r| !flat.is_empty() && r.is_match(&flat)) {
            return or_normal(WORDS[i].0);
        }
    }
    if bc5 {
        "normal"
    } else {
        "other"
    }
}

/// Channel order of a packed surface map, from its suffix.
pub fn packed_order(texture: &str) -> String {
    let named = rx_packed().captures(texture).map(|m| m[1].to_uppercase());
    named
        .filter(|s| ["ORM", "ARM", "RMA", "MRA", "MRO"].contains(&s.as_str()))
        .unwrap_or_else(|| "ORM".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_then_parameter_then_words() {
        assert_eq!(role_of("Whatever", "/Game/T_Rock_N", false), "normal");
        assert_eq!(role_of("", "/Game/T_Rock_D", true), "normal");
        assert_eq!(role_of("Base Color", "/Game/Rock", false), "base");
        assert_eq!(role_of("", "/Game/T_Wood_Occlusion_Rough_1", false), "rough");
        assert_eq!(role_of("", "/Game/T_WoodRoughness", false), "rough");
        assert_eq!(role_of("", "/Game/T_12", true), "normal");
        assert_eq!(
            (packed_order("/Game/T_X_MRA"), packed_order("/Game/T_X")),
            ("MRA".into(), "ORM".into())
        );
    }
}
