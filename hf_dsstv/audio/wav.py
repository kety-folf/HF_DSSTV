"""Audio file import/export (WAV and FLAC) for the headless CLI and the app."""
from __future__ import annotations

from pathlib import Path

import numpy as np
import soundfile as sf

MIN_RATE = 8000
MAX_RATE = 48000
_FORMATS = {".wav": "WAV", ".flac": "FLAC"}


def _format_for(path: Path) -> str:
    fmt = _FORMATS.get(path.suffix.lower())
    if fmt is None:
        raise ValueError(f"unsupported audio file type {path.suffix or '(none)'!r} "
                         f"for {path.name}: use .wav or .flac")
    return fmt


def read_audio(path) -> tuple[np.ndarray, int]:
    """Read a WAV or FLAC file (8000-48000 Hz, mono or stereo).

    Returns (samples float32, rate). Mono has shape (n,), stereo (n, 2).
    Anything else raises ValueError naming the problem.
    """
    path = Path(path)
    _format_for(path)
    try:
        with sf.SoundFile(str(path)) as f:
            rate, channels = f.samplerate, f.channels
            if not MIN_RATE <= rate <= MAX_RATE:
                raise ValueError(f"unsupported sample rate {rate} Hz in {path.name}: "
                                 f"need {MIN_RATE}-{MAX_RATE} Hz")
            if channels not in (1, 2):
                raise ValueError(f"unsupported channel count {channels} in {path.name}: need mono or stereo")
            x = f.read(dtype="float32", always_2d=True)
    except FileNotFoundError:
        raise ValueError(f"file not found: {path}") from None
    except (sf.LibsndfileError, RuntimeError) as e:
        raise ValueError(f"cannot read audio file {path.name}: {e}") from None
    return (x[:, 0] if channels == 1 else x), rate


def write_audio(path, x: np.ndarray, rate: int = 48000) -> None:
    """Write mono 16-bit PCM; the format comes from the extension (.wav or .flac)."""
    path = Path(path)
    fmt = _format_for(path)
    if not MIN_RATE <= rate <= MAX_RATE:
        raise ValueError(f"unsupported sample rate {rate} Hz: need {MIN_RATE}-{MAX_RATE} Hz")
    x = np.asarray(x, dtype=np.float64)
    if x.ndim != 1:
        raise ValueError("write_audio needs mono samples (1-D array)")
    x = np.clip(np.nan_to_num(x, nan=0.0, posinf=0.0, neginf=0.0), -1.0, 1.0)
    sf.write(str(path), x, rate, format=fmt, subtype="PCM_16")
