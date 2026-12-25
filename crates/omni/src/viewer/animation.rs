//! Animations of a compiled model: which sequences it can play (its own and those of the models it includes, such as
//! Garry's Mod's `m_anm`) and the bone transforms of one sequence, moved onto its skeleton.
//!
//! Bones are matched by name, rotations are applied on top of the model's own rest pose and positions follow the model's
//! proportions (only the pelvis moves, scaled by the height ratio).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{ensure, Context, Error, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use omni_formats::source_anim::{parse, sample as decode, Bone, Info, Sampled, Seq};
use serde_json::{json, Value};

use super::compiled::to_view;
use crate::targets::source::gmodanim;
use crate::text::round_to;

const PREFERRED: [&str; 5] = ["idle_all_01", "idle_all", "idle", "idle1", "idle_01"];
const LOOP: i32 = 0x0001;
const DELTA: i32 = 0x0004;
const HIDDEN: i32 = 0x0400;
/// Animations of a blend that are compared.
const MAX_BLENDS: usize = 64;

type Quat = [f64; 4];

fn mul(a: Quat, b: Quat) -> Quat {
    let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// The compiled files of a model.
pub struct Files {
    pub mdl: Vec<u8>,
    pub ani: Option<Vec<u8>>,
}

struct Library {
    id: String,
    label: String,
    files: Files,
    info: Info,
}

/// The model's own animations, then those of the models it includes.
fn libraries(files: Files, addon: &Path, label: &str, depth: usize, out: &mut Vec<Library>) -> Result<()> {
    let info = parse(&files.mdl).map_err(Error::msg)?;
    let includes = info.includes.clone();
    out.push(Library {
        id: if depth == 0 { "self".into() } else { label.into() },
        label: label.into(),
        files,
        info,
    });
    if depth < 2 {
        for name in includes {
            if let Some((mdl, ani)) = gmodanim::load(&name, Some(addon)) {
                let label = name.rsplit(['/', '\\']).next().unwrap_or(&name);
                libraries(Files { mdl, ani }, addon, label, depth + 1, out)?;
            }
        }
    }
    Ok(())
}

fn open(files: Files, addon: &Path) -> Result<Vec<Library>> {
    let mut out = Vec::new();
    libraries(files, addon, "Modèle", 0, &mut out)?;
    Ok(out)
}

fn playable(s: &Seq) -> bool {
    s.anim >= 0 && s.frames >= 1 && s.flags & (DELTA | HIDDEN) == 0 && s.anim_flags & DELTA == 0
}

/// Per source the playable sequences, and the one to start with.
pub fn catalog(files: Files, addon: &Path) -> Result<Value> {
    let all = open(files, addon)?;
    let mut default = Value::Null;
    let mut sources = Vec::new();
    for l in &all {
        let usable = !l.info.needs_ani || l.files.ani.is_some();
        let seqs: Vec<(usize, &Seq)> = l
            .info
            .seqs
            .iter()
            .enumerate()
            .filter(|(_, s)| usable && playable(s))
            .collect();
        if default.is_null() {
            let hit = PREFERRED.iter().find_map(|p| seqs.iter().find(|(_, s)| s.name == *p));
            default = hit.map_or(Value::Null, |(i, _)| json!({"source": l.id, "index": i}));
        }
        let row = |(i, s): &(usize, &Seq)| {
            let fps = f64::from(s.fps);
            let seconds = if fps != 0.0 && s.blends <= 1 {
                round_to(f64::from(s.frames) / fps, 2)
            } else {
                0.0
            };
            json!({"index": i, "name": s.name, "activity": s.activity, "frames": s.frames, "fps": round_to(fps, 2),
                   "loop": s.flags & LOOP != 0, "seconds": seconds})
        };
        let rows: Vec<Value> = seqs.iter().map(row).collect();
        sources.push(json!({"id": l.id, "label": l.label, "available": usable, "sequences": rows}));
    }
    Ok(json!({"sources": sources, "default": default, "bones": all[0].info.bones.len()}))
}

/// A movement sequence blends several animations (a walk's centre blend is the character standing still): play the one
/// that moves the most.
fn liveliest(l: &Library, seq: &Seq) -> Result<Sampled> {
    let mut anims: Vec<usize> = Vec::new();
    for a in seq.blend_anims.iter().filter_map(|a| usize::try_from(*a).ok()) {
        if a < l.info.anims && !anims.contains(&a) {
            anims.push(a);
        }
    }
    if anims.is_empty() {
        anims.push(seq.anim as usize);
    }
    let motion = |s: &Sampled| {
        let frame = s.bones * 7;
        let moved = |(i, v): (usize, &f32)| {
            if i % 7 >= 3 {
                f64::from((v - s.data[i]).abs())
            } else {
                0.0
            }
        };
        s.data.iter().skip(frame).enumerate().map(moved).sum::<f64>()
    };
    let mut best: Option<(f64, Sampled)> = None;
    for a in anims.into_iter().take(MAX_BLENDS) {
        let Ok(s) = decode(&l.files.mdl, l.files.ani.as_deref(), a) else {
            continue;
        };
        let m = motion(&s);
        if best.as_ref().is_none_or(|b| m > b.0) {
            best = Some((m, s));
        }
    }
    Ok(best.context("animation illisible")?.1)
}

/// Rest pose of a bone.
fn rest(b: &Bone) -> ([f64; 3], Quat) {
    (b.pos.map(f64::from), b.quat.map(f64::from))
}

fn low_names(bones: &[Bone]) -> HashMap<String, usize> {
    bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.to_lowercase(), i))
        .collect()
}

