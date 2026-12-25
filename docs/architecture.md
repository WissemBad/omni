# Architecture

One Cargo workspace, one program. The desktop window, the local server behind the interface and the command line share the same engine.

```
crates/app       Omni.exe: the desktop window (Tauri, Edge WebView2), one instance, drag and drop, tray, notifications
crates/omni      the engine and omni-cli.exe
  sources/       reads a game: mod.rs is the contract (trait Source), glacier/ and unreal/ implement it
  targets/       writes from the neutral model of ir.rs: source/ (Garry's Mod), gltf.rs, audio.rs; knows no game
  viewer/        opens compiled Source models, with their materials, collision and animations
  server/        the local HTTP API and the queue of jobs
  games.rs       library: identifies a game from its folder, prepares it
  config.rs      where everything is kept; settings.rs, catalog.rs, texcatalog.rs, naming.rs, logs.rs, update.rs...
crates/formats   parsers, codecs and file writers: no configuration, no user interface
crates/miniacd   convex decomposition (vendored, MIT or Apache-2.0)
crates/testgame  a synthetic HITMAN 3 game, for the tests and for trying a package
crates/xtask     release tools (cargo xtask)
web/             the interface: Nuxt 4, built to static files served by the API
packaging/       the Inno Setup script
```

`crates/app` only holds what belongs to a window: on Linux it builds to a program that says so, and everything else builds, runs and is tested there too.

## Data

The application holds no user data. Everything the user owns or derives lives in the **Omni folder** (`Config::home`, `Documents\Omni` by default; `OMNI_HOME`, `omni-cli home set <dir>` or `%LOCALAPPDATA%\omni\home.json` choose another). `config.rs` is the only place that knows the layout; code asks it for a folder and never builds a path by hand.

```
Omni/
  exports/<game>/          what the user takes away (setting paths.exports moves it alone)
    garrysmod-addon/       the addon, linked into garrysmod/addons by a junction
    gltf/ sounds/ textures/    models for Blender, audio (+ index.csv), raw textures
    omni_<game>.gma
  workspace/               what omni manages
    config/                settings.json, games.json, viewer_roots.json, window.json
    state/                 jobs.sqlite (queue and history), run.json
    games/<game>/          catalog.sqlite, textures.sqlite, per-game caches (Unreal: Oodle, mappings, state.json)
    tools/                 StudioMDL-CE, Oodle (downloaded, SHA-256 pinned)
    names/ cache/ sandbox/ preview/ logs/ reports/ updates/ webview/
    assets/Sorted/         resources of a game extracted from its packages (optional, 007 only; setting paths.assets)
```

The folder of omni 1.x is read as it is. Caches whose format changed have a new name and are written again.

## Formats

`crates/formats` holds every parser: textures (TEXT/TEXD, BCn, mips, VTF, PNG, JPEG), audio (Wwise Vorbis to Ogg, Platinum ADPCM, Bink Audio, FLAC, WAV), Wwise banks, RPKG packages, PhysX collision (ALOC), entities, compiled Source models, Unreal containers, and the SMD and glTF writers. A parser never trusts a size: it is checked against the bytes that back it (`limits.rs`) before anything is allocated. `fuzz.rs` feeds every parser random and mutated files, under an allocator that refuses anything above 512 MiB.

`gltf.rs` builds every `.glb`: it checks the arrays (lengths, index range, finite values), converts the frame, normalises tangents and weights, embeds the images and saves the file atomically.

`rpkg.rs` reads RPKG v1 (`GKPR`) and v2 (`2KPR`) packages and their patches: offset table, resource headers (with or without the "states size" field, detected by the table size), references, XOR scrambling and LZ4. HITMAN 3 is read in place (`rpkg_store.rs`); 007 First Light can be extracted, and an interrupted extraction resumes.

`eta.rs` estimates the remaining time of a job, from the weight of the finished items and the speed of the last seconds.

## Collision

The game's own shapes are used when it has some. Otherwise `targets/source/collision.rs` makes one hull per part, a single hull, or a precise decomposition (miniacd; the setting is still called `coacd`, its name in omni 1.x). Hulls are computed exactly on a 10 µm grid (`hull.rs`), so StudioMDL never receives a flat or open one.

## Compiling models

Source models are compiled by StudioMDL-CE, downloaded once and started in a sandbox with its own `gameinfo.txt`. It is tied to omni by a Windows job object, so it never survives it.

## Animations in the viewer

`source_anim.rs` reads compiled Source models (v44-49) and their `.ani`: skeleton, sequences and the per-frame bone transforms of one animation (raw 48/64-bit quaternions, half-float positions, run-length encoded streams scaled per bone, sections and external animation blocks). `viewer/animation.rs` lists the playable sequences of a model and of the models it includes (`targets/source/gmodanim.rs` extracts `m_anm`, `f_anm`, `z_anm` once from Garry's Mod's VPK into `workspace/cache/gmod_anims`) and retargets a sequence onto the viewed skeleton by bone name: rotations on top of the model's own rest pose, only the pelvis moves, scaled by the height ratio; a movement sequence plays its most dynamic blend.

## What the game says about its own data

Two kinds of Glacier resources describe other resources, and `sources/glacier/schema.rs` reads them (parsers in `crates/formats/src/schema.rs`, fuzzed like the others):

