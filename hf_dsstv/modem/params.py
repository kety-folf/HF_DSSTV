"""Fixed modem parameters for HF_DSSTV (16-carrier OFDM, <= 500 Hz).

Symbol block (424 samples = 53 ms at 8 kHz)::

    |<---- NCP = 104 guard ---->|<-------- NFFT = 320 useful -------->|
    |<- RAMP 72 rise ->|

Each symbol is the cyclically extended useful part, multiplied by a sin^2 rise
w[n] = sin^2(pi (n + 0.5) / (2 RAMP)) over the first RAMP guard samples, and
followed by a RAMP-sample cyclic postfix that falls with the mirror image. The
postfix is overlap-added onto the first RAMP samples of the next block's guard
(rise + fall = 1 there).

The taper lives entirely inside the guard, so the receiver's FFT window is the
last NFFT samples of each block: block-relative offset FFT_WINDOW_OFFSET = NCP.
That window is untouched by any taper, and multipath up to NCP - RAMP = 32
samples (4 ms) stays ISI-free. Block j of a frame starts at sample j * NSYM; the
frame is FRAME_SYMBOLS * NSYM + RAMP samples long (the extra RAMP is the last
symbol's falling postfix).
"""
from __future__ import annotations

from dataclasses import dataclass

import numpy as np

FS = 8000
NFFT = 320
NCP = 104
NSYM = NFFT + NCP  # 424 samples = 53 ms
RAMP = 72  # sin^2 taper length (inside the guard); ISI-free budget NCP - RAMP = 4 ms
FFT_WINDOW_OFFSET = NCP  # receiver FFT window = block samples [NCP, NSYM)
NCARRIERS = 16
CARRIER_SPACING_HZ = 25.0
DEFAULT_CENTER_HZ = 1500.0

FRAME_SYMBOLS = 58
DATA_SYMBOLS = 42
DATA_CELLS = DATA_SYMBOLS * NCARRIERS  # 672
LDPC_N = 672
HEADER_CELLS = 32  # 2 header symbols x 16 carriers
FRAME_SAMPLES = FRAME_SYMBOLS * NSYM + RAMP  # 24664
FRAME_SECONDS = FRAME_SAMPLES / FS  # 3.083 s

# Per-carrier amplitude, relative index 0..15. The two outer carriers are sent
# 6 dB down (amplitude ratio 10**(-6/20) = 0.501) to tighten the spectrum, and
# the whole set is renormalised to unit mean power: outer = 0.526, inner = 1.050.
# The gains multiply EVERY symbol type (preamble, reference, header, pilots,
# data), so a receiver estimating H = received pilot / PILOT_SEQ absorbs them
# and equalised cells come out at unit amplitude. Outer-carrier cells therefore
# have ~6 dB less SNR than the inner ones; the receiver's per-cell noise
# variance (and hence LLR scaling) must account for that.
_OUTER_DB = -6.0
_g = np.ones(NCARRIERS)
_g[[0, -1]] = 10 ** (_OUTER_DB / 20)
CARRIER_GAINS: np.ndarray = _g / np.sqrt(np.mean(_g ** 2))
CARRIER_GAINS.setflags(write=False)
del _g

# Fixed +/-1 sequences (written out literally).
PILOT_SEQ = np.array(
    [1, -1, 1, 1, -1, -1, 1, -1, -1, 1, 1, 1, -1, 1, -1, -1], dtype=float
)
REF_SEQ = np.array(
    [-1, 1, 1, -1, 1, -1, -1, -1, 1, 1, -1, 1, 1, 1, -1, 1], dtype=float
)
# Schmidl-Cox symbol: one value per carrier whose ABSOLUTE bin is even (8 of
# the 16), zeros on the odd bins, so the useful part repeats with period NFFT/2.
SC_SEQ = np.array([1, 1, -1, 1, -1, -1, 1, -1], dtype=float)

assert len(PILOT_SEQ) == len(REF_SEQ) == NCARRIERS and len(SC_SEQ) == NCARRIERS // 2


def symbol_layout() -> list[str]:
    """Return the 58-entry symbol type list for one frame.

    preamble_sc, preamble_ref, header, header, 10 x (pilot + 4 data),
    pilot + 2 data, pilot. Pilot spacing is at most 5 symbols (0.265 s).
    """
    lay = ["preamble_sc", "preamble_ref", "header", "header"]
    for _ in range(10):
        lay.append("pilot")
        lay.extend(["data"] * 4)
    lay.append("pilot")
    lay.extend(["data"] * 2)
    lay.append("pilot")
    assert len(lay) == FRAME_SYMBOLS and lay.count("data") == DATA_SYMBOLS
    return lay


def carrier_bins(center_hz: float = DEFAULT_CENTER_HZ) -> np.ndarray:
    """16 consecutive FFT bins c-8 .. c+7, c = round(center_hz / spacing)."""
    c = int(round(center_hz / CARRIER_SPACING_HZ))
    return np.arange(c - NCARRIERS // 2, c + NCARRIERS // 2)


@dataclass(frozen=True)
class Profile:
    id: int
    name: str
    bits_per_cell: int
    ldpc_rate: str
    codewords_per_frame: int

    @property
    def info_bits_per_codeword(self) -> int:
        return {"1/2": 336, "3/4": 504}[self.ldpc_rate]

    @property
    def info_bytes_per_codeword(self) -> int:
        return self.info_bits_per_codeword // 8

    @property
    def info_bits_per_frame(self) -> int:
        return self.info_bits_per_codeword * self.codewords_per_frame


PROFILES: dict[str, Profile] = {
    "ROBUST": Profile(0, "ROBUST", 1, "1/2", 1),
    "STANDARD": Profile(1, "STANDARD", 2, "1/2", 2),
    "FAST": Profile(2, "FAST", 2, "3/4", 2),
    # 16-QAM: 672 cells x 4 bits = 4 codewords of 672 bits per frame (2x FAST).
    "HYPER": Profile(3, "HYPER", 4, "3/4", 4),
}
PROFILE_BY_ID: dict[int, Profile] = {p.id: p for p in PROFILES.values()}
