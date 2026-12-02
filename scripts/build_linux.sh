#!/usr/bin/env bash
# Builds the Linux GUI binary into build/<OutName>/HF_DSSTV (one file, like build_exe.ps1).
# Usage (from the project root, with a venv that has the project + PyInstaller installed):
#   scripts/build_linux.sh "Beta 3"
#
# Needs on the build machine (Debian/Ubuntu): libportaudio2 (sounddevice), and for
# PySide6: libegl1 libxkbcommon-x11-0 libxcb-cursor0 libxcb-icccm4 libxcb-image0
# libxcb-keysyms1 libxcb-randr0 libxcb-render-util0 libxcb-shape0 libxcb-xinerama0.
# The same notes as build_exe.ps1 apply: keep unittest/doctest/pydoc, and bundle
# hf_dsstv/data/nz_segments.json explicitly (on Linux --add-data uses ':' as separator).
set -euo pipefail

OUT_NAME="${1:-Beta}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
PY="${PYTHON:-python3}"
WORK="$(mktemp -d)"
DIST="$ROOT/build/$OUT_NAME"

"$PY" -m PyInstaller --noconfirm --clean --onefile --windowed \
    --name HF_DSSTV \
    --paths . \
    --distpath "$DIST" \
    --workpath "$WORK" \
    --specpath "$WORK" \
    --hidden-import hf_dsstv.data \
    --add-data "$ROOT/hf_dsstv/data/nz_segments.json:hf_dsstv/data" \
    --exclude-module pytest \
    --exclude-module _pytest \
    --exclude-module matplotlib \
    --exclude-module IPython \
    --exclude-module jupyter \
    --exclude-module pandas \
    --exclude-module tkinter \
    --exclude-module sphinx \
    --exclude-module this \
    --exclude-module hypothesis \
    --exclude-module setuptools \
    --exclude-module pip \
    "$ROOT/hf_dsstv/ui/app.py"

rm -rf "$WORK"
ls -l "$DIST/HF_DSSTV"
