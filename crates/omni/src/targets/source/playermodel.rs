//! Garry's Mod player models from skinned characters ("proportion trick").
//!
//! The character keeps its OWN skeleton, proportions and skin weights. Its rig is mapped bone by bone onto ValveBiped
//! (the skeleton of the stock player models, `models/player/group01/male_01.mdl` by default), so that GMod's animation
//! set (`m_anm.mdl` / `f_anm.mdl`, included at compile time) drives it:
//!
//! 1. [`Fitted::pose`]: the character's skeleton is posed (forward kinematics, bone lengths unchanged) so that its limb
//!    segments point like the ValveBiped reference pose; the mesh follows by linear-blend skinning with its own weights.
//! 2. [`Fitted::shape`]: a ValveBiped skeleton whose bones keep the reference orientations but sit on the character's
//!    posed joints. The mesh is bound to it (weights folded onto the ValveBiped bones).
//! 3. QC: the reference skeleton and this proportions skeleton are compiled as a "subtract" delta played "predelta
//!    autoplay": every stock animation then plays with the character's bone offsets instead of the stock ones, i.e.
//!    exactly the same motion on the character's own proportions.
//!
//! The template also provides hitboxes (refitted to the mesh), attachments, IK chains and ragdoll constraints. Character
//! bones with no ValveBiped equivalent (twists, face, correctives, cloth) give their weights to the closest mapped
//! ancestor.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Error, Result};
use indexmap::IndexMap;
use omni_formats::{lbs, skin, smd};

use super::hull::hull;
use super::humanoid::valve_name;
use super::mdlread::{self, quat_to_mat, world_transforms, Mdl};
use super::vpk;
use crate::config::Config;
use crate::files;
use crate::geom::{apply, inverse, mul4, origin, IDENTITY, M4};
use crate::ir::{Rig, SubMesh};
use crate::text::{general, latin1, rx};

/// studiomdl: at most 3 bone weights per vertex.
const MAX_LINKS: usize = 3;
pub const UNITS_PER_METER: f64 = super::build::UNITS_PER_METER;
const BIP: &str = "ValveBiped.Bip01_";
/// Weight of a ragdoll (kg).
const MASS: f64 = 90.0;
const USED_BY_BONE_MERGE: i32 = 0x0004_0000;

type V3 = [f64; 3];
type M3 = [[f64; 3]; 3];
/// `"key" "value"` pairs of a ragdoll section.
type Keys = HashMap<String, String>;

/// Decides the skeleton and the animation set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Body {
    #[default]
    Male,
    Female,
}

impl Body {
    pub fn parse(s: &str) -> Body {
        if s.starts_with("fem") {
            Body::Female
        } else {
            Body::Male
        }
    }
    /// (stock player model, animations it includes)
    fn stock(self) -> (&'static str, &'static str) {
        match self {
            Body::Male => ("models/player/group01/male_01", "m_anm.mdl"),
            Body::Female => ("models/player/group01/female_01", "f_anm.mdl"),
        }
    }
}

// ---- template ------------------------------------------------------------------------------------------------
pub struct Template {
    pub mdl: Mdl,
    /// Bone-to-model matrices (Source units).
    pub world: Vec<M4>,
    pub animations: &'static str,
    solids: Vec<Keys>,
    constraints: Vec<Keys>,
    edit: Keys,
}

