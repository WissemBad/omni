<#
.SYNOPSIS
    CI only: installs dist\Omni-Setup-<version>.exe over a stand-in for omni 1.x the way the updater does, then removes it.

.DESCRIPTION
    It installs omni for the current user for real, so it refuses to run outside CI.
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
if (-not $env:CI) { throw 'this script installs and uninstalls omni for real: it only runs in CI' }

function Assert([string]$What, [bool]$Ok) {
    if (-not $Ok) { throw "installer: $What" }
    Write-Host "ok  $What"
}
function Default-Value([string]$Key) {
    (Get-ItemProperty "Registry::HKEY_CURRENT_USER\Software\Classes\$Key" -ErrorAction SilentlyContinue).'(default)'
}

$setup = "dist\Omni-Setup-$(cargo xtask version).exe"
$app = "$env:LOCALAPPDATA\Programs\Omni"
$env:OMNI_HOME = Join-Path ([IO.Path]::GetTempPath()) 'omni-installer'
New-Item -ItemType Directory -Force "$app\_internal", "$app\web\_nuxt" | Out-Null
'1.x' | Set-Content "$app\Omni.exe", "$app\_internal\python312.dll", "$app\web\_nuxt\old.js"

# the flags of the updater (crates/omni/src/update.rs), and the box of the file associations ticked
$log = Join-Path ([IO.Path]::GetTempPath()) 'omni-setup.log'
$run = Start-Process $setup -Wait -PassThru -ArgumentList '/SILENT', '/SUPPRESSMSGBOXES', '/CLOSEAPPLICATIONS', '/RESTARTAPPLICATIONS', '/TASKS=associate', "/LOG=`"$log`""
if ($run.ExitCode -ne 0) { Get-Content $log -Tail 40 | Write-Host }
Assert 'the installation succeeds' ($run.ExitCode -eq 0)
Assert 'Python is gone' (-not (Test-Path "$app\_internal"))
Assert 'the old interface is gone' (-not (Test-Path "$app\web\_nuxt\old.js"))
Assert 'the interface is there' (Test-Path "$app\web\200.html")
Assert '.mdl opens with omni' ((Default-Value '.mdl') -eq 'Omni.Model')
Assert '.gma opens with omni' ((Default-Value '.gma') -eq 'Omni.Addon')
Assert 'the command is the installed program' ((Default-Value 'Omni.Model\shell\open\command') -eq "`"$app\Omni.exe`" `"%1`"")

$omni = $null
foreach ($i in 1..60) {
    $omni = Get-Process Omni -ErrorAction SilentlyContinue
    if ($omni -and (Test-Path "$env:OMNI_HOME\workspace\state\run.json")) { break }
    Start-Sleep -Milliseconds 500
}
Assert 'omni comes back after an update' ([bool]$omni)
$omni | Stop-Process -Force
$omni | Wait-Process -Timeout 20 -ErrorAction SilentlyContinue

Start-Process "$app\unins000.exe" -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES'
foreach ($i in 1..40) { if (Test-Path "$app\Omni.exe") { Start-Sleep -Milliseconds 500 } else { break } }
Assert 'uninstalling removes the program' (-not (Test-Path "$app\Omni.exe"))
Assert 'uninstalling removes the associations' (-not (Default-Value '.mdl'))
Assert 'uninstalling keeps the data' (Test-Path "$env:OMNI_HOME\workspace")
Remove-Item $env:OMNI_HOME -Recurse -Force -ErrorAction SilentlyContinue
Write-Host 'The installer works.' -ForegroundColor Green
