"""Frame header code for HF_DSSTV: 4 information bits in 32 cells.

Construction
    Information value  v = profile_id * 4 + frame_class   (profile_id 0-3,
    frame_class 0-2 as FrameClass; 3 is reserved).
    Codeword           row v of the Sylvester Hadamard matrix of order 32,
                       all 32 columns (+/-1 values, HEADER_CELLS = 32). Rows
                       0..15 are mutually orthogonal.

Decoding (maximum likelihood over the 16 candidate rows)
    Input soft values must already be equalised to unit signal amplitude.
    corr_k     = sum_i soft[i] * row_k[i]   for k = 0..15
    best       = argmax_k corr_k
    confidence = corr_best / 32             (mean agreement with the row)
    The header is accepted when confidence >= THRESHOLD (0.56), the decoded
    frame class is valid (not the reserved class 3) and the decoded profile id
    is a defined profile (in PROFILE_BY_ID; id 3 is undefined). Soft vectors
    containing NaN or inf are rejected. Otherwise None is returned.

Why 0.56 (no ||soft|| normalisation): with unit amplitude and sigma = 1 noise
the correlation of a true header is 32 +/- sqrt(32) = 32 +/- 5.66, so the
confidence is 1.0 +/- 0.177 and falls below 0.56 (z = -2.49) about 0.6% of the
time. Pure noise gives a per-row correlation of 0 +/- 5.66; exceeding
0.56 * 32 = 17.9 (z = 3.17) has probability about 7.6e-4 per row, and the 16
orthogonal rows are independent, so about 1.2% of pure-noise vectors pass the
threshold (the "~1.3%" upper figure). Only 9 of the 16 rows are valid
(profile 0-2 x class 0-2), so about 0.7% of pure noise is actually accepted.
Expected figures: about 99.4% correct decodes at sigma = 1 and about 99% of
pure noise rejected.
"""
from __future__ import annotations

from enum import IntEnum

import numpy as np
from scipy.linalg import hadamard

from hf_dsstv.modem.params import HEADER_CELLS, PROFILE_BY_ID

THRESHOLD = 0.56

_H = hadamard(32)[:16, :HEADER_CELLS].astype(float)  # 16 candidate codewords
assert HEADER_CELLS == 32


class FrameClass(IntEnum):
    DATA = 0
    CONTROL = 1
    HEADER = 2


def encode_header(profile_id: int, frame_class: FrameClass) -> np.ndarray:
    """Return the 32-cell +/-1.0 header for a profile id (0-3) and frame class."""
    if not 0 <= int(profile_id) <= 3:
        raise ValueError(f"profile_id must be 0-3, got {profile_id}")
    try:
        fc = FrameClass(int(frame_class))
    except ValueError:
        raise ValueError(f"frame_class must be a FrameClass, got {frame_class}") from None
    v = int(profile_id) * 4 + int(fc)
    return _H[v].copy()


def decode_header(soft: np.ndarray) -> tuple[int, FrameClass, float] | None:
    """Decode HEADER_CELLS (32) unit-amplitude soft values.

    Returns (profile_id, frame_class, confidence), or None when the confidence
    is below THRESHOLD, any soft value is non-finite, the decoded frame class
    is reserved, or the decoded profile id is not a defined profile.
    """
    soft = np.asarray(soft, dtype=float)
    if soft.shape != (HEADER_CELLS,):
        raise ValueError(f"expected {HEADER_CELLS} soft values, got shape {soft.shape}")
    if not np.all(np.isfinite(soft)):
        return None
    corr = _H @ soft
    best = int(np.argmax(corr))
    confidence = float(corr[best]) / HEADER_CELLS
    if confidence < THRESHOLD:
        return None
    profile_id, fc_value = divmod(best, 4)
    if profile_id not in PROFILE_BY_ID:
        return None
    try:
        frame_class = FrameClass(fc_value)
    except ValueError:
        return None
    return profile_id, frame_class, confidence
