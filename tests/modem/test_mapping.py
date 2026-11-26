import numpy as np
import pytest

from hf_dsstv.modem.interleave import deinterleave, interleave
from hf_dsstv.modem.mapping import demap_llr, map_bits


def _noisy(cells, sigma2, rng):
    s = np.sqrt(sigma2 / 2)
    return cells + s * (rng.standard_normal(cells.shape) + 1j * rng.standard_normal(cells.shape))


@pytest.mark.parametrize("bpc", [1, 2])
def test_map_demap_roundtrip_high_snr(bpc):
    rng = np.random.default_rng(1)
    bits = rng.integers(0, 2, 1344).astype(np.uint8)
    cells = map_bits(bits, bpc)
    assert cells.dtype == np.complex128
    assert len(cells) == len(bits) // bpc
    llr = demap_llr(_noisy(cells, 0.01, rng), 0.01, bpc)
    assert len(llr) == len(bits)
    assert np.array_equal((llr < 0).astype(np.uint8), bits)


def test_mapping_constellation():
    assert np.allclose(map_bits(np.array([0, 1]), 1), [1, -1])
    r = 1 / np.sqrt(2)
    assert np.allclose(map_bits(np.array([0, 0, 0, 1, 1, 0, 1, 1]), 2),
                       [r + 1j * r, r - 1j * r, -r + 1j * r, -r - 1j * r])


def test_llr_positive_means_zero_and_per_cell_noise():
    cells = map_bits(np.array([0, 1, 1, 0]), 2)
    llr = demap_llr(cells, np.array([0.5, 2.0]), 2)
    assert llr[0] > 0 and llr[1] < 0 and llr[2] < 0 and llr[3] > 0
    assert abs(llr[0]) > abs(llr[2]) * 0 and abs(llr[0]) == pytest.approx(abs(llr[1]))
    assert abs(llr[0]) == pytest.approx(4 * abs(llr[2]))


def test_map_bits_validation():
    with pytest.raises(ValueError):
        map_bits(np.array([0, 1, 0]), 2)
    with pytest.raises(ValueError):
        map_bits(np.array([0, 1]), 3)


def test_bpsk_llr_scaling_numeric():
    rng = np.random.default_rng(7)
    sigma2 = 0.5
    cells = map_bits(np.zeros(200000, dtype=np.uint8), 1)
    llr = demap_llr(_noisy(cells, sigma2, rng), sigma2, 1)
    assert llr.mean() == pytest.approx(4 / sigma2, rel=0.05)


@pytest.mark.parametrize("n", [672, 1344])
def test_interleave_roundtrip_and_spread(n):
    rng = np.random.default_rng(2)
    x = rng.integers(0, 2, n).astype(np.uint8)
    y = interleave(x)
    assert np.array_equal(deinterleave(y), x)
    f = rng.standard_normal(n)
    assert np.array_equal(deinterleave(interleave(f)), f)
    pos = interleave(np.arange(n))
    inv = np.empty(n, int)
    inv[pos] = np.arange(n)  # inv[k] = output position of input k
    d = np.abs(np.diff(inv))
    d = np.minimum(d, n - d)
    assert d.min() >= 14


def test_interleave_rejects_non_coprime():
    with pytest.raises(ValueError):
        interleave(np.zeros(241 * 2, dtype=np.uint8))
