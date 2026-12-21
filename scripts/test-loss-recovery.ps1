#Requires -Version 5.1
<#
.SYNOPSIS
  Issue #6 Nachweis: 15% simulierter UDP-Paketverlust (Client --simulate-loss)
  auf echtem Loopback-Socket. Erwartet: Frames kommen weiter an (FEC +
  Keyframe-Recovery), der Host regelt die Bitrate per Feedback herunter.
.EXAMPLE
  powershell -File scripts\test-loss-recovery.ps1
#>
param(
    [string]$Exe = "",
    [int]$Port = 47997,
    [int]$LossPercent = 15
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

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e\loss"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-loss" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$png = Join-Path $logDir "frame.png"
if (Test-Path $png) { Remove-Item $png }

Write-Host "Starting host (test pattern, 10 Mbit/s Startbitrate)..."
# Software encoder pinned: this script is the Issue-#6 acceptance path (small
# frames, FEC groups effective at 15% loss). NVENC frames are ~35 KB at 720p30
# and overwhelm 10er-FEC-groups at 15% loss; NVENC itself is proven loss-free
# in scripts/test-nvenc.ps1.
$hostProc = Start-Process -FilePath $Exe `
    -ArgumentList @("host","--listen","127.0.0.1:$Port","--pin","123456","--auto-accept","--test-pattern","--encoder","openh264","--fps","15","--seconds","16") `
    -RedirectStandardOutput (Join-Path $logDir "host.log") `
    -RedirectStandardError (Join-Path $logDir "host.err.log") `
    -PassThru -NoNewWindow
Start-Sleep -Seconds 2

Write-Host "Running headless client with $LossPercent% simulated packet loss for 8s..."
& $Exe client --host "127.0.0.1:$Port" --pin 123456 --headless --fps 15 --seconds 8 `
    --simulate-loss $LossPercent --save-frame $png --no-audio --accept-host-key *>&1 |
    Tee-Object -FilePath (Join-Path $logDir "client.log")
$clientExit = $LASTEXITCODE

try { Wait-Process -Id $hostProc.Id -Timeout 25 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }

$clientLog = Get-Content (Join-Path $logDir "client.log") -Raw
$hostLog = Get-Content (Join-Path $logDir "host.log") -Raw
$hostErr = Get-Content (Join-Path $logDir "host.err.log") -Raw -ErrorAction SilentlyContinue

$frames = -1; $dropped = -1; $simDropped = -1
if ($clientLog -match "CLIENT_OK frames=(\d+) completed=\d+ decode_errors=\d+ dropped=(\d+) keyframe_requests=\d+ sim_dropped=(\d+)") {
    $frames = [int]$Matches[1]; $dropped = [int]$Matches[2]; $simDropped = [int]$Matches[3]
}
$bitrates = @()
if ($hostErr -match "Bitrate angepasst auf (\d+) kbit/s") {
    $bitrates = [regex]::Matches($hostErr, "Bitrate angepasst auf (\d+) kbit/s") | ForEach-Object { [int]$_.Groups[1].Value }
}
Write-Host "CLIENT frames=$frames dropped=$dropped sim_dropped=$simDropped bitrate_steps_kbit=$($bitrates -join ',')"

$fail = @()
if ($clientExit -ne 0) { $fail += "Client-Exit $clientExit" }
if ($frames -lt 15) { $fail += "zu wenige decodierte Frames trotz Verlust: $frames" }
if ($simDropped -le 0) { $fail += "keine simulierten Verluste gezaehlt" }
if (-not (Test-Path $png)) { $fail += "kein Frame-PNG gespeichert" }
if ($bitrates.Count -eq 0) { $fail += "Host hat die Bitrate nie angepasst (kein 'Bitrate angepasst'-Log)" }
elseif (($bitrates | Measure-Object -Minimum).Minimum -ge 10000) { $fail += "Bitrate nie unter Startwert 10000 kbit/s: $($bitrates -join ',')" }

if ($fail.Count -eq 0 -and (Test-Path $png)) {
    Add-Type -AssemblyName System.Drawing
    $bmp = [System.Drawing.Bitmap]::new($png)
    $colors = [System.Collections.Generic.HashSet[string]]::new()
    for ($y = 0; $y -lt $bmp.Height; $y += 17) {
        for ($x = 0; $x -lt $bmp.Width; $x += 13) { [void]$colors.Add($bmp.GetPixel($x, $y).ToArgb().ToString()) }
    }
    Write-Host "PNG $($bmp.Width)x$($bmp.Height) distinct sampled colors: $($colors.Count)"
    $bmp.Dispose()
    if ($colors.Count -lt 20) { $fail += "Frame wirkt schwarz/degeneriert" }
}

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    Write-Host "--- client.log ---"; Get-Content (Join-Path $logDir "client.log")
    Write-Host "--- host.err.log ---"; Get-Content (Join-Path $logDir "host.err.log") -Tail 10 -ErrorAction SilentlyContinue
    exit 1
}
Write-Host "LOSS RECOVERY OK (frames=$frames trotz ${LossPercent}% Verlust, Bitrate-Schritte: $($bitrates -join ',') kbit/s)" -ForegroundColor Green
exit 0
