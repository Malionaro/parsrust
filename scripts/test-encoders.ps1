# Encoder E2E: explicit QSV/AMF hosts must fail fast with a clear
# "requested but unavailable" error on machines without that GPU
# (or actually stream if the hardware exists); --encoder auto must
# stream via the best available backend (NVENC here) end-to-end.
$ErrorActionPreference = "Continue"
$repo = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repo "ParsRust.exe"
if (-not (Test-Path $exe)) { $exe = "E:\DevCaches\cargo-target\release\parsrust.exe" }
if (-not (Test-Path $exe)) { throw "parsrust.exe nicht gefunden (cargo build --release)" }
$log = "E:\DevCaches\temp-build\opencode\parsrust-e2e\encoders"
New-Item -ItemType Directory -Force -Path $log | Out-Null
Stop-Process -Name parsrust -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1

function Test-Explicit([string]$enc) {
    $label = $enc.ToUpper()
    $p = Start-Process -FilePath $exe -ArgumentList @("host", "--encoder", $enc, "--test-pattern", "--auto-accept", "--pin", "123456", "--no-audio", "--seconds", "20") -RedirectStandardOutput "$log\host-$enc.log" -RedirectStandardError "$log\host-$enc.err.log" -WindowStyle Hidden -PassThru
    Start-Sleep -Seconds 6
    $p.Refresh()
    if ($p.HasExited) {
        $all = (Get-Content "$log\host-$enc.log" -Raw -ErrorAction SilentlyContinue) + (Get-Content "$log\host-$enc.err.log" -Raw -ErrorAction SilentlyContinue)
        if ($all -like "*$label*unavailable*") {
            Write-Host "EXPLICIT ${label}: sauber fehlgeschlagen (exit=$($p.ExitCode)) OK"
        } else {
            Write-Host "EXPLICIT ${label}: exit=$($p.ExitCode) OHNE klare Meldung:`n$all"
            return $false
        }
    } else {
        Write-Host "EXPLICIT ${label}: Init erfolgreich (Hardware vorhanden) - beende Host"
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    return $true
}

$ok1 = Test-Explicit "amf"
$ok2 = Test-Explicit "qsv"

# Auto loopback: host (test pattern) -> headless client, frame pruefen
$hostProc = Start-Process -FilePath $exe -ArgumentList @("host", "--test-pattern", "--auto-accept", "--pin", "123456", "--no-audio", "--seconds", "20") -RedirectStandardOutput "$log\host-auto.log" -RedirectStandardError "$log\host-auto.err.log" -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 3
$png = "$log\frame.png"
Remove-Item $png -ErrorAction SilentlyContinue
$clientOut = & $exe client --host 127.0.0.1:47990 --pin 123456 --headless --no-audio --accept-host-key --seconds 6 --save-frame $png 2>&1 | Out-String
$clientExit = $LASTEXITCODE
Write-Host "auto client exit=$clientExit"
Write-Host (($clientOut.Trim() -split "`n") | Select-Object -Last 2)
try { Wait-Process -Id $hostProc.Id -Timeout 20 -ErrorAction Stop } catch { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue }
$backendLine = Get-Content "$log\host-auto.log" -ErrorAction SilentlyContinue | Select-String "Encoder:" | Select-Object -First 1
Write-Host "auto backend: $backendLine"
if ($clientExit -ne 0 -or $clientOut -notlike "*CLIENT_OK*") { Write-Host "ENCODERS FAIL: auto loopback"; exit 1 }
if (-not (Test-Path $png) -or (Get-Item $png).Length -lt 5000) { Write-Host "ENCODERS FAIL: PNG fehlt/klein"; exit 1 }
Write-Host "PNG ok: $png ($((Get-Item $png).Length) Byte)"
if (-not ($ok1 -and $ok2)) { Write-Host "ENCODERS FAIL: explicit modes"; exit 1 }
Write-Host "ENCODERS OK"
