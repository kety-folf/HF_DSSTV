"""Frame header code for HF_DSSTV: 4 information bits in 28 cells.

Construction
    Information value  v = profile_id * 4 + frame_class   (profile_id 0-3,
    frame_class 0-2 as FrameClass; 3 is reserved).
    Codeword           row v of the Sylvester Hadamard matrix of order 32,
                       truncated to its first 28 columns (+/-1 values).

Decoding (maximum likelihood over the 16 candidate rows)
    Input soft values must already be equalised to unit signal amplitude.
    corr_k     = sum_i soft[i] * row_k[i]   for k = 0..15
    best       = argmax_k corr_k
    confidence = corr_best / 28             (mean agreement with the row)
    The header is accepted when confidence >= THRESHOLD (0.56) and the decoded
    frame class is valid (not the reserved class 3); otherwise None is returned.

Why 0.56 (no ||soft|| normalisation): with unit amplitude and sigma = 1 noise
the correlation of a true header is 28 +/- 5.3, so the confidence is about
1.0 +/- 0.19 and falls below 0.56 about 1% of the time. Pure noise gives a
per-row correlation of about 0 +/- 5.3, so exceeding 0.56 (15.7) has
probability about 0.0015 per row and about 2.4% over the 16 rows. Expected
figures: about 99% correct decodes and about 97% rejections of pure noise.
"""
from __future__ import annotations

from enum import IntEnum

import numpy as np
from scipy.linalg import hadamard

HEADER_LEN = 28
THRESHOLD = 0.56

_H = hadamard(32)[:16, :HEADER_LEN].astype(float)  # 16 candidate codewords


class FrameClass(IntEnum):
    DATA = 0
    CONTROL = 1
    HEADER = 2


def encode_header(profile_id: int, frame_class: FrameClass) -> np.ndarray:
    """Return the 28-cell +/-1.0 header for a profile id (0-3) and frame class."""
    if not 0 <= int(profile_id) <= 3:
        raise ValueError(f"profile_id must be 0-3, got {profile_id}")
    try:
        fc = FrameClass(int(frame_class))
    except ValueError:
        raise ValueError(f"frame_class must be a FrameClass, got {frame_class}") from None
    v = int(profile_id) * 4 + int(fc)
    return _H[v].copy()


def decode_header(soft: np.ndarray) -> tuple[int, FrameClass, float] | None:
    """Decode 28 unit-amplitude soft values.

    Returns (profile_id, frame_class, confidence), or None when the confidence
    is below THRESHOLD or the decoded frame class is reserved/invalid.
    """
    soft = np.asarray(soft, dtype=float)
    if soft.shape != (HEADER_LEN,):
        raise ValueError(f"expected {HEADER_LEN} soft values, got shape {soft.shape}")
    corr = _H @ soft
    best = int(np.argmax(corr))
    confidence = float(corr[best]) / HEADER_LEN
    if confidence < THRESHOLD:
        return None
    profile_id, fc_value = divmod(best, 4)
    try:
        frame_class = FrameClass(fc_value)
    except ValueError:
        return None
    return profile_id, frame_class, confidence
