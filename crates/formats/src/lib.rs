//! The parts of omni that read or write binary formats: hardened parsers of game files and fast encoders.
//!
//! Headers are checked against the file before anything is allocated from them (a failed allocation aborts the
//! process, which nothing can catch). Every parser returns an error on bad input; the callers still guard a batch
//! with `catch_unwind`, so that one unreadable file never stops an export.

pub mod aloc;
pub mod audio;
pub mod binka;
pub mod entity;
pub mod eta;
pub mod flac;
#[cfg(test)]
mod fuzz;
pub mod geom;
pub mod gltf;
pub mod lbs;
pub mod limits;
pub mod mate;
pub mod modellist;
pub mod par;
pub mod rpkg;
pub mod rpkg_store;
pub mod scan;
pub mod schema;
pub mod sign;
pub mod skin;
pub mod smd;
pub mod source_anim;
pub mod texture;
pub mod unreal;
pub mod vtf;
pub mod ww2ogg;
pub mod wwise;
