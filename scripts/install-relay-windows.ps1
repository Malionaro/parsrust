# ParsRust Relay-Server Installer fuer Windows (Firewall + optionaler Autostart).
# Nutzung (als Administrator):
#   powershell -ExecutionPolicy Bypass -File scripts\install-relay-windows.ps1 [-Port 47998] [-InstallTask] [-Uninstall]
param(
    [int]$Port = 47998,
    [string]$InstallDir = "C:\Program Files\ParsRustRelay",
    [switch]$InstallTask,
    [switch]$Uninstall
)
$ErrorActionPreference = "Stop"

$TaskName = "ParsRust-Relay"
$RuleTcp = "ParsRust Relay TCP"
$RuleUdp = "ParsRust Relay UDP"
$ExePath = Join-Path $InstallDir "ParsRust.exe"

function Require-Admin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Bitte PowerShell als Administrator ausfuehren."
    }
}

Require-Admin

if ($Uninstall) {
    Write-Host "Entferne ParsRust Relay..."
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
    netsh advfirewall firewall delete rule name="$RuleTcp" | Out-Null
    netsh advfirewall firewall delete rule name="$RuleUdp" | Out-Null
    Write-Host "OK: Autostart-Task und Firewall-Regeln entfernt."
    exit 0
}

$repo = Split-Path -Parent $PSScriptRoot
$srcExe = Join-Path $repo "ParsRust.exe"
if (-not (Test-Path $srcExe)) {
    $srcExe = Join-Path $PSScriptRoot "ParsRust.exe"
}
if (-not (Test-Path $srcExe)) {
    throw "ParsRust.exe nicht gefunden (im Repo-Root oder neben diesem Skript erwartet)."
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$existingPath = if (Test-Path $ExePath) { (Resolve-Path $ExePath).Path } else { "" }
if ((Resolve-Path $srcExe).Path -ne $existingPath) {
    Copy-Item -Force $srcExe $ExePath
}
Write-Host "[1/3] Binary installiert: $ExePath"

# Firewall rules (TCP + UDP)
netsh advfirewall firewall delete rule name="$RuleTcp" 2>$null | Out-Null
netsh advfirewall firewall delete rule name="$RuleUdp" 2>$null | Out-Null
netsh advfirewall firewall add rule name="$RuleTcp" dir=in action=allow protocol=TCP localport=$Port profile=any | Out-Null
netsh advfirewall firewall add rule name="$RuleUdp" dir=in action=allow protocol=UDP localport=$Port profile=any | Out-Null
Write-Host "[2/3] Firewall-Regeln angelegt: TCP + UDP Port $Port"

if ($InstallTask) {
    $action = New-ScheduledTaskAction -Execute $ExePath -Argument "relay --listen 0.0.0.0:$Port" -WorkingDirectory $InstallDir
    $trigger = New-ScheduledTaskTrigger -AtStartup
    $settings = New-ScheduledTaskSettingsSet -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings -User "SYSTEM" -RunLevel Highest -Force | Out-Null
    Start-ScheduledTask -TaskName $TaskName
    Write-Host "[3/3] Autostart-Task '$TaskName' eingerichtet und gestartet (0.0.0.0:$Port)."
} else {
    Write-Host "[3/3] Manueller Start:"
    Write-Host "  `"$ExePath`" relay --listen 0.0.0.0:$Port"
    Write-Host "Fuer Autostart als Hintergrunddienst beim Boot erneut mit -InstallTask ausfuehren."
}
