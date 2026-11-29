# Copies the modem-only parts of the desktop hf_dsstv package into the Android app.
# Run from anywhere:  powershell -ExecutionPolicy Bypass -File build\android\sync_python.ps1
# The UI, rig control, sound-card and simulator code are left out on purpose.

$ErrorActionPreference = "Stop"
$androidRoot = $PSScriptRoot
$projectRoot = Split-Path -Parent (Split-Path -Parent $androidRoot)
$src = Join-Path $projectRoot "hf_dsstv"
$dst = Join-Path $androidRoot "app\src\main\python\hf_dsstv"

if (Test-Path $dst) { Remove-Item -Recurse -Force $dst }
New-Item -ItemType Directory -Force -Path "$dst\audio", "$dst\link", "$dst\modem" | Out-Null

Copy-Item (Join-Path $src "__init__.py") $dst
Copy-Item (Join-Path $src "audio\__init__.py") "$dst\audio"
Copy-Item (Join-Path $src "audio\resample.py") "$dst\audio"
Copy-Item (Join-Path $src "link\*.py") "$dst\link"
Copy-Item (Join-Path $src "modem\*.py") "$dst\modem"

Get-ChildItem $dst -Recurse -File | Measure-Object | ForEach-Object { "copied $($_.Count) files to $dst" }
