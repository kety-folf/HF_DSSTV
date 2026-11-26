import numpy as np
import pytest

from hf_dsstv.modem.ldpc import LdpcCode


def bpsk_llr(cw, ebn0_db, rate, rng):
    x = 1.0 - 2.0 * cw
    sigma2 = 1 / (2 * rate * 10 ** (ebn0_db / 10))
    y = x + rng.normal(0, np.sqrt(sigma2), x.size)
    return 2 * y / sigma2


@pytest.mark.parametrize("rate,k", [("1/2", 336), ("3/4", 504)])
def test_codeword_valid(rate, k):
    c = LdpcCode(rate); rng = np.random.default_rng(1)
    info = rng.integers(0, 2, k, dtype=np.uint8)
    cw = c.encode(info)
    assert cw.shape == (672,) and np.array_equal(cw[:k], info)
    assert not (c.H @ cw % 2).any()


@pytest.mark.parametrize("rate", ["1/2", "3/4"])
def test_decode_noiseless(rate):
    c = LdpcCode(rate); info = np.random.default_rng(2).integers(0, 2, c.k, dtype=np.uint8)
    out, ok = c.decode(10.0 * (1 - 2.0 * c.encode(info)))
    assert ok and np.array_equal(out, info)


def test_rate_half_awgn_fer():
    c = LdpcCode("1/2"); rng = np.random.default_rng(3); fails = 0
    for _ in range(200):
        info = rng.integers(0, 2, c.k, dtype=np.uint8)
        out, ok = c.decode(bpsk_llr(c.encode(info), 2.5, 0.5, rng))
        fails += (not ok) or (not np.array_equal(out, info))
    assert fails / 200 < 0.05


# Regression guard on the tables: first row of each block row of H
# (0-based column indices), as listed in the RPTU WiGig alist files.
@pytest.mark.parametrize("rate,block_row,cols", [
    ("1/2", 0, [40, 122, 181, 257, 354]),
    ("1/2", 3, [69, 144, 222, 272, 435, 468]),
    ("1/2", 7, [64, 160, 199, 266, 340, 517, 610, 654]),
    ("3/4", 0, [35, 61, 125, 148, 208, 251, 291, 300, 364, 396, 437, 465, 532]),
    ("3/4", 3, [25, 64, 88, 160, 199, 213, 266, 309, 340, 434, 480, 517, 559, 610, 654]),
])
def test_h_rows_match_reference(rate, block_row, cols):
    c = LdpcCode(rate)
    row = c.H[block_row * 42].toarray().ravel()
    assert list(np.flatnonzero(row)) == cols


@pytest.mark.parametrize("rate,k", [("1/2", 336), ("3/4", 504)])
def test_h_shape_and_bad_rate(rate, k):
    c = LdpcCode(rate)
    assert c.n == 672 and c.k == k and c.H.shape == (672 - k, 672)
    with pytest.raises(ValueError):
        LdpcCode("2/3")
