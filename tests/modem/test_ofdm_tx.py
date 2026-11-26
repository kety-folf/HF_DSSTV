import numpy as np
import pytest
import scipy.signal

from hf_dsstv.link.frame_header import FrameClass, encode_header
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.ofdm_tx import RAMP, modulate_frame, symbol_cells
from hf_dsstv.modem.params import (
    NCP, NFFT, NSYM, PILOT_SEQ, PROFILES, REF_SEQ, SC_SEQ, carrier_bins, symbol_layout,
)


def test_frame_length_and_level():
    prof = PROFILES["STANDARD"]; bits = np.zeros(1344, np.uint8)
    x = modulate_frame(prof, FrameClass.DATA, bits)
    assert x.dtype == np.float32 and len(x) == 61 * 304 + 2 * RAMP
    assert abs(np.sqrt(np.mean(x[100:-100] ** 2)) - 0.25) < 0.02


def test_occupied_bandwidth_under_500hz():
    rng = np.random.default_rng(6); prof = PROFILES["STANDARD"]
    x = np.concatenate([modulate_frame(prof, FrameClass.DATA, rng.integers(0, 2, 1344, dtype=np.uint8)) for _ in range(4)])
    f, pxx = scipy.signal.welch(x, fs=8000, nperseg=4096)
    above = f[pxx >= pxx.max() * 10 ** (-26 / 10)]
    print("bw", above.min(), above.max(), above.max() - above.min(), "RAMP", RAMP)
    assert above.max() - above.min() <= 500
    assert 1200 < above.min() and above.max() < 1800


def test_wrong_bit_count_raises():
    with pytest.raises(ValueError):
        modulate_frame(PROFILES["STANDARD"], FrameClass.DATA, np.zeros(672, np.uint8))


def test_symbol_cells_structure():
    prof = PROFILES["STANDARD"]
    rng = np.random.default_rng(1)
    bits = rng.integers(0, 2, 1344, dtype=np.uint8)
    cells = symbol_cells(prof, FrameClass.DATA, bits, 1500.0)
    assert cells.shape == (61, 14) and np.iscomplexobj(cells)
    lay = symbol_layout()
    hdr = encode_header(prof.id, FrameClass.DATA)
    for i, kind in enumerate(lay):
        if kind == "pilot":
            assert np.allclose(cells[i], PILOT_SEQ)
        elif kind == "preamble_ref":
            assert np.allclose(cells[i], REF_SEQ)
    assert np.allclose(cells[2], hdr[:14]) and np.allclose(cells[3], hdr[14:])
    data_rows = [i for i, k in enumerate(lay) if k == "data"]
    assert np.allclose(cells[data_rows].reshape(-1), map_bits(bits, 2))
    # SC symbol: SC_SEQ on even absolute bins only
    bins = carrier_bins(1500.0)
    even = bins % 2 == 0
    assert np.allclose(cells[0][even], SC_SEQ) and np.allclose(cells[0][~even], 0)


def test_sc_symbol_repeats_with_period_128():
    prof = PROFILES["STANDARD"]
    x = modulate_frame(prof, FrameClass.DATA, np.zeros(1344, np.uint8))
    sc = x[RAMP + NCP: RAMP + NSYM]
    assert len(sc) == NFFT
    # The last RAMP useful samples are crossfaded with the next symbol, so
    # compare only the untouched part: pairs (n, n+128) with n+128 < 256-RAMP.
    n = max(0, NFFT - RAMP - 128)
    assert n >= 32
    a, b = sc[:n], sc[128:128 + n]
    assert np.max(np.abs(a - b)) < 1e-4 * np.max(np.abs(sc))
