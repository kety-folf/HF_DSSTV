"""Regression fixture for a decoder weakness seen in the loopback.

tests/fixtures/disconnect_over_cw_tail_8k.wav is a real over from the loopback
(caller's final Disconnect, ROBUST control frame, followed by its CW ID at about
2.5x the frame level). The frame at the start decodes when the file is cut
after 5 s, but not with the whole file. Expected to fail until the receiver
copes with the CW tail; then remove the xfail.

Measured (not yet explained):
- The tail onset is at about 4.5 s; zeroing the tail from 4.0 s decodes the frame.
- Scaling only the tail: gain 1.0 fails; gains 0.7, 0.5, 0.3, 0.15 decode.
- A synthetic keyed CW tail at the same level decodes, so the fixture's audio
  differs from the synthetic tone in a way not yet identified.
"""
from pathlib import Path

import numpy as np
import pytest
import soundfile as sf

from hf_dsstv.modem.frames import FrameReceiver
from hf_dsstv.modem.params import PROFILES

FIXTURE = Path(__file__).resolve().parent.parent / "fixtures" / "disconnect_over_cw_tail_8k.wav"


def _decode(x):
    rx = FrameReceiver(1500.0)
    return rx.feed(np.concatenate([np.zeros(4000), x, np.zeros(4000)]).astype(np.float32)) + rx.flush()


def test_fixture_frame_decodes_when_cw_tail_is_cut():
    x, fs = sf.read(str(FIXTURE))
    assert fs == 8000
    out = _decode(np.asarray(x[: int(5.0 * fs)], dtype=np.float64))
    assert any(f.profile == PROFILES["ROBUST"] for f in out)


@pytest.mark.xfail(strict=False, reason="the CW tail after the frame stops the frame decoding")
def test_fixture_frame_decodes_with_full_cw_tail():
    x, fs = sf.read(str(FIXTURE))
    out = _decode(np.asarray(x, dtype=np.float64))
    assert any(f.profile == PROFILES["ROBUST"] for f in out)
