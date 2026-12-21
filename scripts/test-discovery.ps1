#Requires -Version 5.1
<#
.SYNOPSIS
  Issue #10 Nachweis: Host kündigt sich per mDNS an (_parsrust._tcp, ohne PIN),
  der Client findet ihn per --discover und streamt ohne manuell eingegebene IP.
.EXAMPLE
  powershell -File scripts\test-discovery.ps1
#>
param(
    [string]$Exe = "",
    [int]$Port = 47998,
    [string]$Pin = "123456"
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

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e\discovery"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-discovery" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$png = Join-Path $logDir "frame.png"
if (Test-Path $png) { Remove-Item $png }

Write-Host "Starting host on 127.0.0.1:$Port (mDNS announcement expected)..."
$hostProc = Start-Process -FilePath $Exe `
    -ArgumentList @("host","--listen","0.0.0.0:$Port","--pin",$Pin,"--auto-accept","--test-pattern","--fps","15","--seconds","16") `
    -RedirectStandardOutput (Join-Path $logDir "host.log") `
    -RedirectStandardError (Join-Path $logDir "host.err.log") `
    -PassThru -NoNewWindow
Start-Sleep -Seconds 2

Write-Host "Running discovering headless client (no --host)..."
& $Exe client --discover --pin $Pin --headless --fps 15 --seconds 5 --save-frame $png --no-audio --accept-host-key *>&1 |
    Tee-Object -FilePath (Join-Path $logDir "client.log")
$clientExit = $LASTEXITCODE

try { Wait-Process -Id $hostProc.Id -Timeout 25 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }

$clientLog = Get-Content (Join-Path $logDir "client.log") -Raw
$hostLog = Get-Content (Join-Path $logDir "host.log") -Raw
Write-Host "--- host.log (Auszug) ---"
($hostLog -split "`n" | Select-String "mDNS|Session aktiv").Line

$fail = @()
if ($clientLog -notmatch "Discovery: \d+ ParsRust-Host\(s\) gefunden") { $fail += "keine Discovery-Ausgabe im Client-Log" }
if ($clientLog -notmatch "CLIENT_OK frames=(\d+)") { $fail += "kein CLIENT_OK" }
elseif ([int]$Matches[1] -lt 10) { $fail += "zu wenige Frames: $($Matches[1])" }
if ($hostLog -notmatch "angekündigt") { $fail += "Host-Log meldet keine mDNS-Ankündigung" }
if ($clientExit -ne 0) { $fail += "Client-Exit $clientExit" }
if (-not (Test-Path $png)) { $fail += "kein Frame-PNG" }

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    Write-Host "--- client.log ---"; Get-Content (Join-Path $logDir "client.log")
    exit 1
}
Write-Host "DISCOVERY OK (Host gefunden + gestreamt ohne IP-Eingabe)" -ForegroundColor Green
exit 0
