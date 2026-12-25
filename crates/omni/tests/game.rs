//! The built program on a synthetic game, from its folder to the converted model.

use std::path::Path;

fn cli() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_omni-cli"))
}

#[test]
fn a_game_is_added_and_browsed() {
    let version = testgame::smoke(cli(), false).unwrap();
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
}

/// The model compiler is replaced by a script that keeps the sources it is given.
#[cfg(unix)]
#[test]
fn a_prop_is_converted() {
    use std::os::unix::fs::PermissionsExt;

    const COMPILER: &str = r#"#!/bin/sh
while [ $# -gt 1 ]; do [ "$1" = -game ] && game=$2; shift; done
name=$(sed -n 's/^\$modelname "*\([^"]*\)\.mdl"*.*/\1/p' "$1")
out="$game/models/$name"
mkdir -p "$(dirname "$out")"; echo Completed
for e in mdl vvd dx90.vtx phy; do cp "$1" "$out.$e"; done
for f in "$(dirname "$1")"/*.smd; do cp "$f" "$out.$(basename "$f")"; done
"#;
    let home = tempfile::tempdir().unwrap();
    testgame::install(home.path()).unwrap();
    let tool = home.path().join("workspace/tools/studiomdl-ce/cestudiomdl.exe");
    std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
    std::fs::write(&tool, COMPILER).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();

    let key = format!("{:016X}", testgame::PRIM);
    let said = testgame::run(cli(), home.path(), &["--source", "hitman3", "convert", "--hash", &key]).unwrap();
    let addon = home.path().join("exports/hitman3/garrysmod-addon");
    let read = |p: &str| std::fs::read(addon.join(p)).unwrap_or_else(|e| panic!("{p}: {e}\n{said}"));
    let model = "models/omni/hitman3/props/crate/crate_a";
    let qc = String::from_utf8(read(&format!("{model}.mdl"))).unwrap();
    assert!(qc.contains("$staticprop") && qc.contains("$collisionmodel"), "{qc}");
    let smd = String::from_utf8(read(&format!("{model}.ref.smd"))).unwrap();
    assert_eq!(
        smd.lines().skip_while(|l| *l != "triangles").count(),
        2 + 2 * 4,
        "{smd}"
    );

    let written = walk(&addon.join("materials"));
    let of = |e: &str| {
        written
            .iter()
            .find(|p| p.ends_with(e))
            .unwrap_or_else(|| panic!("no {e}: {written:?}"))
    };
    assert!(std::fs::read(of(".vtf")).unwrap().starts_with(b"VTF\0"));
    let vmt = std::fs::read_to_string(of(".vmt")).unwrap();
    assert!(
        vmt.contains("VertexLitGeneric") && vmt.contains("$basetexture"),
        "{vmt}"
    );
}

#[cfg(unix)]
fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        match e.path() {
            p if p.is_dir() => out.extend(walk(&p)),
            p => out.push(p.display().to_string()),
        }
    }
    out
}
