import random

import numpy as np

from hf_dsstv.rig.vox import VoxRig
from hf_dsstv.station.config import StationConfig
from hf_dsstv.station.engine import Blocked, Station
from hf_dsstv.station.ports import ManualClock, MemoryAudio
from hf_dsstv.station.segments import SegmentTable
from PIL import Image


def _picture(tmp_path):
    p = tmp_path / "p.png"
    Image.new("RGB", (64, 48), (30, 90, 160)).save(p)
    return str(p)


def _station(tmp_path):
    clock = ManualClock()
    audio = MemoryAudio(clock)
    cfg = StationConfig(callsign="ZL1AAA", rx_dir=str(tmp_path / "rx"))
    # an empty segment table: every frequency is outside a known digital segment
    st = Station(cfg, audio, VoxRig(), clock, SegmentTable([], "t", verified=False),
                 rng=random.Random(1))
    return st, clock


def test_ignore_bandplan_lets_broadcast_start(tmp_path):
    from hf_dsstv.picture.compress import SizePreset
    st, clock = _station(tmp_path)
    st.set_ignore_bandplan(True)
    st.send_broadcast(_picture(tmp_path), SizePreset.SMALL, 60)
    for _ in range(3):
        clock.advance(0.1)
        st.poll()
    events = st.events()
    assert not any(isinstance(e, Blocked) and "segment" in e.reason.lower() for e in events)
    assert st.session is not None


def test_busy_anyway_is_one_over_only(tmp_path):
    st, _ = _station(tmp_path)
    st.send_busy_anyway_once()
    assert st._busy_skip_once is True
