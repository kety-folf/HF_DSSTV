import numpy as np
import pytest

import hf_dsstv.link.frame_header as fh
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import frames as frames_mod
from hf_dsstv.modem import ofdm_tx
from hf_dsstv.modem.frames import DecodedFrame, FrameReceiver, build_frame
from hf_dsstv.modem.params import FRAME_SAMPLES, PROFILES
from hf_dsstv.sim.channel import add_awgn, simulate


def payloads(prof, seed):
    rng = np.random.default_rng(seed)
    return [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
            for _ in range(prof.codewords_per_frame)]


def decode_all(x, center_hz=1500.0):
    rx = FrameReceiver(center_hz)
    return rx.feed(x) + rx.flush()


def pad(frame, before=4000, after=4000):
    return np.concatenate([np.zeros(before, np.float32), frame, np.zeros(after, np.float32)])


def frame_snr(x, n_frame, snr_db):
    """simulate() measures SNR over the whole input; return the SNR to request so
    that the SNR over the frame alone is snr_db."""
    return snr_db + 10 * np.log10(n_frame / len(x))


@pytest.mark.parametrize("name", ["ROBUST", "STANDARD", "FAST"])
def test_clean_loopback(name):
    prof = PROFILES[name]; pl = payloads(prof, 1)
    x = np.concatenate([np.zeros(4000, np.float32), build_frame(prof, FrameClass.DATA, pl), np.zeros(4000, np.float32)])
    out = decode_all(x)
    assert len(out) == 1 and out[0].profile == prof and out[0].payloads == pl
    f = out[0]
    assert isinstance(f, DecodedFrame) and f.frame_class == FrameClass.DATA
    assert abs(f.start_sample - 4000) <= 2
    assert abs(f.freq_offset_hz) < 0.1
    assert f.snr_db > 30


def test_offset_and_drift():
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 2)
    y = simulate(np.concatenate([np.zeros(4000), build_frame(prof, FrameClass.DATA, pl), np.zeros(4000)]), 30, freq_hz=50, ppm=100)
    out = decode_all(y)
    assert len(out) == 1 and out[0].payloads == pl and abs(out[0].freq_offset_hz - 50) < 2


@pytest.mark.parametrize("freq_hz,ppm", [(-60, -100), (60, 0), (24.9, 50), (-25.1, -50), (-37.5, 100)])
def test_offsets_within_range(freq_hz, ppm):
    prof = PROFILES["FAST"]; pl = payloads(prof, 5)
    x = pad(build_frame(prof, FrameClass.HEADER, pl))
    out = decode_all(simulate(x, 25, freq_hz=freq_hz, ppm=ppm, seed=3))
    assert len(out) == 1 and out[0].payloads == pl and out[0].frame_class == FrameClass.HEADER
    assert abs(out[0].freq_offset_hz - freq_hz) < 1.0