rx!(rx_section, r"(?s)(\w+) \{(.*?)\}");
rx!(rx_pair, r#""(\w+)" "([^"]*)""#);

impl Template {
    pub fn load(cfg: &Config, body: Body) -> Result<Template> {
        let (stem, animations) = body.stock();
        let file = cfg.gmod.join("garrysmod").join("garrysmod_dir.vpk");
        let names = [".mdl", ".phy"].map(|e| format!("{stem}{e}"));
        let read = vpk::read(&file, &names).with_context(|| format!("Garry's Mod : {}", file.display()))?;
        let [mdl, phy] = <[_; 2]>::try_from(read).unwrap_or_default();
        let missing = || format!("{stem} est absent de {}", file.display());
        Template::parse(&mdl.with_context(missing)?, &phy.with_context(missing)?, animations)
    }

    pub fn parse(mdl: &[u8], phy: &[u8], animations: &'static str) -> Result<Template> {
        let mdl = mdlread::read(mdl)?;
        let mut t = Template {
            world: world_transforms(&mdl.bones),
            mdl,
            animations,
            solids: Vec::new(),
            constraints: Vec::new(),
            edit: Keys::new(),
        };
        let start = phy.windows(7).position(|w| w == b"solid {").unwrap_or(phy.len());
        let text = latin1(&phy[start..]);
        for c in rx_section().captures_iter(&text) {
            let keys = rx_pair()
                .captures_iter(&c[2])
                .map(|k| (k[1].to_string(), k[2].to_string()))
                .collect();
            match &c[1] {
                "solid" => t.solids.push(keys),
                "ragdollconstraint" => t.constraints.push(keys),
                "editparams" => t.edit = keys,
                _ => {}
            }
        }
        Ok(t)
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.mdl.bones.iter().position(|b| b.name == name)
    }

    /// A ValveBiped bone by the end of its name.
    fn bone(&self, end: &str) -> Result<usize> {
        self.find(&format!("{BIP}{end}"))
            .with_context(|| format!("squelette de référence sans {BIP}{end}"))
    }

    /// Bone -> closest ancestor-or-self in `keep` (pelvis when none).
    fn owners(&self, keep: &HashSet<usize>) -> Result<Vec<usize>> {
        let pelvis = self.bone("Pelvis")?;
        let up = |i: usize| usize::try_from(self.mdl.bones[i].parent).ok();
        let closest = |i| std::iter::successors(Some(i), |j| up(*j)).find(|j| keep.contains(j));
        Ok((0..self.world.len()).map(|i| closest(i).unwrap_or(pelvis)).collect())
    }

    /// SMD header (nodes + one skeleton frame) of the ValveBiped hierarchy, posed by `world`.
    fn skeleton(&self, world: &[M4]) -> String {
        let mut o = String::from("version 1\nnodes\n");
        for (i, b) in self.mdl.bones.iter().enumerate() {
            let _ = writeln!(o, "{i} \"{}\" {}", b.name, b.parent);
        }
        o += "end\nskeleton\ntime 0\n";
        for (i, b) in self.mdl.bones.iter().enumerate() {
            let local = usize::try_from(b.parent).map_or(world[i], |p| mul4(&inverse(&world[p]), &world[i]));
            let ([x, y, z], [r, p, w]) = (origin(&local), euler(quaternion(&rotation(&local))));
            let _ = writeln!(o, "{i} {x:.6} {y:.6} {z:.6} {r:.6} {p:.6} {w:.6}");
        }
        o += "end\n";
        o
    }

    pub fn write_skeleton(&self, path: &Path, world: &[M4]) -> Result<()> {
        Ok(files::write(path, self.skeleton(world))?)
    }

    /// The template's attachments (weapons, view, effects rely on them); `eyes` (frame of the head) replaces the offset
    /// of the one with that name.
    fn attachments(&self, eyes: Option<V3>) -> Vec<String> {
        let row = |a: &mdlread::Attachment| {
            let m = a.local.map(f64::from);
            let r = [0, 1, 2].map(|i| [m[i * 4], m[i * 4 + 1], m[i * 4 + 2]]);
            let [roll, pitch, yaw] = euler(quaternion(&r)).map(f64::to_degrees);
            let [x, y, z] = eyes.filter(|_| a.name == "eyes").unwrap_or([m[3], m[7], m[11]]);
            let bone = self.mdl.bones.get(a.bone).map_or("", |b| &b.name);
            format!(
                "$attachment \"{}\" \"{bone}\" {x:.3} {y:.3} {z:.3} rotate {roll:.3} {pitch:.3} {yaw:.3}",
                a.name
            )
        };
        self.mdl.attachments.iter().map(row).collect()
    }

    /// Bones flagged for bone-merge on the stock model (weapons and accessories attach to them).
    fn bonemerge(&self) -> Vec<String> {
        let used = self.mdl.bones.iter().filter(|b| b.flags & USED_BY_BONE_MERGE != 0);
        used.map(|b| format!("$bonemerge \"{}\"", b.name)).collect()
    }

    /// IK chains + autoplay locks of the stock model: the included animations carry IK rules (feet planted on the
    /// ground, hands on weapons) that refer to these chains by index, so they are declared in the same order.
    fn ik(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.mdl.ikchains {
            let end = c
                .bones
                .last()
                .and_then(|b| self.mdl.bones.get(*b))
                .map_or("", |b| &b.name);
            let [x, y, z] = c.knee;
            out.push(format!("$ikchain \"{}\" \"{end}\" knee {x:.3} {y:.3} {z:.3}", c.name));
        }
        for (chain, pos, rot) in &self.mdl.iklocks {
            if let Some(c) = self.mdl.ikchains.get(*chain) {
                let [p, r] = [pos, rot].map(|x| general(f64::from(*x)));
                out.push(format!("$ikautoplaylock \"{}\" {p} {r}", c.name));
            }
        }
        out
    }

    fn collision(&self) -> Vec<String> {
        let get = |k: &Keys, n: &str| k.get(n).cloned().unwrap_or_default();
        let root = self
            .edit
            .get("rootname")
            .map_or("valvebiped.bip01_pelvis", String::as_str);
        let mut out = vec![
            "$collisionjoints \"phys.smd\"".into(),
            "{".into(),
            format!("\t$mass {MASS:.1}"),
            "\t$inertia 10".into(),
            "\t$damping 0.01".into(),
            "\t$rotdamping 1.5".into(),
            format!("\t$rootbone \"{root}\""),
        ];
        if let Some((a, b)) = self.edit.get("jointmerge").and_then(|j| j.split_once(',')) {
            out.push(format!("\t$jointmerge \"{a}\" \"{b}\""));
        }
        for c in &self.constraints {
            let child = get(c, "child");
            let Some(solid) = self.solids.iter().find(|s| get(s, "index") == child) else {
                continue;
            };
            for ax in ["x", "y", "z"] {
                let [lo, hi, f] = ["min", "max", "friction"].map(|k| get(c, &format!("{ax}{k}")));
                out.push(format!(
                    "\t$jointconstrain \"{}\" {ax} limit {lo} {hi} {f}",
                    get(solid, "name")
                ));
            }
        }
        out.push("}".into());
        out
    }
}

// ---- math ----------------------------------------------------------------------------------------------------
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] - b[i])
}

fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}

fn mean(v: &[V3]) -> V3 {
    std::array::from_fn(|i| v.iter().map(|p| p[i]).sum::<f64>() / v.len() as f64)
}

fn rotation(m: &M4) -> M3 {
    [0, 1, 2].map(|i| [m[i][0], m[i][1], m[i][2]])
}

/// Minimal rotation taking unit vector a to unit vector b.
fn rotation_between(a: V3, b: V3) -> M3 {
    let (v, c) = (cross(a, b), dot(a, b));
    if c < -0.999_999 {
        let x = cross(a, if a[0].abs() < 0.9 { [1., 0., 0.] } else { [0., 1., 0.] });
        let n = norm(x);
        let x = x.map(|e| e / n);
        return std::array::from_fn(|i| std::array::from_fn(|j| 2.0 * x[i] * x[j] - f64::from(u8::from(i == j))));
    }
    let k = [[0., -v[2], v[1]], [v[2], 0., -v[0]], [-v[1], v[0], 0.]];
    std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let kk: f64 = (0..3).map(|n| k[i][n] * k[n][j]).sum();
            f64::from(u8::from(i == j)) + k[i][j] + kk / (1.0 + c)
        })
    })
}

/// Eigenvector of the largest eigenvalue of a symmetric matrix (Jacobi rotations).
fn main_axis(mut a: M4) -> [f64; 4] {
    let mut v = IDENTITY;
    for _ in 0..50 {
        let off: f64 = (0..4)
            .flat_map(|i| (0..i).map(move |j| (i, j)))
            .map(|(i, j)| a[i][j] * a[i][j])
            .sum();
        if off < 1e-30 {
            break;
        }
        for p in 0..3 {
            for q in p + 1..4 {
                if a[p][q].abs() < 1e-300 {
                    continue;
                }
                let t = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
                let t = t.signum() / (t.abs() + (t * t + 1.0).sqrt());
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for row in &mut a {
                    (row[p], row[q]) = (c * row[p] - s * row[q], s * row[p] + c * row[q]);
                }
                for k in 0..4 {
                    (a[p][k], a[q][k]) = (c * a[p][k] - s * a[q][k], s * a[p][k] + c * a[q][k]);
                }
                for row in &mut v {
                    (row[p], row[q]) = (c * row[p] - s * row[q], s * row[p] + c * row[q]);
                }
            }
        }
    }
    let best = (0..4).max_by(|i, j| a[*i][*i].total_cmp(&a[*j][*j])).unwrap_or(0);
    v.map(|row| row[best])
}

/// Rotation that best takes every direction of `src` onto the one of `dst` (least squares).
fn fit_rotation(pairs: &[(V3, V3)]) -> M3 {
    let unit: Vec<(V3, V3)> = pairs
        .iter()
        .filter_map(|(s, d)| {
            let (ns, nd) = (norm(*s), norm(*d));
            (ns > 1e-6 && nd > 1e-6).then(|| (s.map(|x| x / ns), d.map(|x| x / nd)))
        })
        .collect();
    match unit.as_slice() {
        [] => rotation(&IDENTITY),
        [(s, d)] => rotation_between(*s, *d),
        _ => {
            let h = |i: usize, j: usize| unit.iter().map(|(s, d)| s[i] * d[j]).sum::<f64>();
            let m: M3 = std::array::from_fn(|i| std::array::from_fn(|j| h(i, j)));
            // Horn's quaternion form of the problem: its main axis is the rotation (w x y z)
            let n = [
                [
                    m[0][0] + m[1][1] + m[2][2],
                    m[1][2] - m[2][1],
                    m[2][0] - m[0][2],
                    m[0][1] - m[1][0],
                ],
                [
                    m[1][2] - m[2][1],
                    m[0][0] - m[1][1] - m[2][2],
                    m[0][1] + m[1][0],
                    m[2][0] + m[0][2],
                ],
                [
                    m[2][0] - m[0][2],
                    m[0][1] + m[1][0],
                    m[1][1] - m[0][0] - m[2][2],
                    m[1][2] + m[2][1],
                ],
                [
                    m[0][1] - m[1][0],
                    m[2][0] + m[0][2],
                    m[1][2] + m[2][1],
                    m[2][2] - m[0][0] - m[1][1],
                ],
            ];
            let [w, x, y, z] = main_axis(n);
            quat_to_mat([x, y, z, w])
        }
    }
}

