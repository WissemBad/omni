//! Recognises the humanoid bones of any skeleton and gives them the canonical names the playermodel builder knows.
//!
//! [`valve_name`] maps one naming (`root`, `spine_02`, `L_shoulder`, `L_index_1`...) onto ValveBiped. Games name their
//! bones in many ways: Unreal's mannequin (`upperarm_l`), Mixamo (`mixamorig:LeftArm`), 3ds Max Biped (`Bip01 L UpperArm`)
//! and CAT (`Dwarf_LUpperarm`, `Base-HumanLDigit11`), Rigify (`upper_arm.L`)... [`canonical_names`] returns, for every
//! bone, its canonical name when it plays a humanoid role, else its own name (kept unique). Side comes from the name, role
//! from keywords, and the chains (spine, fingers) from the hierarchy.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::geom::rint;
use crate::text::rx;

/// Glacier bone -> ValveBiped suffix. Matched by joint height, not by name: Glacier's spine_02/03/04 sit where
/// ValveBiped's Spine/Spine1/Spine2 do (spine_01 coincides with the pelvis; Valve's upper-chest Spine4 has no Glacier
/// counterpart and stays unweighted).
const CENTER: [(&str, &str); 6] = [
    ("root", "Pelvis"),
    ("spine_02", "Spine"),
    ("spine_03", "Spine1"),
    ("spine_04", "Spine2"),
    ("neck_01", "Neck1"),
    ("head", "Head1"),
];
const SIDED: [(&str, &str); 23] = [
    ("clavicle", "Clavicle"),
    ("shoulder", "UpperArm"),
    ("elbow", "Forearm"),
    ("wrist", "Hand"),
    ("femur", "Thigh"),
    ("knee", "Calf"),
    ("ankle", "Foot"),
    ("ball", "Toe0"),
    ("thumb_0", "Finger0"),
    ("thumb_1", "Finger01"),
    ("thumb_2", "Finger02"),
    ("index_1", "Finger1"),
    ("index_2", "Finger11"),
    ("index_3", "Finger12"),
    ("middle_1", "Finger2"),
    ("middle_2", "Finger21"),
    ("middle_3", "Finger22"),
    ("ring_1", "Finger3"),
    ("ring_2", "Finger31"),
    ("ring_3", "Finger32"),
    ("little_1", "Finger4"),
    ("little_2", "Finger41"),
    ("little_3", "Finger42"),
];

/// ValveBiped bone played by a bone of the character.
pub fn valve_name(bone: &str) -> Option<String> {
    let of = |table: &[(&str, &'static str)], n: &str| table.iter().find(|b| b.0 == n).map(|b| b.1);
    if let Some(v) = of(&CENTER, bone) {
        return Some(format!("ValveBiped.Bip01_{v}"));
    }
    let (side, rest) = bone.split_once('_').filter(|(s, _)| *s == "L" || *s == "R")?;
    of(&SIDED, rest).map(|v| format!("ValveBiped.Bip01_{side}_{v}"))
}

/// Keywords of each role, tried in order on the side-stripped, lower-case name.
const ROLES: [(&str, &str); 14] = [
    (
        "platform",
        "platform|ik_|_ik|ikfoot|ikhand|pole|target|twist|roll|helper|corrective|socket|attach|weapon|prop",
    ),
    ("finger", "thumb|index|middle|ring|pinky|little|digit|finger"),
    ("toe", "toe|ball"),
    ("foot", "foot|ankle"),
    ("calf", "calf|shin|lowerleg|knee|^leg$|leg_?low"),
    ("thigh", "thigh|upleg|upperleg|femur|^leg_?up|^hip$"),
    ("hand", "hand|wrist|palm"),
    ("forearm", "forearm|lowerarm|elbow|^arm_?low"),
    ("upperarm", "upperarm|uparm|^arm$|^arm_?up|^upper_?arm|^shoulder_?arm"),
    ("clavicle", "clavicle|collar|^shoulder$"),
    ("head", r"^head$|^head_?\d*$|headtop"),
    ("neck", "neck"),
    ("spine", "spine|chest|ribcage|torso|^back|abdomen|waist"),
    ("pelvis", "pelvis|^hips?$|^root_?hips|^bip01$"),
];
const FINGERS: [(&str, &str); 6] = [
    ("thumb", "thumb"),
    ("index", "index"),
    ("middle", "middle"),
    ("ring", "ring"),
    ("pinky", "little"),
    ("little", "little"),
];
const DIGITS: [&str; 5] = ["thumb", "index", "middle", "ring", "little"];
/// Roles whose side can be read from the position when the name does not tell it.
const LIMBS: [&str; 9] = [
    "clavicle", "upperarm", "forearm", "hand", "thigh", "calf", "foot", "toe", "finger",
];
const EDGES: [char; 5] = ['_', ' ', '.', ':', '-'];

rx!(rx_end, "(?i)(_end|nub)$");
rx!(rx_other, "[^a-z0-9_]");
rx!(rx_eye, r"^eye\d*$");

fn patterns<'a>(all: &'static OnceLock<Vec<Regex>>, list: impl Fn() -> Vec<String>) -> &'a [Regex] {
    all.get_or_init(|| list().iter().map(|p| Regex::new(p).expect("valid pattern")).collect())
}

