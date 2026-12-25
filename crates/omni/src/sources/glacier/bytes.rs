//! Checked little-endian reads of the hand-written resource parsers.

use anyhow::{bail, Result};

fn take(d: &[u8], at: usize, n: usize) -> Result<&[u8]> {
    match at.checked_add(n).and_then(|e| d.get(at..e)) {
        Some(s) => Ok(s),
        None => bail!("truncated resource"),
    }
}

pub fn u8_at(d: &[u8], at: usize) -> Result<u8> {
    Ok(take(d, at, 1)?[0])
}
pub fn u16_at(d: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(take(d, at, 2)?.try_into()?))
}
pub fn u32_at(d: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(take(d, at, 4)?.try_into()?))
}
pub fn i32_at(d: &[u8], at: usize) -> Result<i32> {
    Ok(u32_at(d, at)? as i32)
}
pub fn u64_at(d: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(take(d, at, 8)?.try_into()?))
}
pub fn f32_at(d: &[u8], at: usize) -> Result<f32> {
    Ok(f32::from_bits(u32_at(d, at)?))
}
pub fn f32s<const N: usize>(d: &[u8], at: usize) -> Result<[f32; N]> {
    let b = take(d, at, 4 * N)?;
    Ok(std::array::from_fn(|i| {
        f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])
    }))
}
/// `n` records of `size` bytes.
pub fn records(d: &[u8], at: usize, n: usize, size: usize) -> Result<std::slice::ChunksExact<'_, u8>> {
    let Some(len) = n.checked_mul(size) else {
        bail!("truncated resource")
    };
    Ok(take(d, at, len)?.chunks_exact(size))
}
pub fn i16_of(b: &[u8]) -> i16 {
    i16::from_le_bytes([b[0], b[1]])
}
