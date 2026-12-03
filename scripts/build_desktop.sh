#!/usr/bin/env bash
# Builds the Rust desktop app into build/desktop/HF_DSSTV.
# Needs (Debian/Ubuntu): libasound2-dev libudev-dev pkg-config libxkbcommon-dev libgl1-mesa-dev libwayland-dev
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
(cd "$ROOT/desktop" && cargo build --release -p hfdesk)
mkdir -p "$ROOT/build/desktop"
cp "$ROOT/desktop/target/release/HF_DSSTV" "$ROOT/build/desktop/HF_DSSTV"
ls -l "$ROOT/build/desktop/HF_DSSTV"