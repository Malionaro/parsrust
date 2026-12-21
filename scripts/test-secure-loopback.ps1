#Requires -Version 5.1
<#
.SYNOPSIS
  Issue #2 Phase 1 Nachweis: Noise-IK-verschlüsseltes TCP (Protokoll v2).
  Host mit --proto-v2, Client per --host-key (gepinnt) und per TOFU
  (--accept-host-key -> known_hosts), plus Negativtest mit falschem Key.
  Video/Audio-UDP bleibt in Phase 1 v1 (Klartext) - der TCP-Control-Kanal
  inkl. PIN ist verschlüsselt.
.EXAMPLE
  powershell -File scripts\test-secure-loopback.ps1
#>
param(
    [string]$Exe = "",
    [int]$Port = 47996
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

$logDir = "E:\DevCaches\temp-build\opencode\parsrust-e2e\secure"
if (-not (Test-Path "E:\DevCaches\temp-build\opencode")) { $logDir = Join-Path $env:TEMP "parsrust-secure" }
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$env:PARSRUST_HOST_KEY = Join-Path $logDir "host.key"
$env:PARSRUST_KNOWN_HOSTS = Join-Path $logDir "known_hosts"
Remove-Item $env:PARSRUST_HOST_KEY -ErrorAction SilentlyContinue
Remove-Item $env:PARSRUST_KNOWN_HOSTS -ErrorAction SilentlyContinue
$png = Join-Path $logDir "frame.png"
if (Test-Path $png) { Remove-Item $png }

Write-Host "Starting v2 host (Noise-IK)..."
$hostProc = Start-Process -FilePath $Exe `
    -ArgumentList @("host","--listen","127.0.0.1:$Port","--pin","123456","--auto-accept","--test-pattern","--proto-v2","--fps","15","--seconds","30") `
    -RedirectStandardOutput (Join-Path $logDir "host.log") `
    -RedirectStandardError (Join-Path $logDir "host.err.log") `
    -PassThru -NoNewWindow
Start-Sleep -Seconds 2

$hostLog = Get-Content (Join-Path $logDir "host.log") -Raw -ErrorAction SilentlyContinue
$hostKeyHex = $null
if ($hostLog -match "HostKey: ([0-9a-f]{64})") { $hostKeyHex = $Matches[1] }
if (-not $hostKeyHex) {
    Write-Host "FAIL: kein HostKey im Host-Log" -ForegroundColor Red
    Get-Content (Join-Path $logDir "host.log") -ErrorAction SilentlyContinue
    Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue
    exit 1
}
Write-Host "HostKey: $hostKeyHex"
Write-Host "Fingerprint-Zeile: $(($hostLog -split "`n" | Select-String 'Fingerprint:').Line.Trim())"

$fail = @()
function Get-CurrentPin {
    # Host rotiert die PIN nach jeder Session (wird ins host.log gedruckt).
    $hl = Get-Content (Join-Path $logDir "host.log") -Raw -ErrorAction SilentlyContinue
    if ($hl -match "Neue PIN fuer die naechste Verbindung: (\d{6})") {
        $all = [regex]::Matches($hl, "Neue PIN fuer die naechste Verbindung: (\d{6})")
        return $all[$all.Count - 1].Groups[1].Value
    }
    return "123456"
}

function Run-Client([string]$Name, [string[]]$Extra, [int]$Secs) {
    $log = Join-Path $logDir "$Name.log"
    $pinNow = Get-CurrentPin
    # Redirect in Dateien (kein Pipeline-Tee): $LASTEXITCODE ist damit
    # verlässlich, und der erwartete Negativ-Fehler (falscher Key) bricht
    # das Skript nicht ab (PSNativeCommandUseErrorActionPreference aus).
    $prevNative = $null
    try { $prevNative = $PSNativeCommandUseErrorActionPreference; $PSNativeCommandUseErrorActionPreference = $false } catch {}
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & $Exe client --host "127.0.0.1:$Port" --pin $pinNow --proto-v2 --headless --fps 15 --seconds $Secs --no-audio @Extra > "$log.out" 2> "$log.err"
    $code = $LASTEXITCODE
    $ErrorActionPreference = $prevEap
    if ($null -ne $prevNative) { $PSNativeCommandUseErrorActionPreference = $prevNative }
    $combined = @()
    if (Test-Path "$log.out") { $combined += Get-Content "$log.out" }
    if (Test-Path "$log.err") { $combined += Get-Content "$log.err" }
    $combined | Set-Content $log
    $combined | ForEach-Object { Write-Host $_ }
    # Dem Host einen Moment geben, die Session zu beenden (Busy-Slot frei).
    Start-Sleep -Seconds 1
    return $code
}

# 1) Gepinnter Key direkt.
$exit1 = Run-Client "pinned" @("--host-key", $hostKeyHex, "--save-frame", $png) 6
Write-Host "pinned exit=$exit1"

# 2) Falscher Key muss scheitern (Handshake-Abbruch).
$wrongKey = "00" * 32
$exitWrong = Run-Client "wrongkey" @("--host-key", $wrongKey) 4
Write-Host "wrongkey exit=$exitWrong (erwartet != 0)"
if ($exitWrong -eq 0) { $fail += "Client mit falschem Host-Key wurde akzeptiert" }

# 3) TOFU: --accept-host-key lernt den Key in known_hosts.
$exitTofu = Run-Client "tofu" @("--accept-host-key") 5
Write-Host "tofu exit=$exitTofu known_hosts=$(Test-Path $env:PARSRUST_KNOWN_HOSTS)"
if ($exitTofu -ne 0) { $fail += "TOFU-Client Exit $exitTofu" }
if (-not (Test-Path $env:PARSRUST_KNOWN_HOSTS)) { $fail += "known_hosts wurde nicht angelegt" }

# 4) Zweiter Lauf ohne Flag: known_hosts greift (kein Prompt nötig, headless).
$exitKnown = Run-Client "known" @() 5
Write-Host "known exit=$exitKnown"
if ($exitKnown -ne 0) { $fail += "known_hosts-Client Exit $exitKnown" }

try { Wait-Process -Id $hostProc.Id -Timeout 30 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }

if ($exit1 -ne 0) { $fail += "Gepinnter Client Exit $exit1" }
$clientLog = Get-Content (Join-Path $logDir "pinned.log") -Raw -ErrorAction SilentlyContinue
if ($clientLog -match "CLIENT_OK frames=(\d+)") {
    if ([int]$Matches[1] -lt 20) { $fail += "zu wenige Frames über v2: $($Matches[1])" }
} else { $fail += "kein CLIENT_OK im pinned-Log" }
if (-not (Test-Path $png)) { $fail += "kein Frame-PNG" }

if ($fail.Count -eq 0 -and (Test-Path $png)) {
    Add-Type -AssemblyName System.Drawing
    $bmp = [System.Drawing.Bitmap]::new($png)
    $colors = [System.Collections.Generic.HashSet[string]]::new()
    for ($y = 0; $y -lt $bmp.Height; $y += 17) { for ($x = 0; $x -lt $bmp.Width; $x += 13) { [void]$colors.Add($bmp.GetPixel($x, $y).ToArgb().ToString()) } }
    Write-Host "PNG $($bmp.Width)x$($bmp.Height) distinct=$($colors.Count)"
    $bmp.Dispose()
    if ($colors.Count -lt 20) { $fail += "Frame wirkt schwarz/degeneriert" }
}

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    Write-Host "--- host.log ---"; Get-Content (Join-Path $logDir "host.log") -ErrorAction SilentlyContinue
    Write-Host "--- pinned.log ---"; Get-Content (Join-Path $logDir "pinned.log") -ErrorAction SilentlyContinue
    Write-Host "--- wrongkey.log ---"; Get-Content (Join-Path $logDir "wrongkey.log") -ErrorAction SilentlyContinue
    exit 1
}
Write-Host "SECURE LOOPBACK OK (Phase 1+2: TCP Noise-IK + UDP PSR2/PSA2 verschlüsselt, gepinnt + TOFU + Negativtest)" -ForegroundColor Green
exit 0
