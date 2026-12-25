<#
.SYNOPSIS
    Compiles the installer of the packaged program: dist\Omni -> dist\Omni-Setup-<version>.exe. Needs Inno Setup 6.
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

$iscc = @(
    (Get-Command iscc -ErrorAction SilentlyContinue).Source
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 (ISCC.exe) not found' }
$version = cargo xtask version
if ($LASTEXITCODE -ne 0) { throw 'cargo xtask version failed' }
& $iscc /Qp "/DAppVersion=$version" packaging\omni.iss
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed (exit code $LASTEXITCODE)" }
Write-Host "dist\Omni-Setup-$version.exe"
