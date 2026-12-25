<#
.SYNOPSIS
    Every check of a pull request, locally: what CI runs (.github/workflows/check.yml and .woodpecker/check.yml).

.DESCRIPTION
    .\scripts\check.ps1            # everything
    .\scripts\check.ps1 -Fast      # without the interface
    .\scripts\install-hooks.ps1 makes git push run the fast checks. Needs Rust and, for the interface, `bun install` in web\.
#>
param([switch]$Fast)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

function Step([string]$Name, [scriptblock]$Body) {
    Write-Host "== $Name" -ForegroundColor Cyan
    $global:LASTEXITCODE = 0
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (exit code $LASTEXITCODE)" }
}

Step 'Versions agree' { cargo xtask check }
Step 'Rust: format' { cargo fmt --all -- --check }
Step 'Rust: lints' { cargo clippy --workspace --all-targets --locked -- -D warnings }
Step 'Rust: tests' { cargo test --workspace --locked }
Step 'Rust: licences, advisories, sources' {
    if (Get-Command cargo-deny -ErrorAction SilentlyContinue) { cargo deny check }
    else { Write-Host 'cargo-deny is not installed: left to CI' -ForegroundColor Yellow }
}
if (-not $Fast) {
    Step 'Interface: lint, types, tests, build' { Push-Location web; try { bun run check } finally { Pop-Location } }
}
Write-Host 'All checks passed.' -ForegroundColor Green
