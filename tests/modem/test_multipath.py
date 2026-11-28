"""Multipath: a frame plus a delayed echo, inside the design's ISI budget.

The guard interval gives 4 ms (32 samples at 8 kHz) of echo delay with no
inter-symbol interference (params.py). These tests check frames decode for
echoes up to that budget, on a clean channel and with noise.
"""
import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.frames import FrameReceiver, build_frame
from hf_dsstv.modem.params import FS, PROFILES
from hf_dsstv.sim.channel import add_awgn


def _payloads(prof, seed):
    rng = np.random.default_rng(seed)
    return [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
            for _ in range(prof.codewords_per_frame)]


def _echo(x, delay_samples, gain):
    """Direct path plus one echo at delay_samples with amplitude gain (a 2-path channel)."""
    y = x.astype(np.float64).copy()
    y[delay_samples:] += gain * x[:-delay_samples]
    return y


def _decode(y):
    x = np.concatenate([np.zeros(4000), y, np.zeros(4000)]).astype(np.float32)
    rx = FrameReceiver(1500.0)
    return rx.feed(x) + rx.flush()


@pytest.mark.parametrize("name", ["ROBUST", "STANDARD", "PSK8", "FAST", "HYPER", "QAM32"])
@pytest.mark.parametrize("delay_ms", [1, 2, 4])
def test_echo_within_guard_decodes_clean(name, delay_ms):
    prof = PROFILES[name]
    pl = _payloads(prof, 21)
    frame = build_frame(prof, FrameClass.DATA, pl, 1500.0).astype(np.float64)
    y = _echo(frame, int(round(delay_ms * FS / 1000)), gain=0.5)
    out = _decode(y)
    assert len(out) == 1 and out[0].profile == prof and out[0].payloads == pl


# PSK8 and QAM32 SNRs (in-frame, dB) come from the dense-layout frame-level results
# (docs/perf/matched_layouts.md, dense 90% point on awgn: PSK8 -1.9, QAM32 6.9; moderate
# fading 2.9 / 12.8). On this static 2-path echo the measured edge (10/10 seeds) is
# PSK8 0 dB and QAM32 9 dB at 2 and 4 ms, so PSK8 at 4 dB and QAM32 at 11 dB leave 2-4 dB.
# QAM32 decodes the 4 ms echo (the guard limit), so no failure case is asserted.
@pytest.mark.parametrize("name, snr_db", [("ROBUST", 15.0), ("PSK8", 4.0), ("FAST", 15.0),
                                          ("HYPER", 25.0), ("QAM32", 11.0)])
@pytest.mark.parametrize("delay_ms", [2, 4])
def test_echo_within_guard_decodes_with_noise(name, snr_db, delay_ms):
    prof = PROFILES[name]
    pl = _payloads(prof, 22)
    frame = build_frame(prof, FrameClass.DATA, pl, 1500.0).astype(np.float64)
    rng = np.random.default_rng(delay_ms)
    # SNR over the frame (HYPER needs more, see the selection threshold), echo at half amplitude
    y = add_awgn(_echo(frame, int(round(delay_ms * FS / 1000)), gain=0.5), snr_db, rng)
    out = _decode(y)
    assert len(out) == 1 and out[0].payloads == pl

