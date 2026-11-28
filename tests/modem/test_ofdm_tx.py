import numpy as np
import pytest
import scipy.signal

from hf_dsstv.link.frame_header import FrameClass, encode_header
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.ofdm_tx import modulate_frame, symbol_cells, transmitted_cells
from hf_dsstv.modem.params import (
    CARRIER_GAINS, FFT_WINDOW_OFFSET, FRAME_SAMPLES, FRAME_SYMBOLS, NCARRIERS, NCP,
    NFFT, NSYM, PILOT_SEQ, PROFILES, RAMP, REF_SEQ, SC_SEQ, carrier_bins, symbol_layout,
)


def _demod(x, center_hz=1500.0):
    """Ideal-timing FFT of each block at offset NCP -> (68, 16) carrier values."""
    bins = carrier_bins(center_hz)
    x = np.asarray(x, dtype=np.float64)
    out = np.empty((FRAME_SYMBOLS, NCARRIERS), dtype=np.complex128)
    for k in range(FRAME_SYMBOLS):
        st = k * NSYM + FFT_WINDOW_OFFSET
        out[k] = np.fft.fft(x[st:st + NFFT])[bins]
    return out


def test_frame_length_and_level():
    prof = PROFILES["STANDARD"]; bits = np.zeros(1344, np.uint8)
    x = modulate_frame(prof, FrameClass.DATA, bits)
    assert x.dtype == np.float32 and len(x) == FRAME_SAMPLES == 68 * 424 + 72
    assert abs(np.sqrt(np.mean(x ** 2)) - 0.16) < 1e-4  # -16 dBFS RMS
    assert abs(np.sqrt(np.mean(x[100:-100] ** 2)) - 0.16) < 0.016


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
    assert cells.shape == (68, 16) and np.iscomplexobj(cells)
    lay = symbol_layout()
    hdr = encode_header(prof.id, FrameClass.DATA)
    for i, kind in enumerate(lay):
        if kind == "pilot":
            assert np.allclose(cells[i], PILOT_SEQ)
        elif kind == "preamble_ref":
            assert np.allclose(cells[i], REF_SEQ)
    assert np.allclose(cells[2], hdr[:16]) and np.allclose(cells[3], hdr[16:])
    data_rows = [i for i, k in enumerate(lay) if k == "data"]
    assert np.allclose(cells[data_rows].reshape(-1), map_bits(bits, 2))
    # SC symbol: SC_SEQ on even absolute bins only
    bins = carrier_bins(1500.0)
    even = bins % 2 == 0
    assert np.allclose(cells[0][even], SC_SEQ) and np.allclose(cells[0][~even], 0)


def test_transmitted_rows_carry_gains():
    # Every symbol type (SC, ref, header, pilot, data) goes out as cells * CARRIER_GAINS
    # times one common real scale factor.
    prof = PROFILES["FAST"]
    bits = np.random.default_rng(2).integers(0, 2, 1344, dtype=np.uint8)
    cells = symbol_cells(prof, FrameClass.HEADER, bits)
    ref = transmitted_cells(prof, FrameClass.HEADER, bits)
    assert np.allclose(ref, cells * CARRIER_GAINS)
    y = _demod(modulate_frame(prof, FrameClass.HEADER, bits))
    scale = np.vdot(ref, y).real / np.vdot(ref, ref).real
    assert scale > 0
    assert np.max(np.abs(y - scale * ref)) < 1e-4 * scale
    # outer carriers really are 6 dB down on the pilot rows
    lay = symbol_layout()
    pil = y[[i for i, k in enumerate(lay) if k == "pilot"]] / PILOT_SEQ
    assert np.allclose(20 * np.log10(np.abs(pil[:, 0]) / np.abs(pil[:, 1])), -6.0, atol=0.01)


def test_sc_symbol_repeats_with_period_160():
    prof = PROFILES["STANDARD"]
    x = modulate_frame(prof, FrameClass.DATA, np.zeros(1344, np.uint8))
    sc = x[NCP:NSYM]  # useful part of block 0, untouched by any taper
    assert len(sc) == NFFT
    half = NFFT // 2
    assert np.max(np.abs(sc[:half] - sc[half:])) < 1e-4 * np.max(np.abs(sc))
    # the untapered part of the guard continues the same period
    blk = x[RAMP:NSYM]
    assert np.max(np.abs(blk[:-half] - blk[half:])) < 1e-4 * np.max(np.abs(sc))


