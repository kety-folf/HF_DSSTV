"""Pilot layouts (docs/perf/pilot_density.md, docs/perf/dense_default.md).

The dense layout (pilot every 3rd symbol, 68 symbols) is the protocol default
for every profile. The former layout (every 5th symbol, 58 symbols) stays
reachable through params.with_pilot_spacing(p, 5) / FrameReceiver(pilot_spacing=5)
for experiments and comparisons, and must still build exactly the frames it
built when it was the on-air layout.
"""
import hashlib

import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import params
from hf_dsstv.modem.frames import FrameReceiver, build_frame, frame_seconds
from hf_dsstv.modem.params import PROFILES, with_pilot_spacing
from hf_dsstv.sim.channel import simulate

NAMES = list(PROFILES)

# sha256 of build_frame(with_pilot_spacing(profile, 5), DATA, payloads from
# default_rng(42)) float32 bytes, captured before the pilot-spacing switch was
# added, when spacing 5 was the on-air layout (unchanged since).
_GOLDEN_SPARSE = {
    "ROBUST": "69047b999a2987c2c953fa64ac322362097518d0e52f333ed4ddf69b5be06f78",
    "STANDARD": "36f2b178898e7e7f52eb7475827d660e8137eeea01afd1b0c9eed2a9a19a6073",
    "FAST": "64532c062297ed8eb245400e553d82e9cf14e76ecfe24eba8bc23598f1307e3d",
    "HYPER": "1501342acbb85a8ce85acbbe2dc0bf71df4c950a2fc1365113b7c2da27195520",
    "PSK8": "8663a3a83c4ab1f5be43d38045e04c9de6f8a9b1430acd75c63a82f841cc7acc",
    "QAM32": "f56bb3de935ef2f2ba00f9d715b2f87e87b93dfca4b208cf44150d4f2fe33d0c",
}
# Same for the default (dense) layout, captured when it became the default
# (identical to the frames the with_pilot_spacing(p, 3) experiment built).
_GOLDEN_DENSE = {
    "ROBUST": "e8171b6d9e4ac7db36a25f508a07d1290fbc29780ef87c918899b6e88b414f14",
    "STANDARD": "33e948f0afdb65e0404be71a7ddc17febd1187718338230de6513529f2b129df",
    "FAST": "c65c98a4dc1d7ff8a337e45a802854ef792a29f34a260ee172be6512fc486750",
    "HYPER": "438b0b8344286e9ba3fdd89dff08a4246af6463d35129fa8f25406619e19fcf0",
    "PSK8": "f6f9a7d2f50341882a28cd8c576583d520145cfa8d84487477dd1525ea8f8386",
    "QAM32": "b941269ba0e5211942a76d57b22d12917fbb65df9de066f03c170419e3bab5b4",
}


def _payloads(prof, seed):
    rng = np.random.default_rng(seed)
    return [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
            for _ in range(prof.codewords_per_frame)]


def test_default_layout_is_dense():
    lay = params.symbol_layout()
    assert lay == params.symbol_layout(3)
    assert len(lay) == params.frame_symbols() == params.FRAME_SYMBOLS == 68
    assert params.frame_samples() == params.FRAME_SAMPLES == 68 * 424 + 72 == 28904
    assert params.PILOT_SPACING == params.DENSE_PILOT_SPACING == 3
    assert lay.count("data") == 42 and lay.count("header") == 2 and lay.count("pilot") == 22
    pilots = [i for i, k in enumerate(lay) if k == "pilot"]
    assert pilots == list(range(4, 68, 3)) and lay[-1] == "pilot"
    assert all(p.pilot_spacing == 3 for p in PROFILES.values())
    assert all(p.pilot_spacing == 3 for p in params.PROFILE_BY_ID.values())


def test_sparse_layout_unchanged():
    lay = ["preamble_sc", "preamble_ref", "header", "header"]
    for _ in range(10):
        lay += ["pilot"] + ["data"] * 4
    lay += ["pilot", "data", "data", "pilot"]
    assert params.symbol_layout(5) == lay
    assert params.SPARSE_PILOT_SPACING == 5
    assert params.frame_symbols(5) == 58
    assert params.frame_samples(5) == 24664
    assert lay[:5] == params.symbol_layout()[:5]


@pytest.mark.parametrize("name", NAMES)
def test_default_frame_hash(name):
    prof = PROFILES[name]
    x = build_frame(prof, FrameClass.DATA, _payloads(prof, 42))
    assert len(x) == 28904
    assert hashlib.sha256(x.tobytes()).hexdigest() == _GOLDEN_DENSE[name]


@pytest.mark.parametrize("name", NAMES)
def test_sparse_frame_hash_unchanged(name):
    prof = with_pilot_spacing(PROFILES[name], 5)
    x = build_frame(prof, FrameClass.DATA, _payloads(prof, 42))
    assert len(x) == 24664
    assert hashlib.sha256(x.tobytes()).hexdigest() == _GOLDEN_SPARSE[name]


def test_with_pilot_spacing():
    d = with_pilot_spacing(PROFILES["HYPER"], 5)
    assert d.pilot_spacing == 5 and d.id == 3 and d.codewords_per_frame == 4
    assert PROFILES["HYPER"].pilot_spacing == 3  # original untouched
    assert with_pilot_spacing(PROFILES["HYPER"], 3) == PROFILES["HYPER"]
    with pytest.raises(ValueError):
        with_pilot_spacing(PROFILES["HYPER"], 4)
    with pytest.raises(ValueError):
        params.symbol_layout(4)


@pytest.mark.parametrize("spacing", [3, 5])
@pytest.mark.parametrize("name", NAMES)
def test_round_trip_clean(name, spacing):
    prof = with_pilot_spacing(PROFILES[name], spacing)
    pls = [_payloads(prof, 10 + k) for k in range(2)]
    frames = [build_frame(prof, FrameClass.DATA, pl) for pl in pls]
    assert all(len(f) == params.frame_samples(spacing) for f in frames)
    assert frame_seconds(prof) == pytest.approx(params.frame_samples(spacing) / params.FS)
    z = np.zeros(3000, np.float32)
    x = np.concatenate([z, *frames, z])
    rx = FrameReceiver(1500.0, pilot_spacing=spacing)
    out = rx.feed(simulate(x, 30.0, seed=1)) + rx.flush()
    assert [f.payloads for f in out] == pls
    assert all(f.profile == prof for f in out)
    assert [f.start_sample for f in out] == pytest.approx(
        [3000, 3000 + params.frame_samples(spacing)], abs=2)


@pytest.mark.parametrize("tx, rx", [(5, 3), (3, 5)])
def test_receiver_ignores_other_layout(tx, rx):
    prof = with_pilot_spacing(PROFILES["FAST"], tx)
    z = np.zeros(3000, np.float32)
    x = np.concatenate([z, build_frame(prof, FrameClass.DATA, _payloads(prof, 3)), z])
    r = FrameReceiver(1500.0, pilot_spacing=rx)
    assert r.feed(simulate(x, 30.0, seed=2)) + r.flush() == []


def test_default_receiver_ignores_sparse_frames():
    """A station (default FrameReceiver) does not decode former-layout frames."""
    prof = with_pilot_spacing(PROFILES["ROBUST"], 5)
    z = np.zeros(3000, np.float32)
    x = np.concatenate([z, build_frame(prof, FrameClass.DATA, _payloads(prof, 4)), z])
    r = FrameReceiver(1500.0)
    assert r.pilot_spacing == 3
    assert r.feed(simulate(x, 30.0, seed=3)) + r.flush() == []
