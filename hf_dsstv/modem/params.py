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

Frame layout (protocol default since the dense-pilot change, see
docs/perf/dense_default.md): a pilot every 3rd symbol, 68 symbols = 2 preamble
+ 2 header + 22 pilots + 42 data symbols, 28904 samples = 3.613 s.
"""
from __future__ import annotations

from dataclasses import dataclass, replace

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

DATA_SYMBOLS = 42
DATA_CELLS = DATA_SYMBOLS * NCARRIERS  # 672
LDPC_N = 672
HEADER_CELLS = 32  # 2 header symbols x 16 carriers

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


# Pilot spacing in symbols. Every profile on air uses PILOT_SPACING (3, the
# dense layout, protocol default since docs/perf/dense_default.md; it was the
# stage 3 Task 4b step 5 experiment, docs/perf/pilot_density.md). The former
# layout (SPARSE_PILOT_SPACING = 5, pilot every 5th symbol, 58 symbols) is kept
# for experiments and comparison scripts only: with_pilot_spacing(profile, 5)
# and FrameReceiver(pilot_spacing=5). No entry of PROFILES uses it, and nothing
# in the station, session, ARQ, CLI or UI may. DENSE_PILOT_SPACING is the old
# name of the dense spacing (kept for the experiment scripts).
PILOT_SPACING = 3
SPARSE_PILOT_SPACING = 5
DENSE_PILOT_SPACING = PILOT_SPACING
PILOT_SPACINGS = (PILOT_SPACING, SPARSE_PILOT_SPACING)


def symbol_layout(pilot_spacing: int = PILOT_SPACING) -> list[str]:
    """Return the symbol type list for one frame.

    preamble_sc, preamble_ref, header, header, pilot, then groups of
    (pilot_spacing - 1) data symbols each followed by a pilot until the
    DATA_SYMBOLS = 42 data symbols are placed (the last group may be shorter).

    pilot_spacing 3 (default, on air): 68 symbols, 21 x (2 data + pilot);
    pilots 4, 7, ..., 67 (22 pilots), 3 symbols (0.159 s) apart.
    pilot_spacing 5 (former layout, experiments only): 58 symbols, 10 x
    (4 data + pilot), 2 data + pilot; pilots 4, 9, ..., 54, 57 (12 pilots), at
    most 5 symbols (0.265 s) apart. Rows 0..4 are the same in both.
    """
    if pilot_spacing not in PILOT_SPACINGS:
        raise ValueError(f"pilot_spacing must be one of {PILOT_SPACINGS}, got {pilot_spacing}")
    lay = ["preamble_sc", "preamble_ref", "header", "header", "pilot"]
    left = DATA_SYMBOLS
    while left:
        k = min(pilot_spacing - 1, left)
        lay.extend(["data"] * k)
        lay.append("pilot")
        left -= k
    assert lay.count("data") == DATA_SYMBOLS
    return lay


def frame_symbols(pilot_spacing: int = PILOT_SPACING) -> int:
    """Symbols per frame: 68 (spacing 3, default), 58 (spacing 5)."""
    return len(symbol_layout(pilot_spacing))


def frame_samples(pilot_spacing: int = PILOT_SPACING) -> int:
    """Samples per frame: 28904 (spacing 3, default), 24664 (spacing 5)."""
    return frame_symbols(pilot_spacing) * NSYM + RAMP


# Default (on-air) frame: 68 symbols, 28904 samples, 3.613 s.
FRAME_SYMBOLS = frame_symbols()
FRAME_SAMPLES = frame_samples()
FRAME_SECONDS = FRAME_SAMPLES / FS
PILOT_SYMBOLS = symbol_layout().count("pilot")  # 22
assert (FRAME_SYMBOLS, FRAME_SAMPLES, PILOT_SYMBOLS) == (68, 28904, 22)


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
    # Pilot spacing in symbols (see symbol_layout). PILOT_SPACING (3) for every
    # profile on air; 5 (the former layout) only in experiments (with_pilot_spacing).
    pilot_spacing: int = PILOT_SPACING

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
    # 8-PSK 1/2: 672 cells x 3 bits = 3 codewords per frame (family A, 126 B/frame).
    "PSK8": Profile(4, "PSK8", 3, "1/2", 3),
    # 32-QAM 3/4: 672 cells x 5 bits = 5 codewords per frame (family B, 315 B/frame).
    "QAM32": Profile(5, "QAM32", 5, "3/4", 5),
}
PROFILE_BY_ID: dict[int, Profile] = {p.id: p for p in PROFILES.values()}


def with_pilot_spacing(profile: Profile, pilot_spacing: int) -> Profile:
    """Copy of `profile` with another pilot spacing (experiment switch, see PILOT_SPACING;
    5 rebuilds the former 58-symbol layout for comparisons).

    Same id, constellation, code and 672 data cells; only the frame layout
    (and so its length) changes. The header does not carry the spacing: a
    receiver finds one layout only (frames.FrameReceiver(pilot_spacing=...),
    whose pilot comb has that lag) and labels what it decodes with it.
    """
    if pilot_spacing not in PILOT_SPACINGS:
        raise ValueError(f"pilot_spacing must be one of {PILOT_SPACINGS}, got {pilot_spacing}")
    return replace(profile, pilot_spacing=pilot_spacing)
