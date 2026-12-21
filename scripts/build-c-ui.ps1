# Build the native C UI (ui-c/parsrust_ui.c) with MSVC into ParsRustUI.exe
# next to the Rust backend (repo root). Usage: powershell -File scripts/build-c-ui.ps1
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$src = Join-Path $repo "ui-c\parsrust_ui.c"
$out = Join-Path $repo "ParsRustUI.exe"

$vcvars = $null
$candidates = @(
    "E:\VisualStudio\VC\Auxiliary\Build\vcvarsall.bat"
)
$vswhere = "C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
    $inst = & $vswhere -latest -products * -property installationPath
    if ($inst) { $candidates += (Join-Path $inst "VC\Auxiliary\Build\vcvarsall.bat") }
}
foreach ($c in $candidates) { if (Test-Path $c) { $vcvars = $c; break } }
if (-not $vcvars) { throw "vcvarsall.bat nicht gefunden (Visual Studio C++ Buildtools noetig)" }

$cmd = "`"$vcvars`" x64 >nul && cl.exe /nologo /O2 /utf-8 /W3 `"$src`" /Fe:`"$out`" /link user32.lib gdi32.lib comctl32.lib uxtheme.lib /SUBSYSTEM:WINDOWS"
Write-Host "vcvars: $vcvars"
cmd.exe /c $cmd
if ($LASTEXITCODE -ne 0) { throw "cl fehlgeschlagen (Exit $LASTEXITCODE)" }
Write-Host "OK: $out"
