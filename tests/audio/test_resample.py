import numpy as np
import pytest

from hf_dsstv.audio.resample import StreamingDecimator, from_modem_rate, to_modem_rate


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


# ---------------------------------------------------------------- streaming (R16)
def test_streaming_decimator_blockwise_equals_one_shot():
    rng = np.random.default_rng(7)
    x = rng.normal(0, 0.3, 48000 * 3).astype(np.float32)
    whole = StreamingDecimator(48000).process(x)
    assert whole.dtype == np.float32 and whole.size == x.size // 6
    for seed in range(5):
        r = np.random.default_rng(seed)
        d = StreamingDecimator(48000)
        out, i = [], 0
        while i < x.size:
            n = int(r.integers(0, 2000))  # random block sizes, empty blocks included
            out.append(d.process(x[i:i + n]))
            i += n
        y = np.concatenate(out)
        assert y.size == whole.size
        assert np.max(np.abs(y - whole)) < 1e-6


def test_streaming_decimator_passes_band_rejects_alias():
    d = StreamingDecimator(48000)
    y = d.process(_tone(1500, 48000, 2.0))[1000:]
    assert abs(_peak(y, 8000) - 1500) < 2
    assert np.sqrt(np.mean(y ** 2)) == pytest.approx(0.5 / np.sqrt(2), rel=0.02)
    # 6.5 kHz would alias to 1.5 kHz without the low-pass
    z = StreamingDecimator(48000).process(_tone(6500, 48000, 2.0))[1000:]
    assert np.sqrt(np.mean(z ** 2)) < 0.5 / np.sqrt(2) * 10 ** (-60 / 20)


def test_streaming_decimator_matches_one_shot_resampler_in_band():
    x = _tone(1500, 48000, 2.0)
    a = StreamingDecimator(48000).process(x)
    b = to_modem_rate(x, 48000)
    lag = StreamingDecimator(48000).delay_samples  # constant group delay at 8 kHz
    n = min(a.size - lag, b.size) - 400
    assert np.max(np.abs(a[lag + 200:lag + n] - b[200:n])) < 0.01


def test_streaming_decimator_rejects_bad_rate():
    with pytest.raises(ValueError):
        StreamingDecimator(44100)
    assert StreamingDecimator(8000).process(np.ones(5, np.float32)).tolist() == [1.0] * 5