/// x y z w
fn quaternion(r: &M3) -> [f64; 4] {
    let t = r[0][0] + r[1][1] + r[2][2];
    if t > 0.0 {
        let s = (t + 1.0).sqrt() * 2.0;
        return [
            (r[2][1] - r[1][2]) / s,
            (r[0][2] - r[2][0]) / s,
            (r[1][0] - r[0][1]) / s,
            s / 4.0,
        ];
    }
    let i = (1..3).fold(0, |b, i| if r[i][i] > r[b][b] { i } else { b });
    let (j, k) = ((i + 1) % 3, (i + 2) % 3);
    let s = (r[i][i] - r[j][j] - r[k][k] + 1.0).sqrt() * 2.0;
    let mut q = [0.0; 4];
    q[i] = s / 4.0;
    q[3] = (r[k][j] - r[j][k]) / s;
    q[j] = (r[j][i] + r[i][j]) / s;
    q[k] = (r[k][i] + r[i][k]) / s;
    q
}

/// Inverse of Source's AngleQuaternion(RadianEuler): roll x, pitch y, yaw z.
fn euler(q: [f64; 4]) -> V3 {
    let r = quat_to_mat(q);
    let pitch = (-r[2][0]).clamp(-1.0, 1.0).asin();
    if r[2][0].abs() < 0.999_999 {
        [r[2][1].atan2(r[2][2]), pitch, r[1][0].atan2(r[0][0])]
    } else {
        [(-r[1][2]).atan2(r[1][1]), pitch, 0.0]
    }
}

/// `q`-th percentile of sorted values, interpolated.
fn percentile(sorted: &[f64], q: f64) -> f64 {
    let at = q / 100.0 * (sorted.len() - 1) as f64;
    let (i, t) = (at.floor() as usize, at.fract());
    let (a, b) = (sorted[i], sorted[(i + 1).min(sorted.len() - 1)]);
    if t >= 0.5 {
        b - (b - a) * (1.0 - t)
    } else {
        a + (b - a) * t
    }
}

// ---- rig -----------------------------------------------------------------------------------------------------
/// Half a turn around Z: characters face +Y, the ValveBiped reference faces -Y. (`0 - x`: no negative zero.)
fn turn(p: V3) -> V3 {
    [0.0 - p[0], 0.0 - p[1], p[2]]
}

/// Bone matrix from the source mesh frame (metres, faces +Y) to the Source frame (units, faces -Y). Bone frames stay
/// orthonormal: the unit change is carried by the translation only.
fn to_target(w: &M4) -> M4 {
    let mut o = IDENTITY;
    for j in 0..4 {
        let col = turn([w[0][j], w[1][j], w[2][j]]);
        for i in 0..3 {
            o[i][j] = if j == 3 { col[i] * UNITS_PER_METER } else { col[i] };
        }
    }
    o
}

/// The character's own skeleton, merged over all parts (by bone name), in the Source frame.
pub struct Skeleton {
    pub names: Vec<String>,
    parents: Vec<Option<usize>>,
    bind: Vec<M4>,
    index: HashMap<String, usize>,
}

impl Skeleton {
    fn merge(rigs: &[&Rig]) -> Skeleton {
        let mut bones: IndexMap<&str, (M4, Option<&str>)> = IndexMap::new();
        for rig in rigs {
            for (i, name) in rig.names.iter().enumerate() {
                let parent = usize::try_from(rig.parents[i]).ok().and_then(|p| rig.names.get(p));
                bones
                    .entry(name)
                    .or_insert_with(|| (to_target(&rig.world[i]), parent.map(String::as_str)));
            }
        }
        let up = |n: &&str| bones.get(n).and_then(|b| b.1);
        let mut names: Vec<&str> = bones.keys().copied().collect();
        // by depth, stable: parents always before children
        names.sort_by_cached_key(|n| std::iter::successors(Some(*n), up).take(bones.len()).count());
        let index: HashMap<String, usize> = names.iter().enumerate().map(|(i, n)| (n.to_string(), i)).collect();
        Skeleton {
            parents: names
                .iter()
                .map(|n| bones[n].1.and_then(|p| index.get(p).copied()))
                .collect(),
            bind: names.iter().map(|n| bones[n].0).collect(),
            names: names.into_iter().map(String::from).collect(),
            index,
        }
    }
}

