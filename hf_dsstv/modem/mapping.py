"""BPSK / Gray-QPSK / Gray-16QAM mapping and exact LLR demapping.

LLR convention: positive LLR means bit 0 (as expected by the LDPC decoder).
"""
import numpy as np
from scipy.special import logsumexp

_R2 = np.sqrt(2.0)

# 16-QAM: each axis is a 2-bit Gray label over levels {-3, -1, 1, 3}, scaled by
# 1/sqrt(10) for unit mean power. Bits (b0,b1) on the I axis and (b2,b3) on Q.
_AXIS_LEVEL = {(0, 0): -3.0, (0, 1): -1.0, (1, 1): 1.0, (1, 0): 3.0}
_QAM_BITS = np.array(
    [[b0, b1, b2, b3] for b0 in (0, 1) for b1 in (0, 1) for b2 in (0, 1) for b3 in (0, 1)],
    dtype=np.int64,
)
_QAM_POINTS = np.array(
    [(_AXIS_LEVEL[(b0, b1)] + 1j * _AXIS_LEVEL[(b2, b3)]) / np.sqrt(10.0) for b0, b1, b2, b3 in _QAM_BITS],
    dtype=np.complex128,
)
_QAM_INDEX_WEIGHTS = np.array([8, 4, 2, 1], dtype=np.int64)
# Table row i holds the point for the 4-bit label i (MSB first).
assert np.allclose(_QAM_POINTS[_QAM_BITS @ _QAM_INDEX_WEIGHTS], _QAM_POINTS)

# 8-PSK: angle position k carries the reflected-Gray label _PSK8_GRAY[k], so
# neighbours on the circle (including the wrap) differ in one bit. Unit circle.
_PSK8_GRAY = (0, 1, 3, 2, 6, 7, 5, 4)
_PSK8_INDEX_WEIGHTS = np.array([4, 2, 1], dtype=np.int64)
_PSK8_TABLE = np.empty(8, dtype=np.complex128)  # row i = point for 3-bit label i
for _k, _g in enumerate(_PSK8_GRAY):
    _PSK8_TABLE[_g] = np.exp(1j * 2.0 * np.pi * _k / 8.0)
_PSK8_LABEL_BITS = np.array([[(i >> 2) & 1, (i >> 1) & 1, i & 1] for i in range(8)], dtype=np.int64)

# Cross 32-QAM: 6x6 grid (levels +-1,+-3,+-5) minus the four corners. Bits b0,b1 are the
# I and Q sign (1 = negative), so the constellation is mirrored across both axes and
# points adjacent over an axis differ in one bit. Bits b2..b4 label |I|,|Q| inside a
# quadrant. A perfect Gray labelling of the cross does not exist; this is the best
# found (two neighbour pairs per quadrant differ in two bits).
_Q32_LABEL = {(1, 1): 0, (1, 3): 1, (1, 5): 2, (3, 1): 4, (3, 3): 5, (3, 5): 3, (5, 1): 6, (5, 3): 7}
_Q32_POINTS = np.empty(32, dtype=np.complex128)  # row i = point for 5-bit label i
for _b0 in (0, 1):
    for _b1 in (0, 1):
        for (_ai, _aq), _low in _Q32_LABEL.items():
            _Q32_POINTS[(_b0 << 4) | (_b1 << 3) | _low] = (1 - 2 * _b0) * _ai + 1j * (1 - 2 * _b1) * _aq
_Q32_POINTS = _Q32_POINTS / np.sqrt(np.mean(np.abs(_Q32_POINTS) ** 2))
_Q32_INDEX_WEIGHTS = np.array([16, 8, 4, 2, 1], dtype=np.int64)
_Q32_LABEL_BITS = np.array([[(i >> s) & 1 for s in (4, 3, 2, 1, 0)] for i in range(32)], dtype=np.int64)

# bits_per_cell -> (points indexed by label, bits of each label, label weights)
_TABLES = {
    3: (_PSK8_TABLE, _PSK8_LABEL_BITS, _PSK8_INDEX_WEIGHTS),
    4: (_QAM_POINTS, _QAM_BITS, _QAM_INDEX_WEIGHTS),
    5: (_Q32_POINTS, _Q32_LABEL_BITS, _Q32_INDEX_WEIGHTS),
}


def _check_bpc(bits_per_cell: int) -> None:
    if bits_per_cell not in (1, 2, 3, 4, 5):
        raise ValueError(f"bits_per_cell must be 1, 2, 3, 4 or 5, got {bits_per_cell}")


def map_bits(bits: np.ndarray, bits_per_cell: int) -> np.ndarray:
    """BPSK: 0->+1, 1->-1. QPSK: (b0,b1) -> ((1-2*b0) + j(1-2*b1))/sqrt(2).
    16-QAM: (b0..b3) -> Gray levels per axis, see _AXIS_LEVEL."""
    _check_bpc(bits_per_cell)
    bits = np.asarray(bits)
    if len(bits) % bits_per_cell:
        raise ValueError("len(bits) must be a multiple of bits_per_cell")
    if bits_per_cell >= 3:
        pts, _, w = _TABLES[bits_per_cell]
        return pts[bits.astype(np.int64).reshape(-1, bits_per_cell) @ w]
    s = 1.0 - 2.0 * bits.astype(np.float64)
    if bits_per_cell == 1:
        return s.astype(np.complex128)
    return ((s[0::2] + 1j * s[1::2]) / _R2).astype(np.complex128)


def demap_llr(cells: np.ndarray, noise_var, bits_per_cell: int) -> np.ndarray:
    """Exact LLRs for cells equalised to unit gain.

    noise_var is the complex noise variance per cell (scalar or per-cell array).
    BPSK: 4*Re(y)/var. QPSK: 2*sqrt(2)*Re(y)/var and 2*sqrt(2)*Im(y)/var,
    interleaved so cell j yields bits 2j, 2j+1. 16-QAM: exact per-bit LLRs over
    all 16 points, bits 4j..4j+3 for cell j.
    """
    _check_bpc(bits_per_cell)
    cells = np.asarray(cells, dtype=np.complex128)
    var = np.asarray(noise_var, dtype=np.float64)
    if bits_per_cell == 1:
        return 4.0 * cells.real / var
    if bits_per_cell >= 3:
        pts, lbits, _ = _TABLES[bits_per_cell]
        v = np.broadcast_to(var, cells.shape).reshape(-1, 1)
        metric = -np.abs(cells.reshape(-1, 1) - pts[None, :]) ** 2 / v
        llr = np.empty((len(cells), bits_per_cell), dtype=np.float64)
        for k in range(bits_per_cell):
            zero = lbits[:, k] == 0
            llr[:, k] = logsumexp(metric[:, zero], axis=1) - logsumexp(metric[:, ~zero], axis=1)
        return llr.reshape(-1)
    llr = np.empty(2 * len(cells), dtype=np.float64)
    k = 2.0 * _R2 / var
    llr[0::2] = k * cells.real
    llr[1::2] = k * cells.imag
    return llr
