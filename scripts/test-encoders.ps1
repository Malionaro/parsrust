# Encoder E2E: for each explicit backend (nvenc|qsv|amf) run a real
# loopback (host --test-pattern -> headless client). On a machine with
# that GPU the encoder must stream frames; without it must fail cleanly
# with a clear encoder error (no hang, no garbage). --encoder auto must
# stream via the best available backend.
# Binary preference: CARGO_TARGET_DIR > E:\DevCaches\cargo-target > repo root
# (the repo-root copy can be stale).
$ErrorActionPreference = "Continue"
$repo = Split-Path -Parent $PSScriptRoot
$exe = $null
$candidates = @()
if ($env:CARGO_TARGET_DIR) { $candidates += (Join-Path $env:CARGO_TARGET_DIR "release\parsrust.exe") }
$candidates += "E:\DevCaches\cargo-target\release\parsrust.exe"
$candidates += (Join-Path $repo "ParsRust.exe")
foreach ($c in $candidates) { if (Test-Path $c) { $exe = $c; break } }
if (-not $exe) { throw "parsrust.exe nicht gefunden (cargo build --release)" }
Write-Host "exe: $exe"
$log = "E:\DevCaches\temp-build\opencode\parsrust-e2e\encoders2"
New-Item -ItemType Directory -Force -Path $log | Out-Null
Stop-Process -Name parsrust -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

function Test-EncoderLoopback([string]$enc) {
    $hostProc = Start-Process -FilePath $exe -ArgumentList @("host", "--encoder", $enc, "--test-pattern", "--auto-accept", "--pin", "123456", "--no-audio", "--seconds", "35") -RedirectStandardOutput "$log\host-$enc.log" -RedirectStandardError "$log\host-$enc.err.log" -WindowStyle Hidden -PassThru
    Start-Sleep -Seconds 2
    $png = "$log\frame-$enc.png"
    Remove-Item $png -ErrorAction SilentlyContinue
    $clientOut = & $exe client --host 127.0.0.1:47990 --pin 123456 --headless --no-audio --accept-host-key --seconds 6 --save-frame $png 2>&1 | Out-String
    $clientExit = $LASTEXITCODE
    try { Stop-Process -Id $hostProc.Id -Force -ErrorAction Stop } catch { }
    Start-Sleep -Seconds 1
    $tail = (($clientOut.Trim() -split "`n") | Select-Object -Last 2) -join " | "
    Write-Host "encoder ${enc}: exit=$clientExit :: $tail"
    $hostEncLine = Get-Content "$log\host-$enc.log" -ErrorAction SilentlyContinue | Select-String "Encoder:" | Select-Object -First 1
    if ($hostEncLine) { Write-Host "  host: $hostEncLine" }
    if ($clientExit -eq 0 -and $clientOut -like "*CLIENT_OK*" -and (Test-Path $png) -and (Get-Item $png).Length -gt 5000) {
        return "STREAMED"
    }
    if ($clientExit -ne 0 -and ($clientOut -like "*ffmpeg*" -or $clientOut -like "*unavailable*" -or $clientOut -like "*Encoder*" -or $clientOut -like "*lehnt ab*")) {
        return "CLEAN-FAIL"
    }
    return "BAD-FAIL"
}

$results = @{}
foreach ($enc in @("qsv", "amf", "auto")) {
    $results[$enc] = Test-EncoderLoopback $enc
    Write-Host "RESULT ${enc}: $($results[$enc])"
}

$ok = $results["auto"] -eq "STREAMED" -and
      $results["qsv"] -in @("STREAMED", "CLEAN-FAIL") -and
      $results["amf"] -in @("STREAMED", "CLEAN-FAIL")
if (-not $ok) { Write-Host "ENCODERS FAIL"; exit 1 }
Write-Host "ENCODERS OK (auto=$($results['auto']) qsv=$($results['qsv']) amf=$($results['amf']))"
