import numpy as np
import pytest

from hf_dsstv.audio.resample import from_modem_rate, to_modem_rate


def _tone(f, rate, secs, amp=0.5):
    t = np.arange(int(secs * rate)) / rate
    return (amp * np.sin(2 * np.pi * f * t)).astype(np.float32)


def _peak(x, fs):
    spec = np.abs(np.fft.rfft(x * np.hanning(len(x)), 8 * len(x)))
    return np.argmax(spec) * fs / (8 * len(x))


def test_stereo_44100_to_modem():
    m = _tone(1500, 44100, 2.0)
    x = np.stack([m, m], axis=1)
    y = to_modem_rate(x, 44100)
    assert y.dtype == np.float32 and y.ndim == 1
    assert abs(len(y) - len(m) * 8000 / 44100) <= 2
    assert abs(_peak(y, 8000) - 1500) < 2
    assert np.sqrt(np.mean(y[200:-200] ** 2)) == pytest.approx(0.5 / np.sqrt(2), rel=0.05)


def test_mono_8000_passthrough():
    m = _tone(1500, 8000, 1.0)
    assert np.allclose(to_modem_rate(m, 8000), m, atol=1e-6)


def test_roundtrip_48000():
    m = _tone(1500, 48000, 2.0)
    y = to_modem_rate(m, 48000)
    assert abs(len(y) - len(m) // 6) <= 2
    z = from_modem_rate(y, 48000)
    assert z.dtype == np.float32 and abs(len(z) - len(m)) <= 12
    assert abs(_peak(z, 48000) - 1500) < 2