// Segments re-aimed onto the ValveBiped reference pose. Clavicles, spine, neck and head keep the character's own
// posture: they barely differ, and re-aiming them would move the shoulders/jacket.
rx!(rx_align, r"_(UpperArm|Forearm|Hand|Thigh|Calf|Foot|Toe0|Finger\d+)$");

/// A character's skeleton on the template.
pub struct Fitted {
    pub tpl: Template,
    pub sk: Skeleton,
    /// The character's skeleton in the reference pose (Source units).
    pub pose: Vec<M4>,
    /// The ValveBiped skeleton with the proportions of the character.
    pub shape: Vec<M4>,
    /// Character bone -> ValveBiped bone receiving its weights.
    targets: Vec<usize>,
    /// Bind -> posed, per character bone (16 numbers each).
    motion: Vec<f64>,
}

/// Part of a character in the fitted pose.
#[derive(Clone, Debug)]
pub struct Part {
    /// Source units, 3 per vertex.
    pub positions: Vec<f64>,
    pub normals: Vec<f64>,
    /// Template bones, [`MAX_LINKS`] per vertex.
    pub bones: Vec<i64>,
    pub weights: Vec<f64>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// Material of the source mesh, and material file it is drawn with.
    pub key: String,
    pub material: String,
}

impl Part {
    pub fn triangles(&self) -> usize {
        self.indices.len() / 3
    }
}

impl Fitted {
    /// `None` when no part has a skeleton.
    pub fn new(tpl: Template, rigs: &[&Rig]) -> Result<Option<Fitted>> {
        let sk = Skeleton::merge(rigs);
        if sk.names.is_empty() {
            return Ok(None);
        }
        // template bone -> bone of the character that plays it
        let mut played: HashMap<usize, usize> = HashMap::new();
        let mut direct = Vec::new();
        for (i, n) in sk.names.iter().enumerate() {
            let j = valve_name(n).and_then(|v| tpl.find(&v));
            played.extend(j.map(|j| (j, i)));
            direct.push(j);
        }
        let pelvis = tpl.bone("Pelvis")?;
        // itself if mapped, else its closest mapped ancestor (twists, correctives, face, cloth helpers...)
        let closest = |i| {
            std::iter::successors(Some(i), |j: &usize| sk.parents[*j])
                .find_map(|j| direct[j])
                .unwrap_or(pelvis)
        };
        let targets = (0..sk.names.len()).map(closest).collect();
        let pose = fit_pose(&sk, &tpl, &played);
        let shape = proportions(&tpl, &pose, &played)?;
        let motion = pose
            .iter()
            .zip(&sk.bind)
            .flat_map(|(p, b)| mul4(p, &inverse(b)).into_iter().flatten())
            .collect();
        Ok(Some(Fitted {
            tpl,
            sk,
            pose,
            shape,
            targets,
            motion,
        }))
    }

    /// Linear-blend skinning of the part from its bind pose to the fitted pose (the character's own weights, every
    /// influence), then its weights are folded onto the ValveBiped bones (the strongest [`MAX_LINKS`]).
    pub fn skin(&self, sm: &SubMesh, rig: Option<&Rig>, material: &str) -> Result<Part> {
        let v: Vec<f64> = sm
            .positions
            .iter()
            .flat_map(|p| turn(p.map(f64::from)).map(|x| x * UNITS_PER_METER))
            .collect();
        let n: Vec<f64> = sm.normals.iter().flat_map(|p| turn(p.map(f64::from))).collect();
        let count = sm.positions.len();
        let pelvis = self.tpl.bone("Pelvis")? as i64;
        let mut part = Part {
            positions: v,
            normals: n,
            bones: Vec::new(),
            weights: Vec::new(),
            uvs: sm.uvs.clone(),
            indices: sm.indices.clone(),
            key: sm.material_key.clone(),
            material: material.into(),
        };
        let (Some(joints), Some(weights), Some(rig), links) = (&sm.joints, &sm.weights, rig, sm.links.max(1)) else {
            // rigid part: no skin, follows the pelvis
            part.bones = vec![pelvis; count * MAX_LINKS];
            part.weights = [1.0, 0.0, 0.0].repeat(count);
            return Ok(part);
        };
        let local: Vec<i64> = rig.names.iter().map(|n| self.sk.index[n] as i64).collect();
        let last = local.len().saturating_sub(1);
        let joints: Vec<i64> = joints.iter().map(|j| local[usize::from(*j).min(last)]).collect();
        let mut w: Vec<f64> = weights.iter().map(|x| f64::from(*x)).collect();
        for row in w.chunks_exact_mut(links) {
            let total: f64 = row.iter().sum();
            if total > 1e-6 {
                row.iter_mut().for_each(|x| *x /= total);
            } else {
                row.fill(0.0);
                row[0] = 1.0;
            }
        }
        (part.positions, part.normals) = lbs::lbs(&part.positions, &part.normals, &joints, &w, links, &self.motion);

        // Glacier has a single upper-chest bone where ValveBiped has Spine2 + Spine4 (which carries the clavicles and
        // the neck): Spine2 influence fades into Spine4 with height, as on the stock models.
        let (s2, s4) = (self.tpl.bone("Spine2")?, self.tpl.bone("Spine4")?);
        let (z2, z4) = (self.shape[s2][2][3], self.shape[s4][2][3]);
        let (mut tb, mut tw) = (
            Vec::with_capacity(count * links * 2),
            Vec::with_capacity(count * links * 2),
        );
        for i in 0..count {
            let f = ((part.positions[i * 3 + 2] - z2) / (z4 - z2).max(1e-3)).clamp(0.0, 1.0);
            let f = f * f * (3.0 - 2.0 * f);
            let row = i * links..(i + 1) * links;
            let to = |j: &i64| self.targets[*j as usize];
            tb.extend(joints[row.clone()].iter().map(|j| to(j) as i64));
            tb.extend(
                joints[row.clone()]
                    .iter()
                    .map(|j| if to(j) == s2 { s4 } else { to(j) } as i64),
            );
            let faded = |k: usize| to(&joints[k]) == s2;
            tw.extend(row.clone().map(|k| if faded(k) { w[k] * (1.0 - f) } else { w[k] }));
            tw.extend(row.map(|k| if faded(k) { w[k] * f } else { 0.0 }));
        }
        (part.bones, part.weights) = skin::fold(&tb, &tw, count, links * 2, MAX_LINKS, pelvis);
        Ok(part)
    }

