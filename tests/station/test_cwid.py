import numpy as np
import pytest

from hf_dsstv.modem.params import FS
from hf_dsstv.station.cwid import cw_id_audio, cw_id_seconds

# Reference ITU Morse table (independent of the implementation).
REF = {
    "D": "-..", "E": ".", "Z": "--..", "L": ".-..", "O": "---", "G": "--.", "4": "....-",
}


def _units(text):
    """ITU units from the first element's start to the last element's end (R30)."""
    total = 0
    words = text.split(" ")
    for wi, w in enumerate(words):
        if wi:
            total += 7
        for ci, ch in enumerate(w):
            if ci:
                total += 3
            code = REF[ch]
            total += sum(1 if e == "." else 3 for e in code) + (len(code) - 1)
    return total


def test_length_matches_itu_timing():
    x = cw_id_audio("ZL4DOG", 20)
    expected = _units("DE ZL4DOG") * 0.06 * FS
    assert x.dtype == np.float32
    assert abs(x.size - expected) <= 0.01 * expected


def test_spectral_peak_at_tone():
    x = cw_id_audio("ZL4DOG", 20).astype(np.float64)
    spec = np.abs(np.fft.rfft(x, 1 << 17))
    f = np.fft.rfftfreq(1 << 17, 1 / FS)
    assert abs(f[np.argmax(spec)] - 1500.0) <= 10.0


def test_minus_26_db_bandwidth():
    x = cw_id_audio("ZL4DOG", 20).astype(np.float64)
    p = np.abs(np.fft.rfft(x, 1 << 17)) ** 2
    f = np.fft.rfftfreq(1 << 17, 1 / FS)
    above = f[p >= p.max() * 10 ** (-26 / 10)]
    assert above.max() - above.min() <= 500.0


def test_level_and_clean_edges():
    x = cw_id_audio("ZL4DOG", 20, level=0.25)
    assert np.max(np.abs(x)) <= 0.25 + 1e-6
    assert np.max(np.abs(x)) > 0.24
    # starts and ends at (near) zero: shaped edges, no clicks
    assert abs(x[0]) < 0.01 and abs(x[-1]) < 0.01
    # no sample-to-sample jump larger than a 1500 Hz sine at this level allows
    assert np.max(np.abs(np.diff(x))) <= 0.25 * 2 * np.pi * 1500 / FS * 1.01


def test_custom_tone_and_rejects_bad_chars():
    x = cw_id_audio("ZL4DOG/P", 25, tone_hz=1000.0).astype(np.float64)
    spec = np.abs(np.fft.rfft(x, 1 << 17))
    f = np.fft.rfftfreq(1 << 17, 1 / FS)
    assert abs(f[np.argmax(spec)] - 1000.0) <= 10.0
    with pytest.raises(ValueError):
        cw_id_audio("ZL4-DOG")


@pytest.mark.parametrize("kw", [{"level": 0.0}, {"level": 1.5}, {"tone_hz": 200.0}, {"tone_hz": 3500.0}])
def test_rejects_bad_level_and_tone(kw):
    with pytest.raises(ValueError):
        cw_id_audio("ZL4DOG", **kw)


def test_cw_id_seconds_matches_the_audio():
    for call, wpm in (("ZL4DOG", 20), ("ZL4DOG/P", 25), ("ZL2BBB", 15)):
        assert cw_id_seconds(call, wpm) == pytest.approx(cw_id_audio(call, wpm).size / FS,
                                                         abs=1.5 / FS)
    with pytest.raises(ValueError):
        cw_id_seconds("ZL4-DOG", 20)