//! Release tools: `cargo xtask <command>`. `scripts/build_release.ps1` runs them in order.

mod key;
mod version;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set the version everywhere and turn the Unreleased section of the changelog into it
    Release { version: String },
    /// Fail when the files disagree on the version (CI)
    Check,
    /// The version of this tree
    Version,
    /// Print the changelog section of a version, the text of its GitHub release
    Notes { version: String },
    /// Gather the built programs and the interface in dist/Omni
    Package,
    /// Try the packaged program on a synthetic game
    Smoke {
        #[arg(default_value = "dist/Omni/omni-cli.exe")]
        program: PathBuf,
    },
    /// Make a release key; keep the file offline, never commit it
    Keygen { key: PathBuf },
    /// Print the public half of a release key (RELEASE_KEY of crates/omni/src/update.rs)
    PublicKey { key: PathBuf },
    /// Fail when a release key is not the one omni trusts
    CheckKey { key: PathBuf },
    /// Sign a file into <file>.sig
    Sign { key: PathBuf, file: PathBuf },
}

/// The repository.
fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Release { version } => version::release(root(), &version),
        Command::Check => version::check(root()).map(|v| println!("versions agree: {v}")),
        Command::Version => version::current(root()).map(|v| println!("{v}")),
        Command::Notes { version } => version::notes(root(), &version).map(|n| println!("{n}")),
        Command::Package => package(root()),
        Command::Smoke { program } => {
            let found = testgame::smoke(&std::path::absolute(program)?, true)?;
            let expected = version::current(root())?;
            ensure!(found == expected, "the program says {found}, not {expected}");
            println!("omni {found} works");
            Ok(())
        }
        Command::Keygen { key } => key::generate(&key).map(|p| println!("{p}")),
        Command::PublicKey { key } => key::public(&key).map(|p| println!("{p}")),
        Command::CheckKey { key } => key::check(root(), &key),
        Command::Sign { key, file } => key::sign(&key, &file),
    }
}

fn package(root: &Path) -> Result<()> {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let dist = root.join("dist").join("Omni");
    if dist.exists() {
        std::fs::remove_dir_all(&dist)?;
    }
    std::fs::create_dir_all(&dist)?;
    for name in ["Omni.exe", "omni-cli.exe"] {
        let built = target.join("release").join(name);
        std::fs::copy(&built, dist.join(name)).with_context(|| format!("{} is not built", built.display()))?;
    }
    let web = root.join("web").join(".output").join("public");
    ensure!(
        web.join("200.html").is_file(),
        "the interface is not built (web: bun run build)"
    );
    copy(&web, &dist.join("web"))?;
    std::fs::copy(root.join("LICENSE"), dist.join("LICENSE.txt"))?;
    println!("{}", dist.display());
    Ok(())
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), target)?;
        }
    }
    Ok(())
}
