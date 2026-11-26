"""Multiplicative block interleaver: input i goes to output (i*241) mod N."""
from math import gcd

import numpy as np

STRIDE = 241


def _perm(n: int) -> np.ndarray:
    if gcd(STRIDE, n) != 1:
        raise ValueError(f"length {n} is not coprime with {STRIDE}")
    return (np.arange(n) * STRIDE) % n


def interleave(bits: np.ndarray) -> np.ndarray:
    x = np.asarray(bits)
    out = np.empty_like(x)
    out[_perm(len(x))] = x
    return out


def deinterleave(x: np.ndarray) -> np.ndarray:
    x = np.asarray(x)
    return x[_perm(len(x))]
