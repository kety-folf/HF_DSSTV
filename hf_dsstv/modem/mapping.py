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


def _check_bpc(bits_per_cell: int) -> None:
    if bits_per_cell not in (1, 2, 4):
        raise ValueError(f"bits_per_cell must be 1, 2 or 4, got {bits_per_cell}")


def map_bits(bits: np.ndarray, bits_per_cell: int) -> np.ndarray:
    """BPSK: 0->+1, 1->-1. QPSK: (b0,b1) -> ((1-2*b0) + j(1-2*b1))/sqrt(2).
    16-QAM: (b0..b3) -> Gray levels per axis, see _AXIS_LEVEL."""
    _check_bpc(bits_per_cell)
    bits = np.asarray(bits)
    if len(bits) % bits_per_cell:
        raise ValueError("len(bits) must be a multiple of bits_per_cell")
    if bits_per_cell == 4:
        labels = bits.astype(np.int64).reshape(-1, 4) @ _QAM_INDEX_WEIGHTS
        return _QAM_POINTS[labels]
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
    if bits_per_cell == 4:
        v = np.broadcast_to(var, cells.shape).reshape(-1, 1)
        metric = -np.abs(cells.reshape(-1, 1) - _QAM_POINTS[None, :]) ** 2 / v
        llr = np.empty((len(cells), 4), dtype=np.float64)
        for k in range(4):
            zero = _QAM_BITS[:, k] == 0
            llr[:, k] = logsumexp(metric[:, zero], axis=1) - logsumexp(metric[:, ~zero], axis=1)
        return llr.reshape(-1)
    llr = np.empty(2 * len(cells), dtype=np.float64)
    k = 2.0 * _R2 / var
    llr[0::2] = k * cells.real
    llr[1::2] = k * cells.imag
    return llr
