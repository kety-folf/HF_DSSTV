"""CW (Morse) identification audio at the modem rate.

ITU timing: dot = 1.2/wpm s, dash 3, intra-char gap 1, inter-char gap 3,
word gap 7 units. Audio runs from the first element's start to the last
element's end (R30); 5 ms raised-cosine edges sit inside each element.
"""
from __future__ import annotations

import numpy as np

from hf_dsstv.modem.params import FS

EDGE_S = 0.005

MORSE = {
    "A": ".-", "B": "-...", "C": "-.-.", "D": "-..", "E": ".", "F": "..-.",
    "G": "--.", "H": "....", "I": "..", "J": ".---", "K": "-.-", "L": ".-..",
    "M": "--", "N": "-.", "O": "---", "P": ".--.", "Q": "--.-", "R": ".-.",
    "S": "...", "T": "-", "U": "..-", "V": "...-", "W": ".--", "X": "-..-",
    "Y": "-.--", "Z": "--..",
    "0": "-----", "1": ".----", "2": "..---", "3": "...--", "4": "....-",
    "5": ".....", "6": "-....", "7": "--...", "8": "---..", "9": "----.",
    "/": "-..-.",
}


def _keying(text: str) -> list[tuple[bool, int]]:
    """(key_down, units) runs, first element start to last element end."""
    runs: list[tuple[bool, int]] = []
    for wi, word in enumerate(text.split(" ")):
        if wi:
            runs.append((False, 7))
        for ci, ch in enumerate(word):
            if ci:
                runs.append((False, 3))
            for ei, el in enumerate(MORSE[ch]):
                if ei:
                    runs.append((False, 1))
                runs.append((True, 1 if el == "." else 3))
    return runs


def cw_id_seconds(callsign: str, wpm: float = 20) -> float:
    """Duration of ``cw_id_audio(callsign, wpm)`` in seconds (no audio built).
    Raises ValueError for a callsign that cannot be sent in CW or wpm <= 0."""
    call = callsign.strip().upper()
    if not call or any(c not in MORSE for c in call):
        raise ValueError(f"callsign {callsign!r}: only A-Z 0-9 / can be sent in CW")
    if wpm <= 0:
        raise ValueError("wpm must be positive")
    units = sum(u for _, u in _keying("DE " + call))
    return units * 1.2 / wpm


def cw_id_audio(callsign: str, wpm: int = 20, tone_hz: float = 1500.0,
                level: float = 0.25) -> np.ndarray:
    """8 kHz float32 Morse of ``"DE " + callsign``; peak amplitude ``level``."""
    call = callsign.strip().upper()
    bad = sorted({c for c in call if c not in MORSE})
    if not call or bad:
        raise ValueError(f"callsign {callsign!r}: only A-Z 0-9 / can be sent in CW")
    if wpm <= 0:
        raise ValueError("wpm must be positive")
    if not 0.0 < level <= 1.0:
        raise ValueError("level must be in (0, 1]")
    if not 300.0 <= tone_hz <= 3000.0:
        raise ValueError("tone_hz must be in 300-3000 Hz")
    unit = 1.2 / wpm * FS  # samples per unit (fractional)
    runs = _keying("DE " + call)
    total = int(round(sum(u for _, u in runs) * unit))
    env = np.zeros(total)
    ne = max(1, int(round(EDGE_S * FS)))
    ramp = 0.5 - 0.5 * np.cos(np.pi * (np.arange(ne) + 0.5) / ne)
    pos = 0
    for down, units in runs:
        a = int(round(pos * unit))
        pos += units
        b = int(round(pos * unit))
        if down:
            seg = np.ones(b - a)
            k = min(ne, (b - a) // 2)
            seg[:k] = ramp[:k] if k == ne else ramp[np.linspace(0, ne - 1, k).astype(int)]
            seg[b - a - k:] = seg[:k][::-1]
            env[a:b] = seg
    t = np.arange(total) / FS
    return (level * env * np.sin(2 * np.pi * tone_hz * t)).astype(np.float32)
