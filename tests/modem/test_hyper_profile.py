import numpy as np
import pytest

import hf_dsstv.link.frame_header as fh
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.frames import FrameReceiver, build_frame
from hf_dsstv.modem.mapping import demap_llr, map_bits
from hf_dsstv.modem.params import PROFILE_BY_ID, PROFILES


def test_16qam_points_have_unit_mean_power():
    bits = np.array([[(i >> k) & 1 for k in (3, 2, 1, 0)] for i in range(16)], dtype=np.uint8).reshape(-1)
    pts = map_bits(bits, 4)
    assert len(pts) == 16
    assert np.isclose(np.mean(np.abs(pts) ** 2), 1.0)
    assert len(set(np.round(pts, 9))) == 16  # all 16 labels distinct


def test_16qam_clean_llr_signs_recover_bits():
    rng = np.random.default_rng(3)
    bits = rng.integers(0, 2, 4 * 200, dtype=np.uint8)
    llr = demap_llr(map_bits(bits, 4), 1e-4, 4)
    assert np.array_equal((llr < 0).astype(np.uint8), bits)


def test_hyper_profile_numbers():
    p = PROFILES["HYPER"]
    assert p.id == 3 and p.bits_per_cell == 4 and p.codewords_per_frame == 4
    assert PROFILE_BY_ID[3] is p
    assert p.info_bits_per_frame == 4 * 504
    # Faster than FAST by the expected factor on the same frame.
    assert p.info_bits_per_frame == 2 * PROFILES["FAST"].info_bits_per_frame


@pytest.mark.parametrize("cls", [FrameClass.DATA, FrameClass.CONTROL, FrameClass.HEADER])
def test_header_round_trip_for_profile_3(cls):
    soft = fh.encode_header(3, cls).astype(float)
    got = fh.decode_header(soft)
    assert got is not None
    assert got[0] == 3 and got[1] == cls


def test_hyper_threshold_selection():
    # Stage 3 Task 5 (dense layout, docs/perf/thresholds.md): HYPER decodes >= 97 %
    # from a receiver report of 12 dB on awgn/good/moderate; + 3 dB margin = 15 dB.
    # (Was 23 dB = FAST 14 + 6 dB AWGN gap + 3, on the old 58-symbol layout.)
    from hf_dsstv.session.profile_select import DEFAULT_THRESHOLDS, choose_profile
    assert DEFAULT_THRESHOLDS["HYPER"] == 15.0
    assert choose_profile(25.0, max_profile_id=3).name == "HYPER"
    assert choose_profile(12.0, max_profile_id=3).name == "FAST"
    assert choose_profile(30.0, max_profile_id=2).name == "FAST"  # ARQ cap unchanged until Task 4


def test_clean_hyper_frame_loopback():
    prof = PROFILES["HYPER"]
    rng = np.random.default_rng(11)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    x = np.concatenate([np.zeros(4000, np.float32), build_frame(prof, FrameClass.DATA, pl),
                        np.zeros(4000, np.float32)])
    rx = FrameReceiver(1500.0)
    out = rx.feed(x) + rx.flush()
    assert len(out) == 1
    assert out[0].profile == prof
    assert out[0].payloads == pl