- **`CPPT`** (class schema): for each entity class the CRC32 of every property name and its type, plus whether a default is stored. Names are not stored, so a schema cannot name a property, but it says which class owns which id with which type. `omni-cli schema` checks the ids omni reads by hand against it, and with `--audit` every property a template stores. `CBLU` (class blueprint) is only the class name; every blueprint has a schema.
- **`ENUM`**: the game's enumerations (name, members and values, former spellings). omni ties an outfit family to a member of `bond_outfit_variations` when the normalised names are equal (about half of Bond's families).

## Texture roles of Glacier materials

A material instance (MATI) names its texture slots, many of them generically (`mapTexture2D_04`), and the meaning of a generic slot changes with the material class. The class (a `MATE` resource, a compiled shader package) lists its parameters as plain strings: each texture slot followed by what the class calls it (`mapEmissive`, `mapRGB_Mask`, `mapSpecular_R_SpecularLevel_G_Roughness_B_Metallic`...). `crates/formats/src/mate.rs` reads that list, `sources/glacier/slots.rs` keeps it per class and `roles.rs` turns the meaning into a role. Order of authority: explicit slot names (`mapTex_Basecolor`), the class's meaning, the texture's file name, the slot position. The class's placeholder textures (`/constants/`: black, grey) in emissive, translucency, mask and specular slots are dropped, and a material the class left without a base colour keeps the texture named like one.

## Sources

A game is a type that implements `Source` (`sources/mod.rs`), returned by `sources::get`. The API reads nothing else about it: `/api/sources` lists the games with their capabilities (`props`, `characters`, `textures`, `sounds`), and the interface shows only those.

## Format notes (007 First Light, verified on data)

- A sub-mesh's `material_id` indexes the complete reference list of the `.meta`, BORG included.
- Vertices: int16x4 position, an 8-byte skin stream when weighted, then a 12 + 4 x uvSets bytes record (normal, tangent, bitangent, UVs). Z up, metres. Triangle order is already right for Source.
- Textures: TEXT + TEXD, one LZ4 block per mip; BC1/BC3 are copied unchanged into the VTF, BC7/BC5 are re-encoded (Source cannot read them).
- SRM: R specular, G roughness, B metallic. Slot names depend on the material class.
- Outfits: BIN1 templates (TEMP/TBLU), property ids are CRC32 of the property names; a family's variations become bodygroups and skins.
- Audio: WWES (streamed), WWEM (memory), WWEV (events), WBNK (banks: HIRC, DIDX, DATA). Wwise ids are FNV-1 of lower-cased names. Only Play actions name a sound; music switches and dialogue events carry 12-byte decision-tree nodes (key, node or children, weight, probability).

## Jobs

`server/jobs.rs`. Heavy jobs (props, sounds, setup, textures, maintenance) wait in a FIFO queue and run one at a time; light ones (one player model) start at once. An identical job already queued or running is refused (409). Everything (jobs, log tail, every result) is written to `state/jobs.sqlite`; at start a job that was queued or running becomes *interrupted*. `GET /api/jobs/stream` pushes the list (server-sent events) whenever it changes; `/api/jobs/{id}/results` pages the results, `/report` groups failures by cause, `/retry` replays a job (`failed`, `remaining`, `all`).

A model is converted under `logs::guarded`: a panic costs that model, not the job.

## Window and security

The window is single-instance (named mutex and `run.json`; a second launch posts `/api/focus`). It opens at once on a waiting page and the server starts behind it. Closing it while jobs run hides it and keeps omni in the notification area; a notification tells when a job ends.

The server only listens on `127.0.0.1`. It refuses any `Host` that is not loopback (DNS rebinding), any write whose `Origin` is another site, and any `/api` call without the session cookie of this launch (`server/guard.rs`). The page itself has no access to Tauri commands: it only talks to the API. Errors and panics go to `workspace/logs` (`GET /api/diagnostic` bundles them for a bug report).

## Output paths

A model's output path comes from its game path; paths shared by several resources (truncated names, `^…_dynamic` variants, same leaf in two folders) get the end of their hash, so two assets never write the same file. The catalog (`catalog.rs`, versioned by `user_version`) stores the final path.

## Games and preparation

`games.rs` identifies a folder (Glacier: `Runtime/chunk*.rpkg` and the name of the executable; Unreal: `<Project>/Content/Paks` with `.utoc` files and a `*-Shipping.exe`, whose engine version is read from it) and keeps the library (`workspace/config/games.json`). 007 First Light is built in. Adding a game starts a *preparation* job; its state (`workspace/games/<id>/state.json`) carries the signature of the game files, so an update is detected and the game prepared again at launch. `/api/sources` reports `ready` per game; the interface opens a game's pages only then.

## Unreal Engine 5

In `crates/formats/src/unreal`: `iostore.rs` (TOC, blocks, partitions, directory index, container header), `oodle.rs` (the DLL is loaded at run time), `zen.rs` (zen packages, script objects), `reflect.rs` (property layouts read from the executable: UHT registration tables -> `Z_Construct_*` -> `FClassParams` / `FStructParams` / `FEnumParams`, type-specific pointer offset calibrated per executable; own properties first, then the super's; `from_usmap` reads community `.usmap` files, the fallback when the executable yields nothing: a local `.usmap`, else the matching folder of TheNaeem/Unreal-Mappings-Archive), `props.rs` (unversioned properties, native structs), `assets.rs` (bulk data, Texture2D, SoundWave), `mesh.rs` and `skel.rs` (render data).

Geometry stays in Unreal units there; `crates/omni/src/sources/unreal` mirrors Y (left- to right-handed), converts to metres and turns characters to face +Y. Humanoid bones of any rig get canonical names in `targets/source/humanoid.rs`.
