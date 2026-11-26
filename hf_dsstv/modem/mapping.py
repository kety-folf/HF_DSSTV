"""BPSK / Gray-QPSK mapping and exact LLR demapping.

LLR convention: positive LLR means bit 0 (as expected by the LDPC decoder).
"""
import numpy as np

_R2 = np.sqrt(2.0)


def _check_bpc(bits_per_cell: int) -> None:
    if bits_per_cell not in (1, 2):
        raise ValueError(f"bits_per_cell must be 1 or 2, got {bits_per_cell}")


def map_bits(bits: np.ndarray, bits_per_cell: int) -> np.ndarray:
    """BPSK: 0->+1, 1->-1. QPSK: (b0,b1) -> ((1-2*b0) + j(1-2*b1))/sqrt(2)."""
    _check_bpc(bits_per_cell)
    bits = np.asarray(bits)
    if len(bits) % bits_per_cell:
        raise ValueError("len(bits) must be a multiple of bits_per_cell")
    s = 1.0 - 2.0 * bits.astype(np.float64)
    if bits_per_cell == 1:
        return s.astype(np.complex128)
    return ((s[0::2] + 1j * s[1::2]) / _R2).astype(np.complex128)


def demap_llr(cells: np.ndarray, noise_var, bits_per_cell: int) -> np.ndarray:
    """Exact LLRs for cells equalised to unit gain.

    noise_var is the complex noise variance per cell (scalar or per-cell array).
    BPSK: 4*Re(y)/var. QPSK: 2*sqrt(2)*Re(y)/var and 2*sqrt(2)*Im(y)/var,
    interleaved so cell j yields bits 2j, 2j+1.
    """
    _check_bpc(bits_per_cell)
    cells = np.asarray(cells, dtype=np.complex128)
    var = np.asarray(noise_var, dtype=np.float64)
    if bits_per_cell == 1:
        return 4.0 * cells.real / var
    llr = np.empty(2 * len(cells), dtype=np.float64)
    k = 2.0 * _R2 / var
    llr[0::2] = k * cells.real
    llr[1::2] = k * cells.imag
    return llr