def test_back_to_back_and_truncated_tail():   # Review Focus 3
    prof = PROFILES["STANDARD"]; a, b = payloads(prof, 3), payloads(prof, 4)
    fa, fb = build_frame(prof, FrameClass.DATA, a), build_frame(prof, FrameClass.DATA, b)
    x = np.concatenate([np.zeros(2000), fa, fb, fb[: len(fb) // 2]])
    out = decode_all(add_awgn(x, 25, np.random.default_rng(0)))
    assert [f.payloads for f in out] == [a, b]
    assert [f.start_sample for f in out] == pytest.approx([2000, 2000 + FRAME_SAMPLES], abs=2)


def test_back_to_back_under_fading():
    # Back-to-back frames on a fading channel: the raw-|Q| peak over the refine
    # span used to land on the frame after next's comb alias when that frame was
    # stronger, so the next frame was never tried (~1/3 lost at 20 dB moderate).
    prof = PROFILES["STANDARD"]
    pls = [payloads(prof, 40 + i) for i in range(8)]
    x = np.concatenate([np.zeros(2000)] + [build_frame(prof, FrameClass.DATA, p) for p in pls]
                       + [np.zeros(2000)])
    y = simulate(x, 20, channel="moderate", seed=0)
    rx = FrameReceiver()
    out = []
    for i in range(0, len(y), 8000):
        out += rx.feed(y[i:i + 8000])
    out += rx.flush()
    assert [f.payloads for f in out] == pls
    assert [f.start_sample for f in out] == pytest.approx(
        [2000 + i * FRAME_SAMPLES for i in range(len(pls))], abs=40)


@pytest.mark.parametrize("gap", [7000, 11066])
def test_second_transmission_after_fractional_gap(gap):
    # After a decoded frame the receiver also tries the expected back-to-back
    # start. When a new transmission begins after a gap that is not a whole
    # number of frames, that start can fall on one of the new frame's comb
    # aliases; the normal candidates must still be tried (and decide the skip).
    prof = PROFILES["STANDARD"]
    pls = [payloads(prof, 60 + i) for i in range(4)]
    fr = [build_frame(prof, FrameClass.DATA, p) for p in pls]
    x = np.concatenate([np.zeros(2000), fr[0], fr[1], np.zeros(gap), fr[2], fr[3], np.zeros(2000)])
    y = add_awgn(x, 20, np.random.default_rng(0))
    rx = FrameReceiver()
    out = []
    for i in range(0, len(y), 8000):
        out += rx.feed(y[i:i + 8000])
    out += rx.flush()
    assert [f.payloads for f in out] == pls
    n = FRAME_SAMPLES
    assert [f.start_sample for f in out] == pytest.approx(
        [2000, 2000 + n, 2000 + 2 * n + gap, 2000 + 3 * n + gap], abs=2)


@pytest.mark.parametrize("snr", [None, 50.0, 12.0])
def test_long_silence_does_not_confuse_pilot_aliases(snr):
    # The pilot comb repeats every 5 symbols; next to silence its energy-normalised
    # aliases are as strong as the true position. Frames must still be found exactly.
    prof = PROFILES["FAST"]; a, b, c = payloads(prof, 20), payloads(prof, 21), payloads(prof, 22)
    fr = [build_frame(prof, FrameClass.DATA, p) for p in (a, b, c)]
    x = np.concatenate([np.zeros(30000), fr[0], np.zeros(30000), fr[1], fr[2], np.zeros(30000)])
    if snr is not None:
        x = add_awgn(x, snr, np.random.default_rng(5))
    out = decode_all(x)
    assert [f.payloads for f in out] == [a, b, c]
    n = FRAME_SAMPLES
    assert [f.start_sample for f in out] == pytest.approx([30000, 60000 + n, 60000 + 2 * n], abs=2)


def _summary(frames):
    return [(f.profile, f.frame_class, f.payloads, f.start_sample, round(f.freq_offset_hz, 6),
             round(f.snr_db, 6)) for f in frames]


def test_streaming_chunks_equal_whole():
    # feed the same signal in 1000-sample chunks; results identical to one feed()
    prof_s, prof_r = PROFILES["STANDARD"], PROFILES["ROBUST"]
    a, b = payloads(prof_s, 6), payloads(prof_r, 7)
    x = np.concatenate([np.zeros(3333), build_frame(prof_s, FrameClass.DATA, a), np.zeros(1234),
                        build_frame(prof_r, FrameClass.CONTROL, b), np.zeros(5000)])
    y = simulate(x, 15, freq_hz=-12.0, ppm=-40, seed=8)
    whole = decode_all(y)
    rx = FrameReceiver()
    chunked = []
    for i in range(0, len(y), 1000):
        chunked += rx.feed(y[i:i + 1000])
    chunked += rx.flush()
    assert [f.payloads for f in whole] == [a, b]
    assert _summary(chunked) == _summary(whole)
    # odd chunk sizes, including empty and single-sample chunks
    rx = FrameReceiver()
    odd = []
    i = 0
    sizes = [1, 0, 7, 4093, 15000, 333]
    k = 0
    while i < len(y):
        n = sizes[k % len(sizes)]; k += 1
        odd += rx.feed(y[i:i + n]); i += n
    odd += rx.flush()
    assert _summary(odd) == _summary(whole)


def test_never_returns_frame_twice():
    prof = PROFILES["ROBUST"]; pl = payloads(prof, 9)
    y = add_awgn(pad(build_frame(prof, FrameClass.DATA, pl)), 20, np.random.default_rng(1))
    rx = FrameReceiver()
    got = rx.feed(y)
    for _ in range(5):
        got += rx.feed(np.zeros(5000, np.float32))
    got += rx.flush()
    got += rx.flush()
    assert [f.payloads for f in got] == [pl]


def test_noise_only_no_false_frames():
    rng = np.random.default_rng(9)
    assert decode_all(rng.normal(0, 0.1, 8000 * 120)) == []


def test_invalid_header_profile_dropped(monkeypatch):
    # A frame whose header carries the reserved frame class 3 must be dropped.
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 10)
    good = build_frame(prof, FrameClass.DATA, pl)
    monkeypatch.setattr(ofdm_tx, "encode_header",
                        lambda pid, fc: fh._H[1 * 4 + 3] * fh.HEADER_SCRAMBLE)
    bad = build_frame(prof, FrameClass.DATA, pl)
    assert not np.array_equal(good, bad)
    assert decode_all(pad(bad)) == []
    # the good frame right after the bad one is still found
    out = decode_all(np.concatenate([np.zeros(1000), bad, good, np.zeros(3000)]))
    assert [f.payloads for f in out] == [pl]


def test_header_profile_not_implemented_dropped(monkeypatch):
    # The header carries ids 0-5; a valid header for an id not in PROFILE_BY_ID
    # (4 until 8-PSK exists) must be dropped by the receiver, not raise.
    from hf_dsstv.modem.params import PROFILE_BY_ID
    if 4 in PROFILE_BY_ID:
        pytest.skip("profile 4 is implemented")
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 11)
    good = build_frame(prof, FrameClass.DATA, pl)
    monkeypatch.setattr(ofdm_tx, "encode_header", lambda pid, fc: fh.encode_header(4, fc))
    bad = build_frame(prof, FrameClass.DATA, pl)
    assert decode_all(pad(bad)) == []
    out = decode_all(np.concatenate([np.zeros(1000), bad, good, np.zeros(3000)]))
    assert [f.payloads for f in out] == [pl]


def test_nonfinite_input_is_harmless():
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 11)
    noise = np.random.default_rng(2).normal(0, 0.01, 6000)
    noise[100:110] = np.nan
    noise[200] = np.inf
    noise[300] = -np.inf
    y = np.concatenate([noise, add_awgn(build_frame(prof, FrameClass.DATA, pl), 25, np.random.default_rng(3)),
                        np.zeros(3000)])
    out = decode_all(y)
    assert [f.payloads for f in out] == [pl]
    assert all(np.isfinite(f.snr_db) and np.isfinite(f.freq_offset_hz) for f in out)


