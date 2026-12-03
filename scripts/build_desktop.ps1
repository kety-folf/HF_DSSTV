# Builds the Rust desktop app into build\desktop\HF_DSSTV.exe.
# Usage (from anywhere):  .\scripts\build_desktop.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location (Join-Path $root "desktop")
try {
    cargo build --release -p hfdesk
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
} finally { Pop-Location }
$out = Join-Path $root "build\desktop"
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item (Join-Path $root "desktop\target\release\HF_DSSTV.exe") $out -Force
Get-Item (Join-Path $out "HF_DSSTV.exe")