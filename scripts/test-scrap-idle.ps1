#Requires -Version 5.1
<#
.SYNOPSIS
  Issue #5 Nachweis: scrap (DXGI, changed-only) vs. xcap (Polling) bei statischem Desktop.
  Misst gesendete Frames (Host-Log) und Host-CPU (% eines Kerns) waehrend einer
  Headless-Client-Session. Erwartung: scrap sendet bei Stillstand fast nichts
  und belegt deutlich weniger CPU als das pollende xcap (15 fps Dauerframes).
.EXAMPLE
  powershell -File scripts\test-scrap-idle.ps1
#>
param(
    [string]$Exe = "",
    [int]$Seconds = 6,
    [int]$Fps = 15
)
$ErrorActionPreference = "Stop"

if (-not $Exe) {
    # Release is mandatory here: in Debug the 3840x1080 resize/encode alone
    # saturates a core and starves both backends, hiding the polling delta.
    $target = $env:CARGO_TARGET_DIR
    $candidates = @()
    if ($target) { $candidates += (Join-Path $target "release\parsrust.exe") }
    $candidates += (Join-Path $PSScriptRoot "..\target\release\parsrust.exe")
    $Exe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Exe) { throw "Release-Binary nicht gefunden - erst 'cargo build --release'." }
}
if (-not (Test-Path $Exe)) { throw "Binary nicht gefunden: $Exe (erst cargo build)" }

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e\scrap-idle"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-scrap-idle" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null

function Measure-Backend([string]$Backend, [int]$Port) {
    $pin = "123456"
    $stdout = Join-Path $logDir "$Backend-host.log"
    $stderr = Join-Path $logDir "$Backend-host.err.log"
    # --max-width 320 isolates backend polling cost from 4K resize/encode cost:
    # at native size a single changed frame costs ~50 ms CPU on this PC and
    # would mask the changed-only difference we want to measure.
    $hostProc = Start-Process -FilePath $Exe `
        -ArgumentList @("host","--listen","127.0.0.1:$Port","--pin",$pin,"--auto-accept","--capture",$Backend,"--max-width","320","--fps","$Fps","--seconds","$($Seconds + 8)") `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru -NoNewWindow
    Start-Sleep -Seconds 2
    $cpu0 = (Get-Process -Id $hostProc.Id).CPU
    & $Exe client --host "127.0.0.1:$Port" --pin $pin --headless --fps $Fps --seconds $Seconds --no-audio --accept-host-key *>&1 |
        Tee-Object -FilePath (Join-Path $logDir "$Backend-client.log") | Out-Null
    $clientExit = $LASTEXITCODE
    $cpu1 = (Get-Process -Id $hostProc.Id -ErrorAction SilentlyContinue).CPU
    if ($null -eq $cpu1) { $cpu1 = $cpu0 }
    try { Wait-Process -Id $hostProc.Id -Timeout 20 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }
    $frames = -1
    $logText = Get-Content $stdout -Raw -ErrorAction SilentlyContinue
    if ($logText -match "beendet \((\d+) Frames") { $frames = [int]$Matches[1] }
    $cpuPct = [math]::Round((($cpu1 - $cpu0) / $Seconds) * 100, 1)
    [pscustomobject]@{ Backend = $Backend; FramesSent = $frames; CpuPctOneCore = $cpuPct; ClientExit = $clientExit }
}

Write-Host "Messe statischen Desktop ($Seconds s Session, $Fps fps Soll)..."
$scrap = Measure-Backend "scrap" 47995
$xcap  = Measure-Backend "xcap" 47996

$scrap, $xcap | Format-Table -AutoSize | Out-String | Write-Host

$fail = @()
if ($scrap.ClientExit -ne 0 -or $xcap.ClientExit -ne 0) { $fail += "Client-Exit != 0" }
if ($scrap.FramesSent -lt 0 -or $xcap.FramesSent -lt 0) { $fail += "Frames nicht aus Host-Log lesbar" }
if ($xcap.FramesSent -lt $Seconds * 12) { $fail += "xcap-Polling sollte ~$($Seconds*$Fps) Frames senden, waren $($xcap.FramesSent)" }
if ($scrap.FramesSent -ge $xcap.FramesSent) { $fail += "scrap sendet nicht weniger als xcap (scrap=$($scrap.FramesSent) xcap=$($xcap.FramesSent))" }
if ($scrap.CpuPctOneCore -ge 25) { $fail += "scrap Idle-CPU zu hoch: $($scrap.CpuPctOneCore) % eines Kerns" }
if ($scrap.CpuPctOneCore -ge $xcap.CpuPctOneCore) { $fail += "scrap CPU nicht unter xcap (scrap=$($scrap.CpuPctOneCore)% xcap=$($xcap.CpuPctOneCore)%)" }

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    exit 1
}
Write-Host "SCRAP IDLE OK (changed-only: $($scrap.FramesSent) vs. $($xcap.FramesSent) Polling-Frames, CPU $($scrap.CpuPctOneCore)% vs. $($xcap.CpuPctOneCore)%)" -ForegroundColor Green
exit 0