/// Prefix shared by the bone names ("Dwarf_", "Base-Human", "mixamorig:", "Bip01 "), stripped before matching.
fn common_prefix(names: &[String]) -> &str {
    let (Some(first), Some(last)) = (names.iter().min(), names.iter().max()) else {
        return "";
    };
    if names.len() < 3 {
        return "";
    }
    let same = first.char_indices().zip(last.chars()).find(|((_, a), b)| a != b);
    match same {
        Some(((i, _), _)) => &first[..i],
        None => first,
    }
}

/// (side 'L'/'R'/'', name without the side marker)
fn side(raw: &str) -> (&'static str, String) {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    const PER_SIDE: usize = 7;
    let all = patterns(&R, || {
        // "LeftArm", "left_arm", "arm_left", "ArmLeft" (not "BeltTieLeft01": a side word inside a name is kept)
        let mut out = vec!["(?i)(^left|left$)".to_string(), "(?i)(^right|right$)".into()];
        for s in ["L", "R"] {
            let low = s.to_lowercase();
            out.extend([
                format!(r"^({s})[A-Z0-9_\s.]"),
                format!(r"((?:^|[_\s.:-]){s})[A-Z]"),
                format!(r"([_\s.]{s}[_\s.])"),
                format!(r"([_\s.]{s}$)"),
                format!(r"([_\s.]{low}$)"),
                format!("[a-z]({s})[A-Z][a-z]"),
                format!("[a-z0-9]({s})$"),
            ]);
        }
        out
    });
    for (i, r) in all.iter().enumerate() {
        if let Some(m) = r.captures(raw).and_then(|m| m.get(1)) {
            let left = i == 0 || (2..2 + PER_SIDE).contains(&i);
            let core = format!("{}{}", &raw[..m.start()], &raw[m.end()..]);
            return (if left { "L" } else { "R" }, core.trim_matches(EDGES).into());
        }
    }
    ("", raw.into())
}

fn role(core: &str) -> &'static str {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let all = patterns(&R, || ROLES.iter().map(|r| r.1.to_string()).collect());
    let low = core.to_lowercase().replace(' ', "_");
    let c = rx_other().replace_all(&low, "");
    all.iter().position(|r| r.is_match(&c)).map_or("", |i| ROLES[i].0)
}

struct Bone {
    side: &'static str,
    core: String,
    role: &'static str,
}

