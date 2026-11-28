"""Regression fixture for a decoder weakness seen in the loopback.

tests/fixtures/disconnect_over_cw_tail_8k.wav is a real over from the loopback
(caller's final Disconnect, ROBUST control frame, followed by its CW ID at about
2.5x the frame level). The frame at the start decodes when the file is cut
after 5 s, but not with the whole file. Expected to fail until the receiver
copes with the CW tail; then remove the xfail.

Mechanism (traced with a FrameReceiver instrument):
- Detection of the frame's first crossing still works at full tail level.
- The peak refinement in FrameReceiver._detect takes the max of the raw |Q| on the
  comb grid over REFINE_SPAN. Raw |Q| scales with signal power, so the louder CW
  wins: at gain 1.0 the refined start is 22758 (inside the tone), at gain 0.7 it is
  the frame at about 8095. The frame is then tried at the wrong place and lost.
- The raw |Q| choice is deliberate (see the comment in frames.py): normalised
  metrics make aliases next to silence look as strong as the true position. A fix
  must keep both, e.g. normalised peak selection restricted to positions whose
  normalised metric is high. Core decoder change: needs the full modem suite.
"""
from pathlib import Path

import numpy as np
import pytest
import soundfile as sf

from hf_dsstv.modem.frames import FrameReceiver
from hf_dsstv.modem.params import PROFILES, with_pilot_spacing

_DIR = Path(__file__).resolve().parent.parent / "fixtures"
# Recorded with the former 58-symbol layout (pilot spacing 5), decoded with a
# spacing-5 receiver. The same over regenerated with the default dense layout
# (loopback seed 1, 20 dB, cw_id=True, caller's final Disconnect over, 8 kHz
# PCM_16) is the _dense fixture, decoded with the default receiver.
FIXTURES = {5: _DIR / "disconnect_over_cw_tail_8k.wav",
            3: _DIR / "disconnect_over_cw_tail_dense_8k.wav"}


def _decode(x, spacing):
    rx = FrameReceiver(1500.0) if spacing == 3 else FrameReceiver(1500.0, pilot_spacing=spacing)
    return rx.feed(np.concatenate([np.zeros(4000), x, np.zeros(4000)]).astype(np.float32)) + rx.flush()


@pytest.mark.parametrize("spacing", [3, 5])
def test_fixture_frame_decodes_when_cw_tail_is_cut(spacing):
    x, fs = sf.read(str(FIXTURES[spacing]))
    assert fs == 8000
    out = _decode(np.asarray(x[: int(5.0 * fs)], dtype=np.float64), spacing)
    assert any(f.profile == with_pilot_spacing(PROFILES["ROBUST"], spacing) for f in out)


@pytest.mark.parametrize("spacing", [3, 5])
def test_fixture_frame_decodes_with_full_cw_tail(spacing):
    x, fs = sf.read(str(FIXTURES[spacing]))
    out = _decode(np.asarray(x, dtype=np.float64), spacing)
    assert any(f.profile == with_pilot_spacing(PROFILES["ROBUST"], spacing) for f in out)