    pub fn write_reference(&self, path: &Path, parts: &[&Part]) -> Result<usize> {
        let mut out = self.tpl.skeleton(&self.shape) + "triangles\n";
        let mut count = 0;
        for p in parts {
            let uv: Vec<f64> = p
                .uvs
                .iter()
                .flat_map(|u| [f64::from(u[0]), 1.0 - f64::from(u[1])])
                .collect();
            let mesh = smd::Mesh {
                pos: &p.positions,
                nrm: &p.normals,
                uv: &uv,
                bones: &p.bones,
                weights: &p.weights,
                links: MAX_LINKS,
                indices: &p.indices,
            };
            let (text, n) = smd::triangles(&p.material, &mesh).map_err(Error::msg)?;
            out += &text;
            count += n;
        }
        out += "end\n";
        files::write(path, out)?;
        Ok(count)
    }

    /// Vertices by the bone of `keep` they follow.
    fn points(&self, parts: &[&Part], keep: &HashSet<usize>) -> Result<IndexMap<usize, Vec<V3>>> {
        let owner = self.tpl.owners(keep)?;
        let mut out: IndexMap<usize, Vec<V3>> = IndexMap::new();
        for p in parts {
            let main: Vec<usize> = p
                .weights
                .chunks_exact(MAX_LINKS)
                .zip(p.bones.chunks_exact(MAX_LINKS))
                .map(|(w, b)| b[(1..MAX_LINKS).fold(0, |m, i| if w[i] > w[m] { i } else { m })] as usize)
                .collect();
            for bone in main.iter().copied().collect::<BTreeSet<_>>() {
                let own = main
                    .iter()
                    .zip(p.positions.chunks_exact(3))
                    .filter(|(b, _)| **b == bone);
                out.entry(owner[bone])
                    .or_default()
                    .extend(own.map(|(_, v)| [v[0], v[1], v[2]]));
            }
        }
        Ok(out)
    }

    /// One convex hull per ragdoll solid, built from the vertices that follow that bone.
    pub fn write_physics(&self, path: &Path, parts: &[&Part]) -> Result<()> {
        let solids = self
            .tpl
            .solids
            .iter()
            .filter_map(|s| self.tpl.find(s.get("name")?))
            .collect();
        let mut out = self.tpl.skeleton(&self.shape) + "triangles\n";
        for (bone, p) in self.points(parts, &solids)? {
            let step = if p.len() > 4000 { p.len() / 4000 + 1 } else { 1 };
            let cloud: Vec<V3> = p.into_iter().step_by(step).collect();
            let Some(h) = hull(&cloud) else {
                continue;
            };
            for t in &h.tris {
                out += "phys\n";
                for i in t {
                    let [x, y, z] = h.verts[*i as usize];
                    // vertices of a physics piece are weighted 100% to the solid's bone
                    let _ = writeln!(out, "{bone} {x:.5} {y:.5} {z:.5} 0 0 1 0 0 1 {bone} 1.0");
                }
            }
        }
        out += "end\n";
        files::write(path, out)?;
        Ok(())
    }

