"""Residual common-phase tracking (ofdm_rx.PHASE_TRACKING, stage 3 Task 4b step 2).

Note: a frame with a plain linear phase ramp across all symbols is a carrier
offset, which the residual-offset step removes with tracking off as well, so it
cannot separate the two paths. The ramp test therefore uses a phase that ramps
up between one pair of pilots and back down between the next (linear within
each pilot interval, zero net offset), injected into the baseband the
demodulator sees (the detector's pilot-comb metric rejects such frames before
demodulation). With steps the noise estimate still accepts (1 rad per pilot
interval) both paths decode; tracking removes the residual common phase the
complex interpolation of the channel estimate leaves between pilots.
"""
import numpy as np
import pytest

import hf_dsstv.modem.frames as frames
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import ofdm_rx
from hf_dsstv.modem.frames import FrameReceiver, build_frame, frame_coded_bits
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import (
    NCARRIERS, NCP, NSYM, PROFILES, symbol_layout, with_pilot_spacing,
)

NAMES = ["ROBUST", "STANDARD", "PSK8", "FAST", "HYPER", "QAM32"]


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


# Smallest residual expected with tracking off, per layout. The complex linear
# interpolation between two pilots 1 rad apart has the phase of the chord, which
# lags the injected linear phase by up to ~0.0166 rad at weight 1/5 (spacing 5,
# measured 0.025) and ~0.0136 rad at weight 1/3 (spacing 3, measured 0.016):
# denser pilots leave less to track.
_OFF_MIN = {5: 0.02, 3: 0.012}


@pytest.mark.parametrize("spacing", [3, 5])
@pytest.mark.parametrize("on", [False, True])
def test_phase_ramp_between_pilots(monkeypatch, on, spacing):
    prof = with_pilot_spacing(PROFILES["PSK8"], spacing)
    lay = symbol_layout(spacing)
    pilots = [i for i, t in enumerate(lay) if t == "pilot"]
    data = [i for i, t in enumerate(lay) if t == "data"]
    pl, x = _frame(prof, 31)
    orig = ofdm_rx.demodulate

    def ramped(r, centre, p, *a):
        k = np.clip(np.floor((np.arange(len(r)) - centre + NCP / 2) / NSYM), 0, len(lay) - 1)
        th = np.interp(k, pilots, 1.0 * (np.arange(len(pilots)) % 2))
        return orig(r * np.exp(1j * th), centre, p, *a)

    monkeypatch.setattr(frames, "demodulate", ramped)
    monkeypatch.setattr(ofdm_rx, "PHASE_TRACKING", on)
    rx = FrameReceiver(1500.0, pilot_spacing=spacing)
    out = rx.feed(x) + rx.flush()
    assert len(out) == 1 and out[0].payloads == pl
    ref = map_bits(frame_coded_bits(prof, pl), prof.bits_per_cell).reshape(len(data), NCARRIERS)
    err = np.abs(np.angle(np.sum(out[0].cells.reshape(ref.shape) * np.conj(ref), axis=1)))
    if on:
        assert err.max() < 0.01
    else:
        assert err.max() > _OFF_MIN[spacing]


def test_no_correction_without_phase_error(monkeypatch):
    """On a clean frame the correction is ~0 on every symbol."""
    prof = PROFILES["STANDARD"]
    _, x = _frame(prof, 41)
    got = {}
    orig = ofdm_rx._cpe_correction

    def spy(cells, h):
        got["phi"] = orig(cells, h)
        return got["phi"]

    monkeypatch.setattr(ofdm_rx, "_cpe_correction", spy)
    monkeypatch.setattr(ofdm_rx, "PHASE_TRACKING", True)
    assert len(_rx(x)) == 1
    assert np.max(np.abs(got["phi"])) < 0.01


@pytest.mark.parametrize("name", NAMES)
def test_clean_channel_tracking_on(monkeypatch, name):
    monkeypatch.setattr(ofdm_rx, "PHASE_TRACKING", True)
    prof = PROFILES[name]
    pl, x = _frame(prof, 51)
    out = _rx(x)
    assert len(out) == 1 and out[0].payloads == pl
