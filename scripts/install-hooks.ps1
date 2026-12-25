<#
.SYNOPSIS
    Installs the git hooks of the repository: a pre-push that runs scripts\check.ps1 -Fast.
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
git config core.hooksPath scripts/hooks
Write-Host 'Hooks installed: git push now runs scripts\check.ps1 -Fast first.' -ForegroundColor Green