@pytest.mark.parametrize("center_hz", [1500.0, 1000.0])
def test_no_self_interference(center_hz):
    # Ideal timing, no channel: FFT window at offset NCP in each block must see
    # the transmitted cells with nothing but float32 rounding error.
    prof = PROFILES["STANDARD"]
    bits = np.random.default_rng(3).integers(0, 2, 1344, dtype=np.uint8)
    ref = transmitted_cells(prof, FrameClass.DATA, bits, center_hz)
    y = _demod(modulate_frame(prof, FrameClass.DATA, bits, center_hz), center_hz)
    rows = [i for i, k in enumerate(symbol_layout()) if k == "data"]
    X, Y = ref[rows], y[rows]
    h = np.sum(Y * np.conj(X), 0) / np.sum(np.abs(X) ** 2, 0)  # per-carrier LS gain
    err = Y - h * X
    mer = 10 * np.log10(np.sum(np.abs(h * X) ** 2) / np.sum(np.abs(err) ** 2))
    print("clean MER dB", mer)
    assert mer >= 40


def _useful_papr(cells, center_hz=1500.0):
    """Peak/RMS of the real useful part of each row of transmitted cells (n, 16)."""
    bins = carrier_bins(center_hz)
    spec = np.zeros((len(cells), NFFT), dtype=np.complex128)
    spec[:, bins] = cells
    spec[:, NFFT - bins] = np.conj(cells)
    u = np.fft.ifft(spec, axis=1).real
    return np.abs(u).max(1) / np.sqrt(np.mean(u ** 2, 1))


@pytest.mark.parametrize("center_hz", [1000.0, 1500.0, 2000.0])
def test_header_symbols_low_papr(center_hz):
    # Every header (all 9 defined profile/class combos, both symbols) stays
    # below 3x RMS thanks to HEADER_SCRAMBLE (unscrambled row 0 is ~5.6x).
    rows = []
    for prof in PROFILES.values():
        for fc in FrameClass:
            bits = np.zeros(prof.codewords_per_frame * 672, np.uint8)
            rows.append(transmitted_cells(prof, fc, bits, center_hz)[2:4])
    papr = _useful_papr(np.concatenate(rows), center_hz)
    print("worst header PAPR", papr.max())
    assert papr.max() <= 3.0


@pytest.mark.parametrize("center_hz", [1000.0, 1500.0, 2000.0])
def test_all_header_rows_low_papr(center_hz):
    # All 18 headers the 5-bit code can carry (profile ids 0-5 x 3 classes),
    # both symbols, with CARRIER_GAINS, stay below 3x RMS.
    sym = np.array([encode_header(pid, fc) for pid in range(6) for fc in FrameClass])
    cells = sym.reshape(-1, 16) * CARRIER_GAINS
    papr = _useful_papr(cells, center_hz)
    print("worst 18-row header PAPR", papr.max())
    assert papr.max() <= 3.0


def test_peak_headroom_random_frames():
    # The fixed rows (header/pilot/ref/SC) are <= 2.9x RMS, but random data
    # symbols occasionally reach ~5.8x RMS: over 300 frames ROBUST peaks reached
    # 1.17 at the old RMS 0.2, i.e. ~0.94 at the current OUT_RMS 0.16. Structured
    # payloads are whitened by frames.build_frame; the real-frame peak check is
    # tests/modem/test_frames.py::test_peak_level_real_frames.
    rng = np.random.default_rng(11)
    worst = 0.0
    for prof in PROFILES.values():
        for fc in FrameClass:
            for _ in range(30):
                bits = rng.integers(0, 2, prof.codewords_per_frame * 672, dtype=np.uint8)
                worst = max(worst, float(np.max(np.abs(modulate_frame(prof, fc, bits)))))
    print("worst peak", worst)
    assert worst <= 0.98


def test_center_out_of_range_raises():
    with pytest.raises(ValueError):
        modulate_frame(PROFILES["STANDARD"], FrameClass.DATA, np.zeros(1344, np.uint8), 100.0)