fn same_skeleton(a: &[Bone], b: &[Bone]) -> bool {
    let close = |x: &f32, y: &f32| f64::from(x - y).abs() <= 1e-3 + 1e-5 * f64::from(y.abs());
    let bone = |(a, b): (&Bone, &Bone)| {
        a.name.eq_ignore_ascii_case(&b.name) && a.pos.iter().zip(&b.pos).all(|(x, y)| close(x, y))
    };
    a.len() == b.len() && a.iter().zip(b).all(bone)
}

/// How a bone of the shown model follows an animation.
enum Follow {
    /// Keeps its rest pose.
    Rest,
    /// Takes the transform of this bone as it is.
    Same(usize),
    /// Turns like this bone.
    Turn(usize),
}

fn follow(target: &[Bone], source: &[Bone]) -> Vec<Follow> {
    let same = same_skeleton(target, source);
    let names = low_names(source);
    let one = |b: &Bone| match names.get(&b.name.to_lowercase()) {
        None => Follow::Rest,
        Some(j) if same => Follow::Same(*j),
        Some(j) => Follow::Turn(*j),
    };
    target.iter().map(one).collect()
}

/// The transforms of every bone of the model for one sequence, frame by frame: position (metres, Y up) and quaternion,
/// 32-bit floats.
pub fn sample(files: Files, addon: &Path, source: &str, index: usize) -> Result<Value> {
    let all = open(files, addon)?;
    let own = source == "self";
    let l = all
        .iter()
        .find(|l| l.id == source)
        .with_context(|| format!("source d’animation inconnue : {source}"))?;
    let seq = l
        .info
        .seqs
        .get(index)
        .filter(|s| playable(s))
        .context("séquence inconnue ou non jouable")?;
    let raw = liveliest(l, seq)?;
    let (target, moving) = (&all[0].info.bones, &l.info.bones);
    ensure!(raw.bones == moving.len(), "animation illisible");
    let plan = if own {
        (0..target.len()).map(Follow::Same).collect()
    } else {
        follow(target, moving)
    };
    // a taller model has a higher pelvis
    let scale = target.iter().find(|b| b.parent < 0).and_then(|root| {
        let j = *low_names(moving).get(&root.name.to_lowercase())?;
        let height = f64::from(moving[j].pos[2]);
        (height.abs() > 1e-3).then(|| f64::from(root.pos[2]) / height)
    });
    let scale = scale.unwrap_or(1.0);

    let mut data: Vec<u8> = Vec::with_capacity(raw.frames * target.len() * 28);
    for f in 0..raw.frames {
        let at = |j: usize| {
            let v = &raw.data[(f * raw.bones + j) * 7..][..7];
            (
                [0, 1, 2].map(|k| f64::from(v[k])),
                [3, 4, 5, 6].map(|k| f64::from(v[k])),
            )
        };
        for (b, how) in target.iter().zip(&plan) {
            let (mut pos, mut quat) = rest(b);
            match how {
                Follow::Rest => {}
                Follow::Same(j) => (pos, quat) = at(*j),
                Follow::Turn(j) => {
                    let ((from_pos, from_quat), (p, q)) = (rest(&moving[*j]), at(*j));
                    let [x, y, z, w] = from_quat;
                    quat = mul(quat, mul([-x, -y, -z, w], q));
                    if b.parent < 0 {
                        pos = [0, 1, 2].map(|k| pos[k] + (p[k] - from_pos[k]) * scale);
                    }
                }
            }
            let length = quat.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-9);
            let [x, y, z, w] = quat.map(|v| v / length);
            for v in to_view(pos).into_iter().chain([x, z, -y, w]) {
                data.extend((v as f32).to_le_bytes());
            }
        }
    }
    let fps = [seq.fps, raw.fps].into_iter().find(|f| *f != 0.0).unwrap_or(30.0);
    Ok(json!({
        "frames": raw.frames, "fps": fps, "loop": seq.flags & LOOP != 0, "bones": target.len(),
        "names": target.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), "name": seq.name,
        "data": BASE64_STANDARD.encode(data),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bone(name: &str, parent: i32, z: f32) -> Bone {
        Bone {
            name: name.into(),
            parent,
            pos: [0.0, 0.0, z],
            quat: [0.0, 0.0, 0.0, 1.0],
            rot: [0.0; 3],
            posscale: [0.0; 3],
            rotscale: [0.0; 3],
        }
    }

    #[test]
    fn bones_are_matched_by_name() {
        let a = [bone("Pelvis", -1, 10.0), bone("tail", 0, 1.0)];
        let b = [bone("spine", -1, 1.0), bone("pelvis", -1, 20.0)];
        let plan = follow(&a, &b);
        assert!(matches!(plan[0], Follow::Turn(1)) && matches!(plan[1], Follow::Rest));
        assert!(matches!(follow(&a, &a)[1], Follow::Same(1)));
    }

    #[test]
    fn quaternions_multiply() {
        let h = 0.5f64.sqrt();
        let half = mul([0.0, 0.0, h, h], [0.0, 0.0, h, h]);
        assert!((half[2] - 1.0).abs() < 1e-12 && half[3].abs() < 1e-12);
    }
}
