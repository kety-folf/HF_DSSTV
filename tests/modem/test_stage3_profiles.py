import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.frames import WHITENING_PRBS, FrameReceiver, build_frame, whitening_prbs
from hf_dsstv.modem.params import LDPC_N, PROFILE_BY_ID, PROFILES
from hf_dsstv.picture.fountain import symbol_size

# name, id, bits/cell, rate, codewords, info bytes/frame, symbol size (plan table)
TABLE = [
    ("PSK8", 4, 3, "1/2", 3, 126, 32),
    ("QAM32", 5, 5, "3/4", 5, 315, 48),
]


@pytest.mark.parametrize("name, pid, bpc, rate, cw, nbytes, sym", TABLE)
def test_profile_table(name, pid, bpc, rate, cw, nbytes, sym):
    p = PROFILES[name]
    assert PROFILE_BY_ID[pid] is p
    assert (p.id, p.bits_per_cell, p.ldpc_rate, p.codewords_per_frame) == (pid, bpc, rate, cw)
    assert p.info_bytes_per_codeword * cw == nbytes
    assert symbol_size(p) == sym
    assert cw * LDPC_N == 672 * bpc  # fills the 672 data cells exactly


def test_whitening_covers_largest_frame_and_old_prefix_unchanged():
    assert len(WHITENING_PRBS) >= 5 * LDPC_N
    assert np.array_equal(WHITENING_PRBS[: 4 * LDPC_N], whitening_prbs(4 * LDPC_N))


@pytest.mark.parametrize("name", ["PSK8", "QAM32"])
def test_clean_loopback(name):
    prof = PROFILES[name]
    rng = np.random.default_rng(21)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    x = np.concatenate([np.zeros(4000, np.float32), build_frame(prof, FrameClass.DATA, pl),
                        np.zeros(4000, np.float32)])
    rx = FrameReceiver(1500.0)
    out = rx.feed(x) + rx.flush()
    assert len(out) == 1
    assert out[0].profile == prof
    assert out[0].payloads == pl
