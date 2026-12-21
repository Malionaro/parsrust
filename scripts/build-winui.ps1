# Build the WinUI 3 front-end (ui-winui) in Release/x64.
# The exe lives in ui-winui\bin\x64\Release\...\ and finds the Rust backend
# (ParsRust.exe) in the repo root automatically.
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$proj = Join-Path $repo "ui-winui\ParsRust.WinUI.csproj"
dotnet build $proj -c Release -p:Platform=x64 --nologo -v minimal
if ($LASTEXITCODE -ne 0) { throw "dotnet build fehlgeschlagen (Exit $LASTEXITCODE)" }
$exe = Get-ChildItem (Join-Path $repo "ui-winui\bin\x64\Release\net10.0-windows10.0.26100.0\ParsRustUI.exe") -ErrorAction SilentlyContinue
if ($exe) { Write-Host "OK: $($exe.FullName)" }
