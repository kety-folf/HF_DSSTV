import numpy as np
import pytest

from hf_dsstv.sim.channel import add_awgn, apply_offset, simulate, watterson

FS = 8000


def _tone(f, secs, amp=0.5):
    t = np.arange(int(secs * FS)) / FS
    return (amp * np.sin(2 * np.pi * f * t)).astype(np.float64)


def _peak_freq(x):
    n = len(x)
    spec = np.abs(np.fft.rfft(x * np.hanning(n), 8 * n))
    return np.argmax(spec) * FS / (8 * n)


@pytest.mark.parametrize("snr", [0.0, 10.0, 20.0])
def test_awgn_snr_in_2500hz(snr):
    rng = np.random.default_rng(1)
    x = _tone(1500, 20)
    y = add_awgn(x, snr, rng)
    noise = y - x
    spec = np.fft.rfft(noise)
    f = np.fft.rfftfreq(len(noise), 1 / FS)
    spec[f > 2500] = 0
    nb = np.fft.irfft(spec, len(noise))
    measured = 10 * np.log10(np.mean(x ** 2) / np.mean(nb ** 2))
    assert abs(measured - snr) < 0.5


def test_watterson_power_and_fading():
    rng = np.random.default_rng(2)
    x = np.random.default_rng(3).standard_normal(60 * FS) * 0.1
    x = x + _tone(1500, 60, 0.2)
    y = watterson(x, "moderate", rng)
    assert y.shape == x.shape
    ratio = 10 * np.log10(np.mean(y ** 2) / np.mean(x ** 2))
    assert abs(ratio) < 1.0
    rms = np.sqrt(np.mean(y.reshape(60, FS) ** 2, axis=1))
    assert rms.min() / rms.max() < 0.3


def test_watterson_unknown_profile():
    with pytest.raises(ValueError):
        watterson(np.zeros(100), "bogus", np.random.default_rng(0))


def test_apply_offset_shifts_tone():
    y = apply_offset(_tone(1500, 4), 50.0, 0.0)
    assert abs(_peak_freq(y) - 1550) < 1.0


def test_apply_offset_ppm_scales_frequency():
    y = apply_offset(_tone(1500, 8), 0.0, 100.0)
    assert abs(_peak_freq(y) - 1500 / (1 + 100e-6)) < 0.5
    assert abs(len(y) - 64000 * (1 + 100e-6)) <= 1


def test_simulate_shape_dtype_and_determinism():
    x = _tone(1500, 3)
    a = simulate(x, 15.0, "moderate", freq_hz=10.0, ppm=20.0, seed=5)
    b = simulate(x, 15.0, "moderate", freq_hz=10.0, ppm=20.0, seed=5)
    c = simulate(x, 15.0, "awgn", seed=5)
    assert a.dtype == np.float32 and a.shape == x.shape
    assert np.array_equal(a, b)
    assert c.shape == x.shape


def test_simulate_unknown_channel():
    with pytest.raises(ValueError):
        simulate(_tone(1500, 1), 10.0, "nope")
