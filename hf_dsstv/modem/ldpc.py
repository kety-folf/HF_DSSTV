"""IEEE 802.11ad LDPC codec, n = 672, rates 1/2 and 3/4.

Encoder: systematic, codeword = [info | parity].  H = [H_s | H_p] with H_p
(the last n-k columns) invertible over GF(2), so parity = H_p^-1 H_s info.
Decoder: layered normalised min-sum (alpha = 0.75), one layer per block row.

LLR convention: positive LLR = bit 0.
"""
from __future__ import annotations

from functools import lru_cache

import numpy as np
import scipy.sparse as sp

from hf_dsstv.modem.ldpc_tables import BASE_MATRICES, Z
from hf_dsstv.modem.params import LDPC_N

ALPHA = 0.75


def _layers(base) -> list[np.ndarray]:
    """Per block row, a (Z, dc) array of variable indices for its Z checks."""
    r = np.arange(Z)
    out = []
    for row in base:
        cols = [j * Z + (r + s) % Z for j, s in enumerate(row) if s >= 0]
        out.append(np.stack(cols, axis=1))
    return out


def _gf2_solve(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    """Return X with A X = B over GF(2); A square and invertible."""
    m = a.shape[0]
    aug = np.concatenate([a, b], axis=1).astype(np.uint8)
    for col in range(m):
        piv = col + np.flatnonzero(aug[col:, col])
        if piv.size == 0:
            raise ValueError("H_p is singular over GF(2)")
        p = piv[0]
        if p != col:
            aug[[col, p]] = aug[[p, col]]
        rows = np.flatnonzero(aug[:, col])
        rows = rows[rows != col]
        aug[rows] ^= aug[col]
    return aug[:, m:]


@lru_cache(maxsize=None)
def _build(rate: str):
    base = BASE_MATRICES[rate]
    layers = _layers(base)
    m = len(base) * Z
    rows = np.concatenate([np.repeat(np.arange(Z) + i * Z, L.shape[1])
                           for i, L in enumerate(layers)])
    cols = np.concatenate([L.ravel() for L in layers])
    h = sp.csr_matrix((np.ones(rows.size, dtype=np.int32), (rows, cols)),
                      shape=(m, LDPC_N))
    k = LDPC_N - m
    dense = h.toarray().astype(np.uint8)
    p = _gf2_solve(dense[:, k:], dense[:, :k])  # (m, k): parity = P @ info
    return h, k, layers, p


class LdpcCode:
    def __init__(self, rate: str):
        if rate not in BASE_MATRICES:
            raise ValueError(f"unsupported LDPC rate {rate!r}")
        self.rate = rate
        self.n = LDPC_N
        self.H, self.k, self._layers, self._p = _build(rate)

    def encode(self, info: np.ndarray) -> np.ndarray:
        info = np.asarray(info, dtype=np.uint8)
        if info.shape != (self.k,):
            raise ValueError(f"info must have shape ({self.k},)")
        parity = (self._p.astype(np.int32) @ info) & 1
        return np.concatenate([info, parity.astype(np.uint8)])

    def _syndrome_ok(self, hard: np.ndarray) -> bool:
        return not any(np.bitwise_xor.reduce(hard[L], axis=1).any()
                       for L in self._layers)

    def decode(self, llr: np.ndarray, max_iter: int = 50) -> tuple[np.ndarray, bool]:
        L = np.array(llr, dtype=np.float64)
        if L.shape != (self.n,):
            raise ValueError(f"llr must have shape ({self.n},)")
        hard = L < 0
        if self._syndrome_ok(hard):
            return hard[: self.k].astype(np.uint8), True
        R = [np.zeros(idx.shape) for idx in self._layers]
        ar = np.arange(Z)
        ok = False
        for _ in range(max_iter):
            for li, idx in enumerate(self._layers):
                q = L[idx] - R[li]
                neg = q < 0
                mag = np.abs(q)
                am = np.argmin(mag, axis=1)
                min1 = mag[ar, am]
                mag[ar, am] = np.inf
                min2 = mag.min(axis=1)
                out_mag = np.where(np.arange(idx.shape[1]) == am[:, None],
                                   min2[:, None], min1[:, None]) * ALPHA
                out_neg = np.logical_xor.reduce(neg, axis=1)[:, None] ^ neg
                r_new = np.where(out_neg, -out_mag, out_mag)
                L[idx] = q + r_new
                R[li] = r_new
            hard = L < 0
            if self._syndrome_ok(hard):
                ok = True
                break
        return hard[: self.k].astype(np.uint8), ok
