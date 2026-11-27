"""File menu actions: export a transmission to audio and decode an audio file.

Both reuse the offline CLI (``hf_dsstv.tools``) so the GUI and the command line
produce identical results. No radio, rig or sound card is used.
"""
from __future__ import annotations

import contextlib
import io

from hf_dsstv.tools.__main__ import main as cli_main


def run_cli(argv: list[str]) -> tuple[int, str]:
    """Run one CLI command; returns (exit code, captured output)."""
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
        rc = cli_main(argv)
    return rc, buf.getvalue().strip()


def export_argv(image: str, out_wav: str, call: str, profile: str, preset: str,
                quality: int, strips: int = 16) -> list[str]:
    return ["tx", image, out_wav, "--call", call, "--profile", profile,
            "--preset", preset, "--quality", str(quality), "--strips", str(strips)]


def decode_argv(wav: str, out_dir: str) -> list[str]:
    return ["rx", wav, out_dir]
