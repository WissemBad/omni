<#
.SYNOPSIS
    Builds the Windows installer, the portable archive and SHA256SUMS.txt of a release, and publishes it.

.DESCRIPTION
    Run it on Windows, from a clean checkout of the release commit:

        cargo xtask release 2.1.0       # in the chore(release) pull request, then merge it
        git tag -a v2.1.0 -m v2.1.0 ; git push origin v2.1.0
        .\scripts\build_release.ps1 2.1.0 -Publish

    Needs Bun (with a read:packages token for @wissem-industries/ui in ~/.npmrc), Rust with the MSVC toolchain
    (Visual Studio Build Tools, "Desktop development with C++"), Inno Setup 6 and the GitHub CLI.
    Without -Publish the files are only written to dist\.

    OMNI_RELEASE_KEY names the file of the release key (cargo xtask keygen, kept offline): SHA256SUMS.txt is signed
    with it into SHA256SUMS.txt.sig, which the updater requires. -Publish refuses to run without it.
    Set it in the environment or in a .env file at the repository root (OMNI_RELEASE_KEY=C:\path\to\omni-release.key).
#>
param(
    [Parameter(Mandatory)][string]$Version,
    [switch]$Publish
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

function Step([string]$Name, [scriptblock]$Body) {
    Write-Host "== $Name" -ForegroundColor Cyan
    $global:LASTEXITCODE = 0
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (exit code $LASTEXITCODE)" }
}

Step 'Versions agree' {
    cargo xtask check
    $declared = cargo xtask version
    if ($declared -ne $Version) { throw "Cargo.toml says $declared, not $Version" }
}

# OMNI_RELEASE_KEY may also be a line of the .env file at the repository root (ignored by git)
if (-not $env:OMNI_RELEASE_KEY -and (Test-Path .env)) {
    $line = Get-Content .env | Where-Object { $_ -match '^\s*OMNI_RELEASE_KEY\s*=' } | Select-Object -First 1
    if ($line) { $env:OMNI_RELEASE_KEY = ($line -replace '^\s*OMNI_RELEASE_KEY\s*=\s*', '').Trim().Trim('"', "'") }
}
$sign = [bool]$env:OMNI_RELEASE_KEY
if ($sign -and -not (Test-Path $env:OMNI_RELEASE_KEY)) { throw "OMNI_RELEASE_KEY: $env:OMNI_RELEASE_KEY does not exist" }
if ($Publish -and -not $sign) {
    throw 'OMNI_RELEASE_KEY (path of the release key, cargo xtask keygen) is required to publish: the updater refuses unsigned releases'
}
if ($sign) {
    Step 'Release key is the one the app trusts' { cargo xtask check-key $env:OMNI_RELEASE_KEY }
}

if ($Publish) {
    Step 'Release commit is tagged and the tree is clean' {
        if (git status --porcelain) { throw 'the working tree has changes' }
        $tag = git rev-parse "v$Version^{commit}" 2>$null
        if ($LASTEXITCODE -ne 0) { throw "the tag v$Version does not exist: create and push it first" }
        if ($tag -ne (git rev-parse HEAD)) { throw "v$Version does not point at the checked out commit" }
        $global:LASTEXITCODE = 0
    }
}

Step 'Interface' {
    Push-Location web
    try {
        bun install --frozen-lockfile
        if ($LASTEXITCODE -eq 0) { bun run build }
    }
    finally { Pop-Location }
}

Step 'Tests' { cargo test --workspace --locked }

Step 'Programs' { cargo build --release --locked -p omni-app -p omni }

Step 'Package' { cargo xtask package }

Step 'Smoke test of the package' { cargo xtask smoke }

Step 'Window' { & "$PSScriptRoot\try_window.ps1" }

Step 'Installer and archive' {
    & "$PSScriptRoot\build_installer.ps1"
    $zip = "dist\Omni-$Version-windows.zip"
    Compress-Archive -Path dist\Omni\* -DestinationPath $zip -Force
    $sums = Get-ChildItem "dist\Omni-Setup-$Version.exe", $zip | ForEach-Object {
        "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)"
    }
    # LF line endings, so that `sha256sum -c` reads the file as it is
    [IO.File]::WriteAllText((Join-Path (Get-Location) 'dist\SHA256SUMS.txt'), (($sums -join "`n") + "`n"), [Text.Encoding]::ASCII)
}

if ($sign) {
    Step 'Signature of the sums' { cargo xtask sign $env:OMNI_RELEASE_KEY dist\SHA256SUMS.txt }
}
else {
    Write-Host 'OMNI_RELEASE_KEY is not set: SHA256SUMS.txt is not signed (the updater will refuse this build).' -ForegroundColor Yellow
}

if ($Publish) {
    Step 'Release notes' { cmd /c "cargo xtask notes $Version > dist\notes.md" }
    Step 'Publish' {
        gh release create "v$Version" "dist\Omni-Setup-$Version.exe" "dist\Omni-$Version-windows.zip" dist\SHA256SUMS.txt dist\SHA256SUMS.txt.sig `
            --title "omni v$Version" --notes-file dist\notes.md --verify-tag
    }
}
else {
    Write-Host "Built in dist\ (not published: add -Publish)." -ForegroundColor Green
}
