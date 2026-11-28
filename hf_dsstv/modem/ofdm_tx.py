"""OFDM frame transmitter for HF_DSSTV.

Frame = 68 symbols (default layout: pilot every 3rd symbol, see
params.symbol_layout), each a block of NSYM = 424 samples (NCP = 104 guard +
NFFT = 320 useful) at 8 kHz, followed by a RAMP = 72 sample tail:
FRAME_SAMPLES = 68 * 424 + 72 = 28904 samples (3.613 s). A profile with the
former pilot_spacing 5 (experiments only) gives 58 symbols, 24664 samples.

Windowing (WOLA, taper confined to the guard)
    Each symbol is cyclically extended to NSYM + RAMP samples: block-relative
    sample n carries useful[(n - NCP) % NFFT]. It is multiplied by a sin^2 rise
    w[n] = sin^2(pi (n + 0.5) / (2 RAMP)) over n in [0, RAMP), by 1 up to NSYM,
    and by the mirrored fall over the RAMP-sample postfix [NSYM, NSYM + RAMP).
    Block k is added at sample k * NSYM, so the postfix of symbol k overlaps
    the first RAMP guard samples of symbol k + 1, where rise + fall = 1. The
    first symbol fades in from silence and the last fades out over the tail.

    Because RAMP < NCP, the last NFFT samples of every block (block-relative
    [NCP, NSYM), see params.FFT_WINDOW_OFFSET) are an exact, untapered copy of
    the symbol's useful part: there is no self-interference, and multipath up
    to NCP - RAMP = 32 samples (4 ms) stays ISI-free.

Carrier gains
    params.CARRIER_GAINS (outer two carriers 6 dB down, unit mean power) is
    applied to every symbol type. symbol_cells returns the logical cell values
    BEFORE the gains, i.e. what an ideal receiver recovers after equalising
    with H = received pilot / PILOT_SEQ; transmitted_cells returns them WITH
    the gains (what is put in the FFT bins).
"""
from __future__ import annotations

import numpy as np

from hf_dsstv.link.frame_header import FrameClass, encode_header
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import (
    CARRIER_GAINS, DATA_CELLS, DEFAULT_CENTER_HZ, HEADER_CELLS, LDPC_N, NCARRIERS, NCP,
    NFFT, NSYM, PILOT_SEQ, RAMP, REF_SEQ, SC_SEQ, Profile, carrier_bins, frame_samples,
    frame_symbols, symbol_layout,
)

# Headroom policy: frame RMS 0.16 = -16 dBFS RMS, so full scale 1.0 is 6.25x RMS.
# Measured peak factors: the fixed rows (SC/REF/header/pilot) stay <= 2.9x RMS,
# but random (whitened) BPSK/QPSK data symbols reach ~5.8x RMS (worst over 300
# random frames per profile: ROBUST 1.17 at the old RMS 0.2, i.e. 0.94 at 0.16).
# At 0.16 every frame stays below 0.98 of full scale (see
# tests/modem/test_frames.py::test_peak_level_real_frames), so int16 /
# sound-card conversion does not clip.
OUT_RMS = 0.16

# sin^2 rise over the first RAMP guard samples; the postfix uses its mirror.
_RISE = np.sin(np.pi * (np.arange(RAMP) + 0.5) / (2 * RAMP)) ** 2
_WIN = np.ones(NSYM + RAMP)
_WIN[:RAMP] = _RISE
_WIN[NSYM:] = _RISE[::-1]


def _bins(center_hz: float) -> np.ndarray:
    bins = carrier_bins(center_hz)
    if bins[0] < 1 or bins[-1] >= NFFT // 2:
        raise ValueError(f"center_hz {center_hz} puts carriers outside (0, fs/2)")
    return bins


def symbol_cells(
    profile: Profile,
    frame_class: FrameClass,
    coded_bits: np.ndarray,
    center_hz: float = DEFAULT_CENTER_HZ,
) -> np.ndarray:
    """Logical per-symbol carrier values (68, 16) complex, before CARRIER_GAINS and the IFFT.

    (58, 16) for a profile with the former pilot_spacing 5 (see params.symbol_layout).
    """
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
    assert len(header) == HEADER_CELLS
    even = _bins(center_hz) % 2 == 0  # absolute bin parity

    layout = symbol_layout(profile.pilot_spacing)
    cells = np.zeros((len(layout), NCARRIERS), dtype=np.complex128)
    n_data = 0
    n_hdr = 0
    for i, kind in enumerate(layout):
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


def transmitted_cells(
    profile: Profile,
    frame_class: FrameClass,
    coded_bits: np.ndarray,
    center_hz: float = DEFAULT_CENTER_HZ,
) -> np.ndarray:
    """Per-symbol carrier values actually sent (68, 16): symbol_cells * CARRIER_GAINS.

    These are the FFT-bin values fed to the IFFT (before the common RMS
    scaling), i.e. the templates a receiver correlates against for the
    preamble SC/REF symbols.
    """
    return symbol_cells(profile, frame_class, coded_bits, center_hz) * CARRIER_GAINS


def modulate_frame(
    profile: Profile,
    frame_class: FrameClass,
    coded_bits: np.ndarray,
    center_hz: float = DEFAULT_CENTER_HZ,
) -> np.ndarray:
    """Return the float32 8 kHz waveform of one frame (FRAME_SAMPLES = 68*424 + 72 samples).

    RMS is normalised to OUT_RMS = 0.16 (-16 dBFS). A profile with the former
    pilot_spacing 5 gives frame_samples(5) = 58*424 + 72 samples.
    """
    cells = transmitted_cells(profile, frame_class, coded_bits, center_hz)
    bins = _bins(center_hz)
    n_sym = len(cells)
    assert n_sym == frame_symbols(profile.pilot_spacing)

    spec = np.zeros((n_sym, NFFT), dtype=np.complex128)
    spec[:, bins] = cells
    spec[:, NFFT - bins] = np.conj(cells)
    useful = np.fft.ifft(spec, axis=1).real  # (68, 320), real by Hermitian symmetry

    n = np.arange(NSYM + RAMP)
    ext = useful[:, (n - NCP) % NFFT] * _WIN  # (68, 496): guard + useful + postfix

    out = np.zeros(frame_samples(profile.pilot_spacing))
    for k in range(n_sym):
        out[k * NSYM:k * NSYM + NSYM + RAMP] += ext[k]

    out *= OUT_RMS / np.sqrt(np.mean(out ** 2))
    return out.astype(np.float32)
