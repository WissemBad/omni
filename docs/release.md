# Release process

Pull requests and `main` are checked by GitHub Actions ([check.yml](../.github/workflows/check.yml)): the engine on Linux, then the real package on Windows, with its window and its installer tried. Woodpecker checks the interface. Releases are built, signed and published from a Windows PC with `scripts/build_release.ps1`.

## Cutting a release

```powershell
cargo xtask release <x.y.z>                  # versions and CHANGELOG
# commit as "chore(release): vX.Y.Z", open the pull request, wait for the checks, merge
git switch main; git pull
git tag -a vX.Y.Z -m vX.Y.Z; git push origin vX.Y.Z
.\scripts\build_release.ps1 <x.y.z> -Publish  # installer, archive, signed checksums, GitHub release
```

`cargo xtask check` (run by CI) fails when the files disagree on the version. The script needs Bun, Rust with the MSVC toolchain (Visual Studio Build Tools, "Desktop development with C++"), Inno Setup 6 and the GitHub CLI. Without `-Publish` it only writes the files to `dist\`.

What it does, in order: versions and release key checked, the tag must be the checked out commit and the tree clean, interface, tests, programs, package (`cargo xtask package`), the package converts a synthetic game (`cargo xtask smoke`), its window opens and closes (`scripts/try_window.ps1`), installer, archive, checksums, signature, GitHub release.

## Signed updates

The updater installs a release only when `SHA256SUMS.txt` carries a valid ed25519 signature (`SHA256SUMS.txt.sig`, made with the release key) and the installer's SHA-256 is listed. The installer's name, which the signature covers, must be the announced version, newer than the installed one. The public key is `RELEASE_KEY` in `crates/omni/src/update.rs`.

The secret key (`cargo xtask keygen <file>`) is kept offline and passed to the release script as `OMNI_RELEASE_KEY`, the path of its file, in the environment or in a `.env` file at the root. Losing it means installed copies refuse every later update: keep a backup.
