# Build the ParsRust Windows MSI installer (self-contained WinUI 3 + Rust backend).
# Requires: .NET SDK, WiX Toolset v5 (`dotnet tool install --global wix`),
#           and an already-built release ParsRust.exe in the repo root (or CARGO_TARGET_DIR).
param(
    [string]$Version = "0.1.1"
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$stage = Join-Path $repo "dist\stage"
$outDir = Join-Path $repo "dist"
$proj = Join-Path $repo "ui-winui\ParsRust.WinUI.csproj"
$wxs = Join-Path $repo "installer\ParsRust.wxs"
$msi = Join-Path $outDir "ParsRust-Setup-$Version-x64.msi"

# Stop running app/backend so files aren't locked.
Get-Process ParsRustUI -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

# Ensure latest Rust backend exists (repo root first, then cargo target dir).
$backendRoot = Join-Path $repo "ParsRust.exe"
if (-not (Test-Path $backendRoot)) {
    $candidates = @()
    if ($env:CARGO_TARGET_DIR) { $candidates += (Join-Path $env:CARGO_TARGET_DIR "release\parsrust.exe") }
    $candidates += "E:\DevCaches\cargo-target\release\parsrust.exe"
    $found = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $found) {
        throw "ParsRust.exe nicht gefunden (Repo-Root oder CARGO_TARGET_DIR). Zuerst 'cargo build --release' ausfuehren."
    }
    Write-Host "Backend aus Cargo-Target: $found"
    Copy-Item -Force $found $backendRoot
}

# Clean staging dir and publish self-contained WinUI 3 app.
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Write-Host "[1/3] Publishing self-contained WinUI 3 app..."
dotnet publish $proj -c Release -p:Platform=x64 -r win-x64 `
    --self-contained true -p:WindowsAppSDKSelfContained=true `
    -o $stage --nologo -v minimal
if ($LASTEXITCODE -ne 0) { throw "dotnet publish fehlgeschlagen (Exit $LASTEXITCODE)" }

Write-Host "[2/3] Copying Rust backend (ParsRust.exe)..."
Copy-Item -Force $backendRoot (Join-Path $stage "ParsRust.exe")

Write-Host "[3/3] Building MSI installer with WiX 5..."
if (Test-Path $msi) { Remove-Item -Force $msi }
wix build $wxs -arch x64 -d SourceDir="$stage" -d ProductVersion="$Version" -o $msi
if ($LASTEXITCODE -ne 0) { throw "wix build fehlgeschlagen (Exit $LASTEXITCODE)" }

$info = Get-Item $msi
Write-Host "OK: $($info.FullName) ($([math]::Round($info.Length / 1MB, 1)) MB)"
