//! omni: takes the models, characters, textures and sounds of games the user owns, and converts them for Garry's Mod
//! and glTF. This crate holds everything but the window: configuration, game sources, exports, the local server of the
//! interface and the command line.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod text;

pub mod catalog;
pub mod cli;
pub mod config;
pub mod csv;
pub mod files;
pub mod games;
pub mod geom;
pub mod http;
pub mod instance;
pub mod ir;
pub mod logs;
pub mod memo;
pub mod monitor;
pub mod naming;
pub mod pipeline;
pub mod preview;
pub mod progress;
pub mod relocate;
pub mod reset;
pub mod server;
pub mod settings;
pub mod setup;
pub mod sources;
pub mod subset;
pub mod targets;
pub mod texcatalog;
pub mod update;
pub mod viewer;
pub mod windows;