    /// The template's hitboxes (same bones and groups), each box refitted to the character's own geometry in that bone's
    /// frame (0.5-99.5 percentile, so a stray vertex does not inflate it). A bone with too little geometry keeps the
    /// stock box.
    fn hitboxes(&self, parts: &[&Part]) -> Result<Vec<String>> {
        let points = self.points(parts, &self.tpl.mdl.hitboxes.iter().map(|h| h.bone).collect())?;
        // studiomdl drops bones no vertex follows: a hitbox on one of them aborts the compile (a character without toes
        // leaves ValveBiped's Toe0 unweighted)
        let weighted: HashSet<i64> = parts
            .iter()
            .flat_map(|p| p.bones.iter().zip(&p.weights))
            .filter(|(_, w)| **w > 0.0)
            .map(|(b, _)| *b)
            .collect();
        let mut out = vec!["$hboxset \"default\"".to_string()];
        for h in self
            .tpl
            .mdl
            .hitboxes
            .iter()
            .filter(|h| weighted.contains(&(h.bone as i64)))
        {
            let (mut lo, mut hi) = (h.min.map(f64::from), h.max.map(f64::from));
            if let Some(p) = points.get(&h.bone).filter(|p| p.len() >= 30) {
                let inv = inverse(&self.shape[h.bone]);
                let local: Vec<V3> = p.iter().map(|v| apply(&inv, *v)).collect();
                for a in 0..3 {
                    let mut x: Vec<f64> = local.iter().map(|v| v[a]).collect();
                    x.sort_unstable_by(f64::total_cmp);
                    (lo[a], hi[a]) = (percentile(&x, 0.5), percentile(&x, 99.5));
                }
            }
            let name = &self.tpl.mdl.bones[h.bone].name;
            let n = lo
                .iter()
                .chain(&hi)
                .map(|x| format!("{x:.3}"))
                .collect::<Vec<_>>()
                .join(" ");
            out.push(format!("$hbox {} \"{name}\" {n}", h.group));
        }
        Ok(out)
    }

    /// The whole `.qc` around the meshes (`bodies`) and the skins of the character.
    pub fn qc(&self, model: &str, cd: &str, bodies: &[String], skins: &[String], parts: &[&Part]) -> Result<String> {
        let eyes: Vec<V3> = ["L_eye", "R_eye"]
            .iter()
            .filter_map(|e| Some(origin(&self.pose[*self.sk.index.get(*e)?])))
            .collect();
        let eyes = (!eyes.is_empty()).then(|| mean(&eyes));
        let [x, y, z] = eyes.unwrap_or(self.tpl.mdl.eye_position.map(f64::from));
        let [a, b, c] = self.tpl.mdl.illum_position;
        let mut qc = vec![format!("$modelname \"{model}.mdl\"")];
        qc.extend_from_slice(bodies);
        qc.extend([
            "$surfaceprop \"flesh\"".into(),
            format!("$cdmaterials \"{cd}/\""),
            format!("$eyeposition {x:.3} {y:.3} {z:.3}"),
            format!("$illumposition {a:.3} {b:.3} {c:.3}"),
        ]);
        qc.extend_from_slice(skins);
        qc.extend(self.hitboxes(parts)?);
        let head = inverse(&self.shape[self.tpl.bone("Head1")?]);
        qc.extend(self.tpl.attachments(eyes.map(|e| apply(&head, e))));
        qc.extend(self.tpl.bonemerge());
        // proportion trick: delta (character skeleton - stock reference) added before every animation
        qc.extend([
            "$sequence \"reference\" \"reference_male.smd\" fps 1".into(),
            "$animation \"a_proportions\" \"proportions.smd\" subtract \"reference\" 0".into(),
            "$sequence \"proportions\" \"a_proportions\" predelta autoplay".into(),
        ]);
        qc.extend(self.tpl.ik());
        qc.push(format!("$includemodel \"{}\"", self.tpl.animations));
        qc.extend(self.tpl.collision());
        Ok(qc.join("\n") + "\n")
    }
}

