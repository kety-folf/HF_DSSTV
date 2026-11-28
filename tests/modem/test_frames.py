import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import frames
from hf_dsstv.modem.frames import WHITENING_PRBS, build_frame, frame_coded_bits, whitening_prbs
from hf_dsstv.modem.interleave import interleave
from hf_dsstv.modem.ldpc import LdpcCode
from hf_dsstv.modem.ofdm_tx import modulate_frame
from hf_dsstv.modem.params import FRAME_SAMPLES, LDPC_N, PROFILES


def payloads(prof, seed):
    rng = np.random.default_rng(seed)
    return [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
            for _ in range(prof.codewords_per_frame)]


@pytest.mark.parametrize("name", ["ROBUST", "STANDARD", "FAST"])
def test_build_frame_shape(name):
    prof = PROFILES[name]
    x = build_frame(prof, FrameClass.DATA, payloads(prof, 0))
    assert x.dtype == np.float32 and x.shape == (FRAME_SAMPLES,)
    assert abs(np.sqrt(np.mean(x.astype(float) ** 2)) - 0.16) < 1e-3


def test_build_frame_validates_payloads():
    prof = PROFILES["STANDARD"]
    pl = payloads(prof, 1)
    with pytest.raises(ValueError):
        build_frame(prof, FrameClass.DATA, pl[:1])  # wrong count
    with pytest.raises(ValueError):
        build_frame(prof, FrameClass.DATA, [pl[0], pl[1][:-1]])  # wrong length


def test_coded_bits_pipeline():
    # payload bytes -> MSB-first bits -> LDPC encode -> concat -> interleave -> XOR PRBS
    prof = PROFILES["FAST"]
    pl = payloads(prof, 2)
    code = LdpcCode(prof.ldpc_rate)
    cw = np.concatenate([code.encode(np.unpackbits(np.frombuffer(p, np.uint8))) for p in pl])
    expect = interleave(cw) ^ WHITENING_PRBS[: 2 * LDPC_N]
    got = frame_coded_bits(prof, pl)
    assert got.dtype == np.uint8 and np.array_equal(got, expect)
    assert np.array_equal(build_frame(prof, FrameClass.CONTROL, pl),
                          modulate_frame(prof, FrameClass.CONTROL, expect))


def test_whitening_prbs_is_dvb_sequence():
    # DVB-S energy dispersal PRBS 1 + x^14 + x^15, register loaded with 100101010000000.
    p = whitening_prbs(32767 + 20)
    assert p.dtype == np.uint8 and set(np.unique(p)) <= {0, 1}
    # first output bits of the DVB randomiser for this initial state (EN 300 421: 00000011...)
    assert p[:8].tolist() == [0, 0, 0, 0, 0, 0, 1, 1]
    assert np.array_equal(p[:20], p[32767:32767 + 20])  # maximal-length period 2^15 - 1
    assert np.array_equal(WHITENING_PRBS, p[: len(WHITENING_PRBS)])
    # balanced over a frame
    assert abs(WHITENING_PRBS[: 2 * LDPC_N].mean() - 0.5) < 0.05


def test_zero_payload_is_whitened():
    # Without whitening an all-zero payload maps every data cell to the same point.
    prof = PROFILES["STANDARD"]
    zero = [bytes(prof.info_bytes_per_codeword)] * prof.codewords_per_frame
    bits = frame_coded_bits(prof, zero)
    assert 0.4 < bits.mean() < 0.6
    raw = modulate_frame(prof, FrameClass.DATA, np.zeros(2 * LDPC_N, np.uint8))
    white = build_frame(prof, FrameClass.DATA, zero)
    assert np.max(np.abs(white)) < 0.75 * np.max(np.abs(raw))


def test_peak_level_real_frames():
    # Controller ruling 3: max |x| <= 0.98 at OUT_RMS 0.16 for random payloads
    # (300 frames per profile) and all-zero / all-0xFF payloads for every
    # (profile, frame_class).
    rng = np.random.default_rng(2026)
    worst = {}
    for name, prof in PROFILES.items():
        w = 0.0
        for i in range(300):
            pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
                  for _ in range(prof.codewords_per_frame)]
            w = max(w, float(np.max(np.abs(build_frame(prof, FrameClass(i % 3), pl)))))
        for fc in FrameClass:
            for fill in (0x00, 0xFF):
                pl = [bytes([fill]) * prof.info_bytes_per_codeword] * prof.codewords_per_frame
                w = max(w, float(np.max(np.abs(build_frame(prof, fc, pl)))))
        worst[name] = w
    print("worst peak per profile", worst)
    assert max(worst.values()) <= 0.98


def test_ldpc_codes_are_cached():
    assert frames._code("1/2") is frames._code("1/2")


@pytest.mark.parametrize("name", ["ROBUST", "STANDARD", "FAST"])
def test_frame_seconds_is_built_frame_length(name):
    from hf_dsstv.modem.params import FS

    prof = PROFILES[name]
    assert frames.frame_seconds(prof) == len(build_frame(prof, FrameClass.CONTROL, payloads(prof, 1))) / FS
    assert abs(frames.frame_seconds(prof) - 3.613) < 0.001  # 68-symbol dense-pilot frame
