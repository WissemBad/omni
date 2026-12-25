//! Minimal reader for compiled Source models (.mdl v44-49): skeleton, hitboxes, include-models, attachments.
//!
//! Used to take the reference skeleton / hitboxes of an existing GMod player model as the template for converted
//! characters, so that GMod's stock animations (m_anm.mdl ...) drive them.

use anyhow::{ensure, Context, Result};

use crate::geom::{mul4, IDENTITY, M4};
use crate::text::latin1;

#[derive(Clone, Debug)]
pub struct Bone {
    pub name: String,
    pub parent: i64,
    /// Local, Source units.
    pub pos: [f32; 3],
    /// Local, x y z w.
    pub quat: [f32; 4],
    /// Used by a hitbox, an attachment, a vertex...
    pub flags: i32,
    pub physics_bone: i32,
}

#[derive(Clone, Debug)]
pub struct Hitbox {
    pub name: String,
    pub bone: usize,
    pub group: i32,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub bone: usize,
    /// 3x4 matrix, by rows.
    pub local: [f32; 12],
}

#[derive(Clone, Debug)]
pub struct IkChain {
    pub name: String,
    pub bones: Vec<usize>,
    pub knee: [f32; 3],
}

#[derive(Clone, Debug, Default)]
pub struct Mdl {
    pub bones: Vec<Bone>,
    pub hitboxes: Vec<Hitbox>,
    pub includes: Vec<String>,
    pub attachments: Vec<Attachment>,
    pub surfaceprop: String,
    pub eye_position: [f32; 3],
    pub illum_position: [f32; 3],
    pub hull: [[f32; 3]; 2],
    pub ikchains: Vec<IkChain>,
    /// (chain index, position weight, local rotation weight)
    pub iklocks: Vec<(usize, f32, f32)>,
}

/// Little-endian fields of a compiled file; anything outside of it is an error.
pub(crate) struct Data<'a>(pub &'a [u8]);

impl Data<'_> {
    pub fn i32(&self, o: usize) -> Result<i32> {
        let b = self.0.get(o..o + 4).context("modèle Source tronqué")?;
        Ok(i32::from_le_bytes(b.try_into()?))
    }
    pub fn f<const N: usize>(&self, o: usize) -> Result<[f32; N]> {
        let mut out = [0.0; N];
        for (i, v) in out.iter_mut().enumerate() {
            *v = f32::from_bits(self.i32(o + i * 4)? as u32);
        }
        Ok(out)
    }
    /// An offset stored at `o`, from `base`.
    pub fn at(&self, base: usize, o: usize) -> Result<usize> {
        base.checked_add_signed(self.i32(o)? as isize)
            .context("modèle Source invalide")
    }
    /// A string at `base` + the offset stored at `o`.
    pub fn text(&self, base: usize, o: usize) -> Result<String> {
        self.string(self.at(base, o)?)
    }
    pub fn string(&self, at: usize) -> Result<String> {
        let s = self.0.get(at..).context("modèle Source tronqué")?;
        let end = s.iter().position(|b| *b == 0).context("modèle Source tronqué")?;
        Ok(latin1(&s[..end]))
    }
    /// Offsets of the items of the table (count, position) described at `o`; positions are relative to `base`.
    pub fn table(&self, base: usize, o: usize, item: usize) -> Result<Vec<usize>> {
        self.items(self.i32(o)?, self.at(base, o + 4)?, item)
    }
    /// Offsets of `n` items of `item` bytes from `at`.
    pub fn items(&self, n: i32, at: usize, item: usize) -> Result<Vec<usize>> {
        let n = n.max(0) as usize;
        let end = n.checked_mul(item).and_then(|s| s.checked_add(at));
        ensure!(
            n == 0 || end.is_some_and(|e| e <= self.0.len()),
            "modèle Source tronqué"
        );
        Ok((0..n).map(|i| at + i * item).collect())
    }
}

pub fn read(bytes: &[u8]) -> Result<Mdl> {
    ensure!(bytes.starts_with(b"IDST"), "ce n’est pas un modèle Source");
    let d = Data(bytes);
    let mut m = Mdl {
        eye_position: d.f(80)?,
        illum_position: d.f(92)?,
        hull: [d.f(104)?, d.f(116)?],
        ..Default::default()
    };
    for o in d.table(0, 156, 216)? {
        m.bones.push(Bone {
            name: d.text(o, o)?,
            parent: i64::from(d.i32(o + 4)?),
            pos: d.f(o + 32)?,
            quat: d.f(o + 44)?,
            flags: d.i32(o + 160)?,
            physics_bone: d.i32(o + 172)?,
        });
    }
    // only the first hitbox set (GMod player models have exactly one)
    if let Some(set) = d.table(0, 172, 12)?.first() {
        for o in d.table(*set, set + 4, 68)? {
            m.hitboxes.push(Hitbox {
                name: if d.i32(o + 32)? != 0 {
                    d.text(o, o + 32)?
                } else {
                    String::new()
                },
                bone: d.i32(o)?.max(0) as usize,
                group: d.i32(o + 4)?,
                min: d.f(o + 8)?,
                max: d.f(o + 20)?,
            });
        }
    }
    for o in d.table(0, 240, 92)? {
        m.attachments.push(Attachment {
            name: d.text(o, o)?,
            bone: d.i32(o + 8)?.max(0) as usize,
            local: d.f(o + 12)?,
        });
    }
    for o in d.table(0, 284, 16)? {
        let links = d.table(o, o + 8, 28)?;
        let first = *links.first().context("chaîne IK vide")?;
        m.ikchains.push(IkChain {
            name: d.text(o, o)?,
            bones: links
                .iter()
                .map(|l| Ok(d.i32(*l)?.max(0) as usize))
                .collect::<Result<_>>()?,
            knee: d.f(first + 4)?,
        });
    }
    for o in d.table(0, 320, 32)? {
        let [pos, rot] = d.f(o + 4)?;
        m.iklocks.push((d.i32(o)?.max(0) as usize, pos, rot));
    }
    for o in d.table(0, 336, 8)? {
        m.includes.push(d.text(o, o + 4)?);
    }
    if d.i32(308)? != 0 {
        m.surfaceprop = d.text(0, 308)?;
    }
    Ok(m)
}

pub fn quat_to_mat(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

/// Bone-to-world matrices of the bind pose.
pub fn world_transforms(bones: &[Bone]) -> Vec<M4> {
    let mut out: Vec<M4> = Vec::with_capacity(bones.len());
    for b in bones {
        let r = quat_to_mat(b.quat.map(f64::from));
        let mut m = IDENTITY;
        for i in 0..3 {
            m[i][..3].copy_from_slice(&r[i]);
            m[i][3] = f64::from(b.pos[i]);
        }
        let parent = usize::try_from(b.parent).ok().and_then(|p| out.get(p));
        out.push(parent.map_or(m, |p| mul4(p, &m)));
    }
    out
}