/// Pose the character's OWN skeleton (bone lengths untouched) so that every limb segment points the way the ValveBiped
/// reference does. Forward kinematics, top-down: each mapped limb bone gets the extra rotation aiming its segment (this
/// joint -> child joint) at the reference direction; everything below follows.
fn fit_pose(sk: &Skeleton, tpl: &Template, played: &HashMap<usize, usize>) -> Vec<M4> {
    let plays: HashMap<usize, usize> = played.iter().map(|(j, i)| (*i, *j)).collect();
    let inv: Vec<M4> = sk.bind.iter().map(inverse).collect();
    let mut pose: Vec<M4> = Vec::with_capacity(sk.names.len());
    for (i, name) in sk.names.iter().enumerate() {
        let start = sk.parents[i]
            .and_then(|p| Some(mul4(&mul4(pose.get(p)?, &inv[p]), &sk.bind[i])))
            .unwrap_or(sk.bind[i]);
        pose.push(start);
        let Some(j) = plays
            .get(&i)
            .copied()
            .filter(|j| rx_align().is_match(&tpl.mdl.bones[*j].name))
        else {
            continue;
        };
        let here = origin(&start);
        let moved = mul4(&start, &inv[i]); // bind -> posed for anything rigidly below
        let toward = |c: usize| sub(origin(&mul4(&moved, &sk.bind[c])), here);
        let mut pairs: Vec<(V3, V3)> = tpl
            .mdl
            .bones
            .iter()
            .enumerate()
            .filter(|(_, b)| b.parent == j as i64)
            .filter_map(|(cj, _)| {
                Some((
                    toward(*played.get(&cj)?),
                    sub(origin(&tpl.world[cj]), origin(&tpl.world[j])),
                ))
            })
            .collect();
        if pairs.is_empty() {
            // tip bone (finger tip, toe): aim its "_end" marker; ValveBiped bones point along their local +X
            let Some(e) = sk.index.get(&format!("{name}_end")) else {
                continue;
            };
            pairs.push((
                toward(*e),
                tpl.world[j].map(|r| r[0])[..3].try_into().unwrap_or_default(),
            ));
        }
        if pairs.len() > 1 && !tpl.mdl.bones[j].name.ends_with("_Hand") {
            let (s, d): (Vec<V3>, Vec<V3>) = pairs.into_iter().unzip();
            pairs = vec![(mean(&s), mean(&d))];
        }
        // the hand fits all knuckles at once, which also sets the palm orientation
        let r = fit_rotation(&pairs);
        for a in 0..3 {
            for b in 0..3 {
                pose[i][a][b] = (0..3).map(|k| r[a][k] * start[k][b]).sum();
            }
        }
    }
    pose
}

/// The ValveBiped skeleton re-proportioned to the character: every bone keeps the reference ORIENTATION (so the stock
/// animations' rotations mean the same thing) but sits on the character's posed joint. Bones without counterpart keep
/// their reference offset from their parent; Spine4 (no Glacier equivalent) sits between Spine2 and the neck at the
/// reference ratio.
fn proportions(tpl: &Template, pose: &[M4], played: &HashMap<usize, usize>) -> Result<Vec<M4>> {
    let [s2, s4, n1] = [tpl.bone("Spine2")?, tpl.bone("Spine4")?, tpl.bone("Neck1")?];
    let mut out = tpl.world.clone();
    for (j, b) in tpl.mdl.bones.iter().enumerate() {
        let at = if let Some(i) = played.get(&j) {
            origin(&pose[*i])
        } else if let Some(neck) = played.get(&n1).filter(|_| j == s4) {
            let w = |k: usize| origin(&tpl.world[k]);
            let (a, c) = (norm(sub(w(s4), w(s2))), norm(sub(w(n1), w(s4))));
            let (low, neck) = (origin(&out[s2]), origin(&pose[*neck]));
            std::array::from_fn(|k| low[k] + a / (a + c) * (neck[k] - low[k]))
        } else if let Ok(p) = usize::try_from(b.parent) {
            origin(&mul4(&out[p], &mul4(&inverse(&tpl.world[p]), &tpl.world[j])))
        } else {
            continue;
        };
        for k in 0..3 {
            out[j][k][3] = at[k];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &M3, b: &M3) -> bool {
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn rotations_are_found_back() {
        let n = 1.0f64 / 30f64.sqrt();
        let r = quat_to_mat([1.0 * n, -2.0 * n, 3.0 * n, 4.0 * n]);
        let turn = |v: V3| -> V3 { std::array::from_fn(|i| dot(r[i], v)) };
        let dirs = [[1., 0., 0.2], [0.1, 2., 0.], [0., 0.3, 1.]];
        let pairs = dirs.map(|d| (d, turn(d)));
        assert!(close(&fit_rotation(&pairs), &r));
        assert!(close(&fit_rotation(&pairs[..2]), &r));
        let q = quaternion(&r);
        assert!(close(&quat_to_mat(q), &r));
        // one direction: the smallest turn; opposite directions: half a turn
        let half = fit_rotation(&[([0., 0., 1.], [0., 0., -1.])]);
        assert!((half[2][2] + 1.0).abs() < 1e-12);
        assert_eq!(fit_rotation(&[([0.; 3], [1., 0., 0.])]), rotation(&IDENTITY));
    }

    #[test]
    fn percentiles_are_interpolated() {
        let v: Vec<f64> = (0..5).map(f64::from).collect();
        assert_eq!(
            [0.0, 50.0, 100.0, 10.0].map(|q| percentile(&v, q)),
            [0.0, 2.0, 4.0, 0.4]
        );
    }
}
