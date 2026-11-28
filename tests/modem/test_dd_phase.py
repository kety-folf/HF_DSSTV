"""Decision-directed common-phase correction (ofdm_rx.DD_PHASE, stage 3 Task 4b step 3).

The per-symbol phase error test injects +/-0.1 rad (alternating, constant over
each data symbol, pilots untouched) into the baseband the demodulator sees.
On QAM32 this does not make the frame fail with DD_PHASE off (it still decodes
down to about 8 dB SNR, same as with the correction on), so the test checks
that both decode and that DD_PHASE removes the per-symbol phase from the
cells, rather than "decodes on, fails off".
"""
import numpy as np
import pytest

import hf_dsstv.modem.frames as frames
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import ofdm_rx
from hf_dsstv.modem.frames import FrameReceiver, build_frame, frame_coded_bits
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import FRAME_SYMBOLS, NCARRIERS, NCP, NSYM, PROFILES, symbol_layout

NAMES = ["ROBUST", "STANDARD", "PSK8", "FAST", "HYPER", "QAM32"]
DATA = [i for i, t in enumerate(symbol_layout()) if t == "data"]


def _frame(prof, seed):
    rng = np.random.default_rng(seed)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    x = np.concatenate([np.zeros(4000), build_frame(prof, FrameClass.DATA, pl), np.zeros(4000)])
    x = x + np.random.default_rng(seed + 1).standard_normal(len(x)) * 1e-4
    return pl, x.astype(np.float32)


def _rx(x):
    rx = FrameReceiver(1500.0)
    return rx.feed(x) + rx.flush()


def test_switch_defaults_off():
    assert ofdm_rx.DD_PHASE is False


@pytest.mark.parametrize("name", NAMES)
def test_clean_channel_dd_on(monkeypatch, name):
    monkeypatch.setattr(ofdm_rx, "DD_PHASE", True)
    prof = PROFILES[name]
    pl, x = _frame(prof, 71)
    out = _rx(x)
    assert len(out) == 1 and out[0].payloads == pl


@pytest.mark.parametrize("on", [False, True])
def test_per_symbol_phase_error(monkeypatch, on):
    prof = PROFILES["QAM32"]
    pl, x = _frame(prof, 81)
    sym_ph = np.zeros(FRAME_SYMBOLS)
    sym_ph[DATA] = 0.1 * np.where(np.arange(len(DATA)) % 2, 1.0, -1.0)
    orig = ofdm_rx.demodulate

    def rotated(r, centre, p, *a):
        k = np.clip(np.floor((np.arange(len(r)) - centre + NCP / 2) / NSYM),
                    0, FRAME_SYMBOLS - 1).astype(int)
        return orig(r * np.exp(1j * sym_ph[k]), centre, p, *a)

    monkeypatch.setattr(frames, "demodulate", rotated)
    monkeypatch.setattr(ofdm_rx, "DD_PHASE", on)
    out = _rx(x)
    assert len(out) == 1 and out[0].payloads == pl
    ref = map_bits(frame_coded_bits(prof, pl), prof.bits_per_cell).reshape(len(DATA), NCARRIERS)
    err = np.abs(np.angle(np.sum(out[0].cells.reshape(ref.shape) * np.conj(ref), axis=1)))
    if on:
        assert err.max() < 0.02
    else:
        assert err.min() > 0.08


def test_dd_phase_estimate_and_gate():
    """A rotated clean QAM32 symbol is estimated; cells near a boundary are not used."""
    prof = PROFILES["QAM32"]
    rng = np.random.default_rng(3)
    ref = map_bits(rng.integers(0, 2, 5 * NCARRIERS * 3), prof.bits_per_cell).reshape(3, NCARRIERS)
    th = np.array([0.08, -0.05, 0.0])
    eq = ref * np.exp(1j * th)[:, None]
    var = np.full(eq.shape, 1e-3)
    assert np.allclose(ofdm_rx._dd_phase(eq, var, prof.bits_per_cell), th, atol=1e-9)
    # every cell exactly on a decision boundary: nothing reliable, no correction
    mid = np.full((1, NCARRIERS), (2 + 1j) / np.sqrt(20))  # between (1, 1) and (3, 1)
    assert ofdm_rx._dd_phase(mid, np.full(mid.shape, 1e-3), prof.bits_per_cell)[0] == 0.0
