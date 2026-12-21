#Requires -Version 5.1
<#
.SYNOPSIS
  Startet ParsRust sichtbar: Host-Terminal (echter Bildschirm) + GUI-Client + interaktives Todo-Terminal.
  Der GUI-Client zeigt deinen Desktop links und die interaktive Todo-Sidebar rechts.
  Sidebar-Klicks togglen Todos lokal. Eingaben im Videobereich werden an den Host geschickt
  (auf demselben PC bewegt das den echten Cursor - normal fuer Loopback-Demo).
  Audio ist im Client hier AUS (--no-audio), sonst wuerde der Loopback-Capture
  die eigene Wiedergabe auf demselben PC als Feedback aufnehmen. Der Audio-Pfad
  ist im Loopback-Test (scripts/test-loopback.ps1) mit Testton verifiziert.
.EXAMPLE
  powershell -File scripts\launch-demo.ps1
#>
param([string]$Exe = "")

if (-not $Exe) {
    $target = $env:CARGO_TARGET_DIR
    $candidates = @()
    if ($target) { $candidates += (Join-Path $target "release\parsrust.exe") }
    $candidates += (Join-Path $PSScriptRoot "..\target\release\parsrust.exe")
    if ($target) { $candidates += (Join-Path $target "debug\parsrust.exe") }
    $candidates += (Join-Path $PSScriptRoot "..\target\debug\parsrust.exe")
    $Exe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Exe) { throw "parsrust.exe nicht gefunden - erst 'cargo build --release' ausfuehren." }

$pin = "123456"
Write-Host "Exe: $Exe"

$hostCmd = "`$host.UI.RawUI.WindowTitle = 'ParsRust Host (echter Bildschirm)'; & '$Exe' host --auto-accept --pin $pin --fps 30"
$h = Start-Process powershell -ArgumentList @("-NoExit", "-Command", $hostCmd) -PassThru
Write-Host "Host-Fenster PID $($h.Id) gestartet, warte auf Listener..."
Start-Sleep -Seconds 2

$c = Start-Process $Exe -ArgumentList @("client", "--host", "127.0.0.1:47990", "--pin", $pin, "--no-audio", "--native-sidebar", "--accept-host-key") -PassThru
Write-Host "GUI-Client PID $($c.Id) gestartet (Fenster 'ParsRust Client')"

$todoCmd = "`$host.UI.RawUI.WindowTitle = 'ParsRust Todo (interaktiv)'; & '$Exe' todo"
$t = Start-Process powershell -ArgumentList @("-NoExit", "-Command", $todoCmd) -PassThru
Write-Host "Todo-Terminal PID $($t.Id) gestartet (j/k, Space, a, d, q)"

Write-Host ""
Write-Host "Fertig. Alle Fenster offenlassen zum Anschauen. Beenden: Fenster schliessen oder Strg+C im Host-Terminal."
