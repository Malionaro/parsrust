#Requires -Version 5.1
<#
.SYNOPSIS
  ParsRust E2E loopback test: host (--test-pattern) -> client (--headless --save-frame).
  Verifies that frames arrive decoded and the saved PNG is not black/degenerate.
.EXAMPLE
  powershell -File scripts\test-loopback.ps1
#>
param(
    [string]$Exe = "",
    [int]$Port = 47991,
    [string]$Pin = "123456"
)

$ErrorActionPreference = "Stop"

if (-not $Exe) {
    $target = $env:CARGO_TARGET_DIR
    if ($target) { $Exe = Join-Path $target "debug\parsrust.exe" }
    else { $Exe = Join-Path $PSScriptRoot "..\target\debug\parsrust.exe" }
}
if (-not (Test-Path $Exe)) {
    Write-Host "Binary not found, building debug..." -ForegroundColor Yellow
    Push-Location (Join-Path $PSScriptRoot "..")
    cargo build
    Pop-Location
}

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-e2e" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$png = Join-Path $logDir "frame.png"
if (Test-Path $png) { Remove-Item $png }

Write-Host "Starting host on 127.0.0.1:$Port (test pattern, auto-accept)..."
$hostProc = Start-Process -FilePath $Exe `
    -ArgumentList @("host","--listen","127.0.0.1:$Port","--pin",$Pin,"--auto-accept","--test-pattern","--fps","15","--seconds","15") `
    -RedirectStandardOutput (Join-Path $logDir "host.log") `
    -RedirectStandardError (Join-Path $logDir "host.err.log") `
    -PassThru -NoNewWindow

Start-Sleep -Seconds 2

Write-Host "Running headless client for 6s..."
& $Exe client --host "127.0.0.1:$Port" --pin $Pin --headless --fps 15 --seconds 6 --save-frame $png --accept-host-key *>&1 |
    Tee-Object -FilePath (Join-Path $logDir "client.log")
$clientExit = $LASTEXITCODE

try { Wait-Process -Id $hostProc.Id -Timeout 20 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }

Write-Host "--- host.log ---"
Get-Content (Join-Path $logDir "host.log") -ErrorAction SilentlyContinue
Write-Host "--- host.err.log (tail) ---"
Get-Content (Join-Path $logDir "host.err.log") -Tail 5 -ErrorAction SilentlyContinue

if ($clientExit -ne 0) { Write-Host "FAIL: client exit $clientExit" -ForegroundColor Red; exit 1 }
if (-not (Test-Path $png)) { Write-Host "FAIL: no frame PNG saved" -ForegroundColor Red; exit 1 }

Add-Type -AssemblyName System.Drawing
$bmp = [System.Drawing.Bitmap]::new($png)
$colors = [System.Collections.Generic.HashSet[string]]::new()
for ($y = 0; $y -lt $bmp.Height; $y += 17) {
    for ($x = 0; $x -lt $bmp.Width; $x += 13) {
        [void]$colors.Add($bmp.GetPixel($x, $y).ToArgb().ToString())
    }
}
Write-Host ("PNG {0}x{1}, distinct sampled colors: {2}" -f $bmp.Width, $bmp.Height, $colors.Count)
$bmp.Dispose()

if ($colors.Count -lt 20) { Write-Host "FAIL: frame looks black/degenerate" -ForegroundColor Red; exit 1 }

# Audio: test-pattern host sends a 440 Hz tone (RMS ~0.354). The headless
# client must report decoded audio packets with measurable energy.
$audioLine = Select-String -Path (Join-Path $logDir "client.log") -Pattern "AUDIO_OK frames=(\d+) samples=\d+ rms=([\d.]+) av_offset_ms=([\d.]+)" | Select-Object -Last 1
if (-not $audioLine) { Write-Host "FAIL: no AUDIO_OK line from client" -ForegroundColor Red; exit 1 }
$audioFrames = [int]$audioLine.Matches.Groups[1].Value
$audioRms = [double]$audioLine.Matches.Groups[2].Value
$avOffset = $audioLine.Matches.Groups[3].Value
Write-Host "AUDIO frames=$audioFrames rms=$audioRms av_offset_ms=$avOffset"
if ($audioFrames -lt 50 -or $audioRms -lt 0.1) { Write-Host "FAIL: audio too little/silent (frames=$audioFrames rms=$audioRms)" -ForegroundColor Red; exit 1 }

Write-Host "LOOPBACK OK" -ForegroundColor Green
exit 0
