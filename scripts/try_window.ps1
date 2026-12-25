<#
.SYNOPSIS
    Opens the packaged window for a few seconds in a throwaway Omni folder, and checks that it really works.

.DESCRIPTION
    The server answers, a second launch on a file shows it in the same window, closing the window ends the program and
    its size is remembered. -Picture keeps a screenshot of the window.
#>
param(
    [string]$Program = 'dist\Omni\Omni.exe',
    [string]$Picture = ''
)

$ErrorActionPreference = 'Stop'
if (Get-Process Omni -ErrorAction SilentlyContinue) { throw 'omni is open: close it first' }
$Program = (Resolve-Path $Program).Path
$folder = Join-Path ([IO.Path]::GetTempPath()) "omni-window-$PID"
$addon = Join-Path $folder 'an addon'
New-Item -ItemType Directory -Force (Join-Path $addon 'models') | Out-Null
$before = $env:OMNI_HOME
$env:OMNI_HOME = $folder

function Wait-For([string]$What, [scriptblock]$Found) {
    foreach ($i in 1..120) {
        $r = & $Found
        if ($r) { return $r }
        Start-Sleep -Milliseconds 500
    }
    $log = Join-Path $folder 'workspace\logs\omni.log'
    if (Test-Path $log) { Get-Content $log -Tail 40 | Write-Host }
    throw "$What : nothing after 60 s"
}

$omni = Start-Process $Program -PassThru
try {
    $run = Wait-For 'server' {
        if ($omni.HasExited) { throw "omni stopped (code $($omni.ExitCode))" }
        $file = Join-Path $folder 'workspace\state\run.json'
        if (Test-Path $file) { Get-Content $file -Raw | ConvertFrom-Json }
    }
    $base = "http://127.0.0.1:$($run.port)"
    $system = Invoke-RestMethod "$base/api/system"
    Write-Host "omni $($system.version) on $base"
    Wait-For 'window' { $omni.Refresh(); $omni.MainWindowHandle -ne 0 } | Out-Null
    # the page keeps a stream of the jobs open: its WebView2 process is there once the interface runs
    Wait-For 'web view' { Test-Path (Join-Path $folder 'workspace\webview\EBWebView') } | Out-Null
    Start-Sleep -Seconds 5

    $second = Start-Process $Program -ArgumentList "`"$addon`"" -PassThru
    if (-not $second.WaitForExit(30000)) { throw 'a second launch does not end' }
    Start-Sleep -Seconds 4
    if ($Picture) {
        Add-Type -AssemblyName System.Drawing, System.Windows.Forms
        $screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
        $image = New-Object Drawing.Bitmap $screen.Width, $screen.Height
        [Drawing.Graphics]::FromImage($image).CopyFromScreen($screen.Location, [Drawing.Point]::Empty, $screen.Size)
        $image.Save($Picture)
    }

    $omni.Refresh()
    if (-not $omni.CloseMainWindow()) { throw 'the window cannot be closed' }
    if (-not $omni.WaitForExit(30000)) { throw 'omni still runs after its window is closed' }
    if (-not (Test-Path (Join-Path $folder 'workspace\config\window.json'))) { throw 'the size of the window is not remembered' }
    if (Test-Path (Join-Path $folder 'workspace\state\run.json')) { throw 'run.json is left behind' }
    Write-Host 'The window works.' -ForegroundColor Green
}
finally {
    if (-not $omni.HasExited) { $omni.Kill() }
    $env:OMNI_HOME = $before
    Start-Sleep -Seconds 1
    Remove-Item $folder -Recurse -Force -ErrorAction SilentlyContinue
}
