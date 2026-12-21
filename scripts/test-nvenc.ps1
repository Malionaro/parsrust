#Requires -Version 5.1
<#
.SYNOPSIS
  Issue #4 Nachweis: Host mit --encoder nvenc (GTX 1660) -> Headless-Client.
  Prüft Encoder-Log (NVENC aktiv, kein Fallback), Frames + PNG-Inhalt.
.EXAMPLE
  powershell -File scripts\test-nvenc.ps1
#>
param(
    [string]$Exe = "",
    [int]$Port = 47999
)
$ErrorActionPreference = "Stop"

if (-not $Exe) {
    $target = $env:CARGO_TARGET_DIR
    $candidates = @()
    if ($target) { $candidates += (Join-Path $target "release\parsrust.exe") }
    $candidates += (Join-Path $PSScriptRoot "..\target\release\parsrust.exe")
    $Exe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Exe) { throw "Release-Binary nicht gefunden - erst 'cargo build --release'." }
}

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e\nvenc"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-nvenc" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$png = Join-Path $logDir "frame.png"
if (Test-Path $png) { Remove-Item $png }

Write-Host "Starting host with --encoder nvenc..."
$hostProc = Start-Process -FilePath $Exe `
    -ArgumentList @("host","--listen","127.0.0.1:$Port","--pin","123456","--auto-accept","--test-pattern","--encoder","nvenc","--fps","30","--seconds","14") `
    -RedirectStandardOutput (Join-Path $logDir "host.log") `
    -RedirectStandardError (Join-Path $logDir "host.err.log") `
    -PassThru -NoNewWindow
Start-Sleep -Seconds 2

& $Exe client --host "127.0.0.1:$Port" --pin 123456 --headless --fps 30 --seconds 6 --save-frame $png --no-audio --accept-host-key *>&1 |
    Tee-Object -FilePath (Join-Path $logDir "client.log")
$clientExit = $LASTEXITCODE

try { Wait-Process -Id $hostProc.Id -Timeout 25 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }

$hostLog = Get-Content (Join-Path $logDir "host.log") -Raw
$clientLog = Get-Content (Join-Path $logDir "client.log") -Raw
($hostLog -split "`n" | Select-String "Encoder:|Session aktiv").Line | ForEach-Object { Write-Host $_ }

$fail = @()
if ($hostLog -notmatch "Encoder: NVENC") { $fail += "Host-Log meldet kein 'Encoder: NVENC' (Fallback oder Fehler? host.err.log pruefen)" }
if ($clientExit -ne 0) { $fail += "Client-Exit $clientExit" }
$frames = -1
if ($clientLog -match "CLIENT_OK frames=(\d+)") { $frames = [int]$Matches[1] } else { $fail += "kein CLIENT_OK" }
if ($frames -lt 30) { $fail += "zu wenige Frames: $frames" }
if (-not (Test-Path $png)) { $fail += "kein Frame-PNG" }

if ($fail.Count -eq 0) {
    Add-Type -AssemblyName System.Drawing
    $bmp = [System.Drawing.Bitmap]::new($png)
    $colors = [System.Collections.Generic.HashSet[string]]::new()
    for ($y = 0; $y -lt $bmp.Height; $y += 17) { for ($x = 0; $x -lt $bmp.Width; $x += 13) { [void]$colors.Add($bmp.GetPixel($x, $y).ToArgb().ToString()) } }
    Write-Host "PNG $($bmp.Width)x$($bmp.Height) distinct=$($colors.Count) frames=$frames"
    $bmp.Dispose()
    if ($colors.Count -lt 20) { $fail += "Frame wirkt schwarz/degeneriert" }
}

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    Write-Host "--- host.err.log ---"; Get-Content (Join-Path $logDir "host.err.log") -Tail 10 -ErrorAction SilentlyContinue
    exit 1
}
Write-Host "NVENC OK" -ForegroundColor Green
exit 0