/// Canonical (Glacier-style) name of every humanoid bone; the others keep their name. `x`: bind-pose position of the
/// joints across the body (left is negative), used to tell the side when the name does not.
pub fn canonical_names(names: &[String], parents: &[i64], x: Option<&[f64]>) -> Vec<String> {
    let n = names.len();
    let prefix = common_prefix(names);
    let mut info: Vec<Bone> = names
        .iter()
        .map(|name| {
            let raw = name.strip_prefix(prefix).unwrap_or(name).trim_matches(EDGES);
            let base = rx_end().replace(raw, "");
            let (side, core) = side(&base);
            let role = if rx_end().is_match(raw) { "end" } else { role(&core) };
            Bone { side, core, role }
        })
        .collect();
    if let Some(x) = x {
        for (b, x) in info.iter_mut().zip(x) {
            if b.side.is_empty() && LIMBS.contains(&b.role) && x.abs() > 1e-4 {
                b.side = if *x < 0.0 { "L" } else { "R" };
            }
        }
    }
    let info = info;
    let parent = |i: usize| usize::try_from(parents[i]).ok().filter(|p| *p < n);
    // (bounded: a damaged file may hold a loop)
    let above = |i: usize| std::iter::successors(parent(i), |p| parent(*p)).take(n);
    let under = |i: usize, role: &str| above(i).any(|p| info[p].role == role);
    let first = |role: &str| info.iter().position(|b| b.role == role);

    let mut out = names.to_vec();
    let mut used: HashSet<String> = HashSet::new();
    let mut give = |out: &mut Vec<String>, i: usize, name: String| {
        if used.insert(name.clone()) {
            out[i] = name;
        }
    };

    // pelvis: the first bone with that role (top-most), else the parent of both thighs
    let pelvis = first("pelvis").or_else(|| parent(first("thigh")?));
    if let Some(i) = pelvis {
        give(&mut out, i, "root".into());
    }
    for (i, b) in info.iter().enumerate().filter(|b| !b.1.side.is_empty()) {
        let limb = match b.role {
            "clavicle" => "clavicle",
            "upperarm" if !under(i, "upperarm") => "shoulder",
            "forearm" => "elbow",
            "hand" => "wrist",
            "thigh" => "femur",
            "calf" => "knee",
            "foot" => "ankle",
            "toe" if !under(i, "toe") => "ball",
            "finger" if under(i, "foot") && !under(i, "finger") => "ball", // CAT toes are "digits" under the foot
            _ => continue,
        };
        give(&mut out, i, format!("{}_{limb}", b.side));
    }
    // fingers: name keyword, or CAT/Biped digit numbers (Digit<finger><segment>), else order under the hand
    for (i, b) in info.iter().enumerate() {
        if b.role != "finger" || b.side.is_empty() || under(i, "foot") {
            continue;
        }
        let low = b.core.to_lowercase();
        let digits: Vec<i64> = low.chars().filter_map(|c| c.to_digit(10)).map(i64::from).collect();
        let named = FINGERS.iter().find(|f| low.contains(f.0)).map(|f| f.1);
        let (finger, seg) = match (named, digits.first()) {
            (Some(f), _) => (f, None),
            (None, Some(d)) if low.contains("digit") => (DIGITS[(*d).clamp(1, 5) as usize - 1], digits.get(1).copied()),
            _ => continue,
        };
        // segment = depth in its own finger chain
        let depth = || 1 + above(i).take_while(|p| info[*p].role == "finger").count() as i64;
        let seg = seg.unwrap_or_else(depth);
        let seg = if finger == "thumb" { seg - 1 } else { seg };
        give(&mut out, i, format!("{}_{finger}_{seg}", b.side));
    }
    // spine: the chain from the pelvis up to the bone carrying the clavicles; three evenly spread joints
    let clavicle = out.iter().position(|b| b == "L_clavicle");
    let mut chain: Vec<usize> = clavicle
        .into_iter()
        .flat_map(above)
        .take_while(|p| Some(*p) != pelvis)
        .collect();
    chain.reverse();
    if chain.is_empty() {
        chain = (0..n).filter(|i| info[*i].role == "spine").collect();
    }
    if !chain.is_empty() {
        let mut picks: Vec<usize> = (0..3)
            .map(|k| rint((k * (chain.len() - 1)) as f64 / 2.0) as usize)
            .collect();
        picks.dedup();
        let joints = ["spine_02", "spine_03", "spine_04"];
        for (at, joint) in picks.iter().zip(&joints[3 - picks.len()..]) {
            give(&mut out, chain[*at], joint.to_string());
        }
    }
    for (role, name) in [("neck", "neck_01"), ("head", "head")] {
        if let Some(i) = first(role) {
            give(&mut out, i, name.into());
        }
    }
    // eyes (eye position of the player model)
    for (i, b) in info.iter().enumerate() {
        if !b.side.is_empty() && rx_eye().is_match(&b.core.to_lowercase()) {
            give(&mut out, i, format!("{}_eye", b.side));
        }
    }
    // "_end" markers follow their bone's new name (tip direction of fingers and toes)
    for i in (0..n).filter(|i| info[*i].role == "end") {
        if let Some(p) = parent(i).filter(|p| out[*p] != names[*p]) {
            let name = format!("{}_end", out[p]);
            give(&mut out, i, name);
        }
    }
    // keep the other names unique against the canonical ones
    let given: Vec<bool> = out.iter().zip(names).map(|(a, b)| a != b).collect();
    let mut seen: HashSet<String> = out.iter().zip(&given).filter(|g| *g.1).map(|g| g.0.clone()).collect();
    for i in (0..n).filter(|i| !given[*i]) {
        if seen.contains(&out[i]) {
            out[i] = format!("{}_{i}", out[i]);
        }
        seen.insert(out[i].clone());
    }
    out
}

pub fn is_humanoid(canon: &[String]) -> bool {
    ["root", "L_femur", "R_femur", "L_shoulder", "R_shoulder", "head"]
        .iter()
        .all(|b| canon.iter().any(|c| c == b))
}
