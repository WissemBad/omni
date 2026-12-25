# omni

Converts the assets of a game into Garry's Mod content and glTF models, locally, on Windows.

[![Checks](https://github.com/WissemBad/omni/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/WissemBad/omni/actions/workflows/check.yml)
[![Release](https://img.shields.io/github/v/release/WissemBad/omni?sort=semver)](https://github.com/WissemBad/omni/releases)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Rust](https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)
![Nuxt](https://img.shields.io/badge/Nuxt-4-00DC82?logo=nuxt&logoColor=white)

omni reads the files of **your own copy** of a game and writes a ready-to-use Garry's Mod addon (props, player models, textures), glTF models for Blender and the game's sounds. Nothing is uploaded and no game file is shipped.

Supported: *007 First Light* and *HITMAN World of Assassination* (Glacier engine) and Unreal Engine 5 games. You only give omni the game's folder: it identifies the engine and fetches what else it needs.

omni is written in Rust. Its window is Tauri on the system's WebView2, and shows an interface made with Nuxt 4, Nuxt UI 4 and [Wissem UI](https://github.com/Wissem-Industries/ui).

![The viewer: a converted prop as Garry's Mod will load it, with its checks and statistics](docs/screenshots/viewer.webp)

## What it does

- **Props and player models**: each model becomes a complete Source model (`.mdl` with materials, collision and levels of detail), written into one addon linked to Garry's Mod. Characters become player models, their variations becoming bodygroups and skins.
- **Viewer**: shows a model the way Garry's Mod loads it, with skeleton, hitboxes, collision and animations, and checks that its files are complete. It needs no game: drop any `.mdl`, Workshop `.gma` or addon folder on the window, or open them with a double-click.
- **Textures**: every texture of the game with its role and format, previewed per channel, exported to PNG or converted to VTF.
- **Sounds**: the game's audio exported into a named folder tree (voices by language and conversation, effects by event), without duplicates, with tags and an index.
- **Selection**: a separate addon holding only the models listed in a text file.
- **glTF**: one `.glb` per model, for Blender, Godot, Unity and other tools.

Long jobs wait in a queue and run one at a time; a whole-game export can be cancelled and resumes where it stopped.

| Models | Textures |
| --- | --- |
| ![The models page: the props catalogue, a preview and the inspector](docs/screenshots/models.webp) | ![The textures page: a texture, its format and the materials that use it](docs/screenshots/textures.webp) |

The interface is in French.

## Install

Download `Omni-Setup-<version>.exe` (installer) or `Omni-<version>-windows.zip` (portable) from the [releases](https://github.com/WissemBad/omni/releases), start Omni, then add a game on the **Jeux** page. The installer can also open `.mdl` and `.gma` files with Omni on a double-click. `SHA256SUMS.txt` lists the checksums of both files. A short guide in French is in [docs/mode-emploi.md](docs/mode-emploi.md).

Requirements: Windows 10 or 11 with the WebView2 runtime (the installer adds it when it is missing), a copy of the game, Garry's Mod for the model conversion.

## Where files go

Omni keeps everything it writes in one folder, `Documents\Omni` by default (the settings or `omni-cli home set <folder>` move it):

| Folder | Content |
| --- | --- |
| `exports\<game>\` | What you take away: `garrysmod-addon`, `gltf`, `sounds`, `textures`, the `.gma` archive |
| `workspace\` | What omni manages (settings, catalogs, caches, tools, logs). Safe to ignore |

The application itself holds no data.

## Command line

`omni-cli.exe`, next to `Omni.exe`, does the same work without a window: `omni-cli --help` lists its commands (`convert`, `batch`, `gltf`, `pm-outfit`, `sounds`, `deploy`, `gma`...).

## Development

Requirements: Rust (rustup, with the MSVC toolchain on Windows), [Bun](https://bun.sh) and a token with `read:packages` in your user `.npmrc` for `@wissem-industries/ui`.

```powershell
cd web; bun install; bun run build; cd ..     # the interface
cargo run --release -p omni-app               # the window
cargo run --release -p omni -- ui             # or the browser
.\scripts\check.ps1                           # every check of CI (-Fast: without the interface)
```

The tests run in throwaway Omni folders, on a synthetic game (`crates/testgame`): no game file is needed. Point `OMNI_HOME` at a throwaway folder when you run a command that writes exports. The engine also builds and runs on Linux, for its tests.

[docs/architecture.md](docs/architecture.md) explains how the code is organised, [docs/release.md](docs/release.md) how a release is made. Versions follow Semantic Versioning and changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). The convex decomposition ([crates/miniacd](crates/miniacd)) and the Wwise Vorbis reader ([crates/formats/src/ww2ogg](crates/formats/src/ww2ogg)) come from other projects, whose licences are given in their folders. omni contains no asset of any game; *007 First Light*, *Garry's Mod* and the other names belong to their owners and omni is not affiliated with them.