@pytest.mark.parametrize("snr", [0.0, 10.0, 20.0])
def test_snr_report_in_2500hz(snr):
    prof = PROFILES["STANDARD"]
    x = pad(build_frame(prof, FrameClass.DATA, payloads(prof, 12)), 500, 500)
    est = []
    for seed in range(3):
        out = decode_all(simulate(x, frame_snr(x, FRAME_SAMPLES, snr), seed=seed))
        assert len(out) == 1
        est.append(out[0].snr_db)
    print("snr", snr, est)
    assert abs(np.mean(est) - snr) < 1.0


def test_other_center_frequency():
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 13)
    x = pad(build_frame(prof, FrameClass.DATA, pl, center_hz=1000.0))
    assert decode_all(add_awgn(x, 20, np.random.default_rng(4)), center_hz=1500.0) == []
    out = decode_all(add_awgn(x, 20, np.random.default_rng(4)), center_hz=1000.0)
    assert [f.payloads for f in out] == [pl]


def test_weak_awgn_and_fading_smoke():
    # Quick sanity well inside the performance targets (full numbers: -m perf).
    prof = PROFILES["ROBUST"]; pl = payloads(prof, 14)
    x = pad(build_frame(prof, FrameClass.DATA, pl), 500, 500)
    out = decode_all(simulate(x, frame_snr(x, FRAME_SAMPLES, 0.0), seed=5))
    assert [f.payloads for f in out] == [pl]
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 15)
    x = pad(build_frame(prof, FrameClass.DATA, pl), 500, 500)
    out = decode_all(simulate(x, frame_snr(x, FRAME_SAMPLES, 16.0), channel="moderate", seed=6))
    assert [f.payloads for f in out] == [pl]


class _FailSecond:
    """LDPC stand-in whose every second decode reports non-convergence."""

    def __init__(self, code):
        self.code, self.n = code, 0

    def decode(self, llr, max_iter=50):
        info, ok = self.code.decode(llr, max_iter)
        self.n += 1
        return info, ok and self.n % 2 == 1


@pytest.mark.parametrize("t", [5, 69, 88])
def test_header_in_fade_regression(t):
    # STANDARD, CCIR moderate, +10 dB trials that were lost when the header was
    # decoded from plain Y/H (cells in a fade blew up the noise); fixed by MRC.
    import zlib
    prof = PROFILES["STANDARD"]
    seed = zlib.crc32(f"STANDARD/moderate/+10.0/{t}".encode())
    rng = np.random.default_rng(seed)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8)) for _ in range(2)]
    x = pad(build_frame(prof, FrameClass.DATA, pl), 1000, 1000)
    out = decode_all(simulate(x, frame_snr(x, FRAME_SAMPLES, 10.0), channel="moderate", seed=seed))
    assert [f.payloads for f in out] == [pl]


def test_failed_codeword_gives_none(monkeypatch):
    # A codeword that does not converge comes back as None; the frame is still reported.
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 16)
    y = add_awgn(pad(build_frame(prof, FrameClass.DATA, pl)), 20, np.random.default_rng(7))
    fake = _FailSecond(frames_mod._code(prof.ldpc_rate))
    monkeypatch.setattr(frames_mod, "_code", lambda rate: fake)
    out = decode_all(y)
    assert len(out) == 1 and out[0].payloads == [pl[0], None]


def test_frame_with_no_good_codeword_dropped():
    # Destroy the whole data area: the header still decodes but no codeword can
    # converge, so the frame is dropped (and the next frame is still found).
    prof = PROFILES["STANDARD"]; pl, pl2 = payloads(prof, 17), payloads(prof, 18)
    x = build_frame(prof, FrameClass.DATA, pl).astype(float)
    rng = np.random.default_rng(7)
    x[3000:22000] = rng.normal(0, 0.3, 19000)
    out = decode_all(np.concatenate([np.zeros(3000), x, build_frame(prof, FrameClass.DATA, pl2), np.zeros(3000)]))
    assert [f.payloads for f in out] == [pl2]


def test_buffer_stays_bounded():
    rx = FrameReceiver()
    rng = np.random.default_rng(10)
    for _ in range(40):
        rx.feed(rng.normal(0, 0.1, 8000))
        assert rx.buffered_samples() <= 2.5 * FRAME_SAMPLES
