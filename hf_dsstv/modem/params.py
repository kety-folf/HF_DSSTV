"""Fixed modem parameters for HF_DSSTV (14-carrier OFDM, <= 500 Hz)."""
from __future__ import annotations

from dataclasses import dataclass

import numpy as np

FS = 8000
NFFT = 256
NCP = 48
NSYM = NFFT + NCP  # 304 samples = 38 ms
NCARRIERS = 14
CARRIER_SPACING_HZ = 31.25
DEFAULT_CENTER_HZ = 1500.0

FRAME_SYMBOLS = 61
DATA_SYMBOLS = 48
DATA_CELLS = DATA_SYMBOLS * NCARRIERS  # 672
LDPC_N = 672
HEADER_CELLS = 28

# Fixed +/-1 sequences (written out literally).
PILOT_SEQ = np.array(
    [1, -1, 1, 1, -1, -1, 1, -1, -1, 1, 1, 1, -1, 1], dtype=float
)
REF_SEQ = np.array(
    [-1, 1, 1, -1, 1, -1, -1, -1, 1, 1, -1, 1, 1, 1], dtype=float
)
SC_SEQ = np.array([1, 1, -1, 1, -1, -1, 1], dtype=float)

assert len(PILOT_SEQ) == len(REF_SEQ) == NCARRIERS and len(SC_SEQ) == NCARRIERS // 2


def symbol_layout() -> list[str]:
    """Return the 61-entry symbol type list for one frame."""
    lay = ["preamble_sc", "preamble_ref", "header", "header"]
    for _ in range(8):
        lay.append("pilot")
        lay.extend(["data"] * 6)
    lay.append("pilot")
    assert len(lay) == FRAME_SYMBOLS
    return lay


def carrier_bins(center_hz: float = DEFAULT_CENTER_HZ) -> np.ndarray:
    """14 consecutive FFT bins c-7 .. c+6, c = round(center_hz / spacing)."""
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
}
PROFILE_BY_ID: dict[int, Profile] = {p.id: p for p in PROFILES.values()}
