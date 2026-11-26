"""OFDM frame transmitter for HF_DSSTV.

Frame = 61 symbols of 304 samples (48 CP + 256 useful) at 8 kHz. Each symbol
is extended cyclically by RAMP samples on both sides, tapered with a
raised-cosine, and overlap-added so symbol k's core starts at RAMP + k*304.
"""
from __future__ import annotations

import numpy as np

from hf_dsstv.link.frame_header import FrameClass, encode_header
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import (
    DATA_CELLS, DEFAULT_CENTER_HZ, FRAME_SYMBOLS, LDPC_N, NCARRIERS, NCP, NFFT,
    NSYM, PILOT_SEQ, REF_SEQ, SC_SEQ, Profile, carrier_bins, symbol_layout,
)

RAMP = 80  # 16 fails the 500 Hz mask (738 Hz); 56 is the minimum that passes, 80 gives margin
OUT_RMS = 0.25


def symbol_cells(
    profile: Profile,
    frame_class: FrameClass,
    coded_bits: np.ndarray,
    center_hz: float = DEFAULT_CENTER_HZ,
) -> np.ndarray:
    """Per-symbol carrier values (61, 14) complex, before the IFFT."""
    coded_bits = np.asarray(coded_bits)
    if len(coded_bits) != profile.codewords_per_frame * LDPC_N:
        raise ValueError(
            f"expected {profile.codewords_per_frame * LDPC_N} coded bits, got {len(coded_bits)}"
        )
    data = map_bits(coded_bits, profile.bits_per_cell)
    if len(data) != DATA_CELLS:
        raise ValueError(f"profile maps to {len(data)} cells, expected {DATA_CELLS}")
    data = data.reshape(-1, NCARRIERS)
    header = encode_header(profile.id, frame_class).astype(np.complex128)
    even = carrier_bins(center_hz) % 2 == 0

    cells = np.zeros((FRAME_SYMBOLS, NCARRIERS), dtype=np.complex128)
    n_data = 0
    n_hdr = 0
    for i, kind in enumerate(symbol_layout()):
        if kind == "preamble_sc":
            cells[i, even] = SC_SEQ
        elif kind == "preamble_ref":
            cells[i] = REF_SEQ
        elif kind == "header":
            cells[i] = header[n_hdr * NCARRIERS:(n_hdr + 1) * NCARRIERS]
            n_hdr += 1
        elif kind == "pilot":
            cells[i] = PILOT_SEQ
        else:
            cells[i] = data[n_data]
            n_data += 1
    return cells


def modulate_frame(
    profile: Profile,
    frame_class: FrameClass,
    coded_bits: np.ndarray,
    center_hz: float = DEFAULT_CENTER_HZ,
) -> np.ndarray:
    """Return the float32 8 kHz waveform of one frame (61*304 + 2*RAMP samples)."""
    cells = symbol_cells(profile, frame_class, coded_bits, center_hz)
    bins = carrier_bins(center_hz)

    spec = np.zeros((FRAME_SYMBOLS, NFFT), dtype=np.complex128)
    spec[:, bins] = cells
    spec[:, NFFT - bins] = np.conj(cells)
    useful = np.fft.ifft(spec, axis=1).real  # (61, 256)

    # Cyclic extension: sample n (relative to CP start) is useful[(n-NCP) % NFFT].
    n = np.arange(-RAMP, NSYM + RAMP)
    ext = useful[:, (n - NCP) % NFFT]  # (61, 304 + 2*RAMP)

    # Raised-cosine crossfade of width 2*RAMP centred on each symbol boundary
    # (symbol k falls over block-relative [NSYM-RAMP, NSYM+RAMP), symbol k+1
    # rises over the same samples), so neighbouring weights sum to 1. The first
    # symbol fades in over the RAMP samples before its block and the last fades
    # out over the RAMP samples after it.
    # NOTE: RAMP > NCP/2 means the crossfade reaches into the tail of the useful
    # part of each symbol (see report); this is the price of the spectral mask.
    w = 2 * RAMP
    ramp = 0.5 * (1 - np.cos(np.pi * (np.arange(w) + 0.5) / w))
    first_in = ramp[::2][:RAMP]  # RAMP-long rise for the leading edge
    win_mid = np.ones(NSYM + 2 * RAMP)
    win_mid[:w] = ramp
    win_mid[NSYM:NSYM + w] = ramp[::-1]
    # win_mid rises over ext[0:w] = block-relative [-RAMP, RAMP).
    out = np.zeros(FRAME_SYMBOLS * NSYM + 2 * RAMP)
    for k in range(FRAME_SYMBOLS):
        win = win_mid.copy()
        if k == 0:
            win[:RAMP] = first_in
            win[RAMP:w] = 1.0
        if k == FRAME_SYMBOLS - 1:
            win[NSYM + RAMP:NSYM + w] = first_in[::-1]
            win[NSYM:NSYM + RAMP] = 1.0
        out[k * NSYM:k * NSYM + NSYM + 2 * RAMP] += ext[k] * win

    out *= OUT_RMS / np.sqrt(np.mean(out ** 2))
    return out.astype(np.float32)
