import numpy as np

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.frames import build_frame
from hf_dsstv.modem.params import FS, PROFILES
from hf_dsstv.station.busy import BusyDetector

SIGNAL_BW_HZ = 470.0


def _frame(center_hz):
    prof = PROFILES["ROBUST"]
    rng = np.random.default_rng(1)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    return build_frame(prof, FrameClass.DATA, pl, center_hz=center_hz).astype(np.float64)


def _noisy(x, snr_db, seed=2):
    """x plus white noise; SNR is signal power vs noise power in the 470 Hz passband."""
    ps = np.mean(x ** 2)
    n_inband = ps / 10 ** (snr_db / 10)
    var = n_inband * (FS / 2) / SIGNAL_BW_HZ
    rng = np.random.default_rng(seed)
    return (x + rng.normal(0, np.sqrt(var), x.size)).astype(np.float32)


def test_white_noise_not_busy():
    d = BusyDetector()
    d.feed(np.random.default_rng(0).normal(0, 0.1, 3 * FS).astype(np.float32))
    assert d.ready()
    assert not d.is_busy()
    assert d.level_db() < 3.0


def test_frame_in_passband_busy():
    d = BusyDetector()
    d.feed(_noisy(_frame(1500.0), 6.0))
    assert d.ready()
    assert d.is_busy()
    assert d.level_db() > 6.0


def test_frame_outside_passband_not_busy():
    d = BusyDetector()
    d.feed(_noisy(_frame(2500.0), 6.0))
    assert d.ready()
    assert not d.is_busy()


def test_under_window_not_busy_and_not_ready():
    d = BusyDetector()
    x = _noisy(_frame(1500.0), 6.0)
    d.feed(x[: int(1.9 * FS)])
    assert not d.ready()
    assert not d.is_busy()
    d.feed(x[int(1.9 * FS): int(2.1 * FS)])
    assert d.ready()
    assert d.is_busy()


def test_floor_bands_follow_centre():
    # A frame at 1000 Hz is in-band for a detector centred at 1000 Hz.
    d = BusyDetector(center_hz=1000.0)
    d.feed(_noisy(_frame(1000.0), 6.0))
    assert d.is_busy()


def test_chunked_feed_keeps_last_window():
    d = BusyDetector()
    x = _noisy(_frame(1500.0), 6.0)
    for i in range(0, x.size, 160):
        d.feed(x[i:i + 160])
    assert d.is_busy()
    # Then 2 s of noise only: the frame has left the window.
    d.feed(np.random.default_rng(5).normal(0, 0.1, 2 * FS).astype(np.float32))
    assert not d.is_busy()


NOISE_SD = 0.1


def _idle(d, seconds=10.0, seed=50):
    d.feed(np.random.default_rng(seed).normal(0, NOISE_SD, int(seconds * FS)).astype(np.float32))
    assert d.ready() and not d.is_busy()


def _with_noise(x, snr_db, bw_hz, seed):
    """x scaled to snr_db over the noise in bw_hz, plus NOISE_SD white noise."""
    n_bw = NOISE_SD ** 2 * bw_hz / (FS / 2)
    x = x * np.sqrt(n_bw * 10 ** (snr_db / 10) / np.mean(x ** 2))
    return (x + np.random.default_rng(seed).normal(0, NOISE_SD, x.size)).astype(np.float32)


def _voice(seed, seconds=2.0):
    from scipy.signal import butter, sosfilt
    r = np.random.default_rng(seed)
    v = sosfilt(butter(6, [300, 2700], btype="band", fs=FS, output="sos"),
                r.normal(0, 1, int(seconds * FS)))
    v = sosfilt(butter(1, 800, fs=FS, output="sos"), v)
    return v * (0.5 + 0.5 * np.sin(2 * np.pi * 4 * np.arange(v.size) / FS + r.uniform(0, 6)))


def test_wideband_voice_10db_busy_after_idle():
    for seed in range(10):
        d = BusyDetector()
        _idle(d, seed=seed + 200)
        d.feed(_with_noise(_voice(seed), 10.0, 2400.0, seed + 300))
        assert d.is_busy(), seed
        assert d.abs_level_db() > 6.0


def test_full_inband_frame_3db_busy():
    for seed in range(10):
        d = BusyDetector()
        _idle(d, seed=seed + 400)
        d.feed(_with_noise(_frame(1500.0), 3.0, SIGNAL_BW_HZ, seed + 500))
        assert d.is_busy(), seed


def test_half_overlapping_frame_10db_busy():
    for seed in range(10):
        d = BusyDetector()
        _idle(d, seed=seed + 600)
        d.feed(_with_noise(_frame(1900.0), 10.0, SIGNAL_BW_HZ, seed + 700))
        assert d.is_busy(), seed


def test_noise_alone_never_busy_over_100_windows():
    d = BusyDetector()
    rng = np.random.default_rng(800)
    false_busy = 0
    for _ in range(310):  # 10 to settle, then 300 decision windows
        d.feed(rng.normal(0, NOISE_SD, 2 * FS).astype(np.float32))
        false_busy += d.ready() and d.is_busy()
    assert false_busy == 0
    assert d.level_db() < 3.0 and d.abs_level_db() < 6.0


def test_not_ready_until_floor_history():
    d = BusyDetector()
    d.feed(np.zeros(int(1.5 * FS), dtype=np.float32))
    assert not d.ready()


def test_frame_at_2000hz_10db_busy():
    for seed in range(10):
        d = BusyDetector()
        _idle(d, seed=seed + 900)
        d.feed(_with_noise(_frame(2000.0), 10.0, SIGNAL_BW_HZ, seed + 1000))
        assert d.is_busy(), seed