# Builds the Windows GUI exe into build\<BetaName>\HF_DSSTV.exe.
# Usage (from the project root):  .\scripts\build_exe.ps1 -OutName "Beta 2"
#
# Notes:
# - Do not exclude unittest, doctest or pydoc: numpy.testing imports unittest,
#   and scipy loads it at startup, so the exe crashes without it.
# - hf_dsstv/data/nz_segments.json is bundled explicitly; the band-plan loader
#   reads it through importlib.resources, which PyInstaller does not find alone.

param(
    [string]$OutName = "Beta 2",
    # Python to build with; defaults to the project's .venv (CI passes the runner's python).
    [string]$Python = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ($Python) {
    $python = (Get-Command $Python).Source
} else {
    $python = Join-Path $root ".venv\Scripts\python.exe"
    if (-not (Test-Path $python)) { throw "Virtual environment not found at $python" }
}

$work = Join-Path $env:TEMP "hfdsstv_pyi"
$dist = Join-Path $root "build\$OutName"
$data = Join-Path $root "hf_dsstv\data\nz_segments.json"

& $python -m PyInstaller --noconfirm --clean --onefile --windowed `
    --name HF_DSSTV `
    --paths . `
    --distpath $dist `
    --workpath $work `
    --specpath $work `
    --hidden-import hf_dsstv.data `
    --add-data "$data;hf_dsstv\data" `
    --exclude-module pytest `
    --exclude-module _pytest `
    --exclude-module matplotlib `
    --exclude-module IPython `
    --exclude-module jupyter `
    --exclude-module pandas `
    --exclude-module tkinter `
    --exclude-module sphinx `
    --exclude-module this `
    --exclude-module hypothesis `
    --exclude-module setuptools `
    --exclude-module pip `
    hf_dsstv\ui\app.py

if ($LASTEXITCODE -ne 0) { throw "PyInstaller failed with exit code $LASTEXITCODE" }
Get-Item (Join-Path $dist "HF_DSSTV.exe") | Select-Object FullName, Length
