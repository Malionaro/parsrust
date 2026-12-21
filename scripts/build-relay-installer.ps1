# Build the ParsRust Relay Windows MSI installer (tiny standalone server package).
# Requires: WiX Toolset v5 (`dotnet tool install --global wix`) and ParsRust.exe in repo root.
param(
    [string]$Version = "0.1.0"
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$outDir = Join-Path $repo "dist"
$wxs = Join-Path $repo "installer\ParsRustRelay.wxs"
$backend = Join-Path $repo "ParsRust.exe"
$script = Join-Path $repo "scripts\install-relay-windows.ps1"
$msi = Join-Path $outDir "ParsRust-Relay-Setup-$Version-x64.msi"

if (-not (Test-Path $backend)) {
    throw "ParsRust.exe nicht im Repo-Root gefunden. Zuerst 'cargo build --release' ausfuehren."
}
if (-not (Test-Path $outDir)) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}
if (Test-Path $msi) { Remove-Item -Force $msi }

Write-Host "Building ParsRust Relay MSI installer..."
wix build $wxs -arch x64 -d BackendExe="$backend" -d RelayScript="$script" -d ProductVersion="$Version" -o $msi
if ($LASTEXITCODE -ne 0) { throw "wix build fehlgeschlagen (Exit $LASTEXITCODE)" }

$info = Get-Item $msi
Write-Host "OK: $($info.FullName) ($([math]::Round($info.Length / 1MB, 1)) MB)"
