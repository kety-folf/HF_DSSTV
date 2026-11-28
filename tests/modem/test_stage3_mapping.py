import numpy as np
import pytest

from hf_dsstv.modem.mapping import demap_llr, map_bits

BPC = [3, 5]


def _all_labels(bpc):
    return np.array(
        [[(i >> s) & 1 for s in range(bpc - 1, -1, -1)] for i in range(1 << bpc)], dtype=np.uint8
    )


@pytest.mark.parametrize("bpc", BPC)
def test_unit_mean_power(bpc):
    cells = map_bits(_all_labels(bpc).reshape(-1), bpc)
    assert len(cells) == 1 << bpc
    assert np.mean(np.abs(cells) ** 2) == pytest.approx(1.0)


def test_psk8_on_unit_circle_and_gray_neighbours():
    cells = map_bits(_all_labels(3).reshape(-1), 3)
    assert np.allclose(np.abs(cells), 1.0)
    order = np.argsort(np.angle(cells) % (2 * np.pi))
    for a, b in zip(order, np.roll(order, -1)):
        assert bin(int(a) ^ int(b)).count("1") == 1


@pytest.mark.parametrize("bpc", BPC)
def test_labels_map_to_distinct_points(bpc):
    cells = map_bits(_all_labels(bpc).reshape(-1), bpc)
    d = np.abs(cells[:, None] - cells[None, :]) + np.eye(len(cells))
    assert d.min() > 1e-6


@pytest.mark.parametrize("bpc", BPC)
def test_clean_channel_llr_signs_recover_every_label(bpc):
    bits = _all_labels(bpc).reshape(-1)
    llr = demap_llr(map_bits(bits, bpc), 0.05, bpc)
    assert len(llr) == len(bits)
    assert np.array_equal((llr < 0).astype(np.uint8), bits)


@pytest.mark.parametrize("bpc", BPC)
def test_llr_finite_and_grow_as_noise_falls(bpc):
    cells = map_bits(_all_labels(bpc).reshape(-1), bpc)
    rng = np.random.default_rng(3)
    noisy = cells + 0.02 * (rng.standard_normal(cells.shape) + 1j * rng.standard_normal(cells.shape))
    prev = 0.0
    for var in (1.0, 0.3, 0.1, 0.03):
        llr = demap_llr(noisy, var, bpc)
        assert np.all(np.isfinite(llr))
        mag = np.abs(llr).mean()
        assert mag > prev
        prev = mag


def test_cross32_neighbour_labels_mostly_gray():
    cells = map_bits(_all_labels(5).reshape(-1), 5)
    dmin = min(abs(a - b) for i, a in enumerate(cells) for b in cells[i + 1:])
    bad = sum(
        1
        for i in range(32)
        for j in range(i + 1, 32)
        if abs(cells[i] - cells[j]) < dmin * 1.001 and bin(i ^ j).count("1") > 1
    )
    assert bad <= 8
