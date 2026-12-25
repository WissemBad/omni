# Contributing

Bug reports, fixes and support for more games are welcome. For anything larger than a fix, open an issue first so the approach can be agreed on before you spend time on it.

## Setup

Follow [Development](README.md#development) in the README. The interface depends on `@wissem-industries/ui`, published on GitHub Packages: GitHub requires a token with `read:packages` in your user `.npmrc` even for public packages.

## How the code is organised

- `crates/formats` parses the files of games and writes the output formats. Every parser checks sizes before allocating and is covered by `fuzz.rs`.
- `crates/omni/src/sources` reads a game. The trait `Source` is the contract; a source produces the neutral model of `ir.rs`.
- `crates/omni/src/targets` writes Garry's Mod, glTF and audio files from that model and knows no game. `targets/shading.rs` is how every target reads a material.
- `crates/omni/src/server` is the local API and the queue of jobs; `crates/app` is the window.
- `web/` is the interface (Nuxt 4, Nuxt UI 4, Wissem UI). It only talks to the API and only shows the tools the current source declares.

More detail in [docs/architecture.md](docs/architecture.md).

## Rules

- No game file, extracted asset or user data in the repository. Paths come from `crates/omni/src/config.rs`; never build one by hand.
- Windows only. Do not add cross-platform code without discussing it first (the engine builds on Linux for its tests, nothing more).
- Interface text is in French.
- Before changing an output format, convert a batch of props with `OMNI_HOME` pointing at a throwaway folder and compare it with the previous version.

## Checks

GitHub Actions checks the Rust code on Linux and builds and tries the package on Windows; Woodpecker checks the interface. All of them must pass before a pull request is merged. One command runs them locally:

```powershell
.\scripts\check.ps1             # versions, format, lints, tests, cargo deny, interface
.\scripts\check.ps1 -Fast       # without the interface
.\scripts\install-hooks.ps1     # git push runs the fast checks first
```

## Pull requests

- Branch from `main` as `feat/…`, `fix/…` or `chore/…`, and use [Conventional Commits](https://www.conventionalcommits.org/) for the title.
- Add a line to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) for every change a user can see.
- Pull requests are squash-merged once the checks are green.
