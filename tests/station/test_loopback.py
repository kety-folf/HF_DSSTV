"""Two-station loopback harness: offline, deterministic ARQ and broadcast runs.

Two Station engines run in lockstep on one ManualClock over the channel
simulator (half-duplex). Each over can be dropped by a hook and is saved as
audio for export/import testing.
"""
import numpy as np
import pytest
from PIL import Image

from hf_dsstv.audio.wav import read_audio
from hf_dsstv.link.control import Accept, Ack, Connect, Disconnect, Over
from hf_dsstv.modem.params import FRAME_SECONDS, PROFILES
from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image
from hf_dsstv.session.arq_config import ArqConfig
from hf_dsstv.station.config import StationConfig
from hf_dsstv.station.engine import IncomingConnect, RxImage, SessionUpdate
from hf_dsstv.station.loopback import LoopbackResult, run_loopback
from hf_dsstv.tools.__main__ import main as cli

ROBUST_7KB_SNR = 1.0  # dB on AWGN (STANDARD threshold 2): low enough that the CONNECT picks ROBUST


# ---------------------------------------------------------------- helpers
def test_picture(tmp_path):
    """Photo-like 320x240 noisy gradient (sigma 10, seed 1), about 4.9 KB at q60 (R10)."""
    p = tmp_path / "gradient.png"
    if not p.exists():
        y, x = np.mgrid[0:240, 0:320]
        base = np.stack([x * 255 / 319, y * 255 / 239, (x + y) * 255 / 558], axis=-1)
        noise = np.random.default_rng(1).normal(0, 10, base.shape)
        Image.fromarray(np.clip(base + noise, 0, 255).astype(np.uint8)).save(p)
    return p


test_picture.__test__ = False  # a helper, not a test


def small_picture(tmp_path):
    """A tiny picture for the fast protocol tests (a few frames of data)."""
    p = tmp_path / "small.png"
    if not p.exists():
        y, x = np.mgrid[0:120, 0:160]
        base = np.stack([x * 255 / 159, y * 255 / 119, (x + y) * 255 / 278], axis=-1)
        Image.fromarray(base.astype(np.uint8)).save(p)
    return p


def webp_of(path, preset=SizePreset.QVGA, quality=60):
    return compress_webp(prepare_image(load_image(path), preset), quality)


def has(msgs, cls, **fields):
    return any(isinstance(m, cls) and all(getattr(m, k) == v for k, v in fields.items())
               for m in msgs)


class DropFirst:
    """Stateful drop hook: drop the first over from ``call`` matching ``pred(msgs)``."""

    def __init__(self, call, pred):
        self.call, self.pred = call, pred
        self.dropped: list[int] = []

    def __call__(self, i, call, msgs):
        if not self.dropped and call == self.call and self.pred(msgs):
            self.dropped.append(i)
            return True
        return False


def drop_first_decoded_ack():
    return DropFirst("ZL2BBB", lambda msgs: has(msgs, Ack, decoded=True))


def events_of(r_events, cls):
    return [e for _, e in r_events if isinstance(e, cls)]


def big_picture(tmp_path):
    """The same gradient with noise sigma 12: about 7.8 KB at q60."""
    p = tmp_path / "gradient12.png"
    if not p.exists():
        y, x = np.mgrid[0:240, 0:320]
        base = np.stack([x * 255 / 319, y * 255 / 239, (x + y) * 255 / 558], axis=-1)
        noise = np.random.default_rng(1).normal(0, 12, base.shape)
        Image.fromarray(np.clip(base + noise, 0, 255).astype(np.uint8)).save(p)
    return p


def no_callee_bound_s(scfg=StationConfig()):
    """connect_attempts CONNECTs, each PTT lead + ROBUST frame + tail + connect wait,
    with the ArqConfig the Station builds from the same StationConfig."""
    lead, tail = scfg.ptt_lead_ms / 1000, scfg.ptt_tail_ms / 1000
    cfg = ArqConfig(turnaround_s=lead + tail + 0.6)
    t = cfg.resolved()
    return cfg.connect_attempts * (lead + t.frame_s + tail + t.connect_wait_s)


# ---------------------------------------------------------------- test picture
def test_test_picture_is_about_5kb(tmp_path):
    n = len(webp_of(test_picture(tmp_path)))
    assert 4000 <= n <= 5500


# ---------------------------------------------------------------- fast protocol runs
def test_small_connected_transfer_end_to_end(tmp_path):
    """Default-suite end-to-end connected transfer (small picture keeps it fast)."""
    img = small_picture(tmp_path)
    r = run_loopback(img, preset=SizePreset.SMALL, snr_db=15, channel="good",
                     save_dir=tmp_path / "overs")
    assert isinstance(r, LoopbackResult)
    assert r.success and r.failure is None, r.failure
    got = events_of(r.b_events, RxImage)
    assert len(got) == 1 and got[0].webp == webp_of(img, SizePreset.SMALL)
    assert got[0].from_call == "ZL1AAA"
    # CONNECT, ACCEPT, data burst, ACK(decoded), DISCONNECT at least
    assert len(r.overs) >= 5 and all(p.exists() for p in r.overs)
    assert [p.name for p in r.overs][:2] == ["over_00_ZL1AAA.wav", "over_01_ZL2BBB.wav"]
    kinds = [(o.call, o.messages) for o in r.over_log]
    assert has(kinds[0][1], Connect) and kinds[0][0] == "ZL1AAA"
    assert has(kinds[1][1], Accept) and kinds[1][0] == "ZL2BBB"
    assert any(has(m, Over) for c, m in kinds if c == "ZL1AAA")
    assert any(has(m, Disconnect) for c, m in kinds if c == "ZL1AAA")
    assert r.collisions == 0
    assert 0 < r.airtime_s < r.elapsed_s
    assert r.profile in PROFILES


def test_saved_over_is_as_played_with_silence(tmp_path):
    img = small_picture(tmp_path)
    r = run_loopback(img, preset=SizePreset.SMALL, save_dir=tmp_path / "overs")
    rec = r.over_log[0]
    x, rate = read_audio(r.overs[0])
    assert rate == 48000
    assert abs(len(x) / rate - (rec.duration_s + 1.0)) < 0.01  # 0.5 s silence each side
    assert np.max(np.abs(x[: int(0.45 * rate)])) < 1e-3
    assert np.max(np.abs(x[-int(0.45 * rate):])) < 1e-3
    assert 0.4 < np.max(np.abs(x)) < 0.6  # as played: peak = tx_level 0.5


def test_loopback_is_deterministic(tmp_path):
    img = small_picture(tmp_path)
    r1 = run_loopback(img, preset=SizePreset.SMALL, seed=3)
    r2 = run_loopback(img, preset=SizePreset.SMALL, seed=3)
    assert r1.success and r2.success
    assert r1.elapsed_s == r2.elapsed_s and r1.airtime_s == r2.airtime_s
    assert [(o.call, o.start_s) for o in r1.over_log] == [(o.call, o.start_s) for o in r2.over_log]


def test_drop_hook_sees_global_index_call_and_messages(tmp_path):
    seen = []

    def hook(i, call, msgs):
        seen.append((i, call, list(msgs)))
        return False

    r = run_loopback(small_picture(tmp_path), preset=SizePreset.SMALL, drop=hook)
    assert r.success
    assert [i for i, _, _ in seen] == list(range(len(seen))) == [o.index for o in r.over_log]
    assert seen[0][1] == "ZL1AAA" and has(seen[0][2], Connect)
    assert seen[1][1] == "ZL2BBB" and has(seen[1][2], Accept)


def test_lost_accept_retry(tmp_path):  # Review Focus 1
    r = run_loopback(small_picture(tmp_path), preset=SizePreset.SMALL,
                     drop=lambda i, call, msgs: i == 1 and call == "ZL2BBB")
    assert r.success, r.failure
    assert r.over_log[1].dropped and has(r.over_log[1].messages, Accept)
    assert sum(has(o.messages, Connect) for o in r.over_log) >= 2  # the CONNECT was repeated


def test_lost_first_ack(tmp_path):
    hook = DropFirst("ZL2BBB", lambda msgs: has(msgs, Ack))
    r = run_loopback(test_picture(tmp_path), snr_db=15, drop=hook)
    assert hook.dropped and r.success, r.failure


def test_lost_final_ack_still_ends(tmp_path):  # Review Focus 2
    hook = drop_first_decoded_ack()
    r = run_loopback(small_picture(tmp_path), preset=SizePreset.SMALL, snr_db=15, drop=hook)
    assert hook.dropped
    assert r.success, r.failure  # receiver re-acks decoded on the poll burst
    assert r.elapsed_s < 6 * 60
    # the sender polled after the lost ACK, and the receiver answered decoded again
    after = [o for o in r.over_log if o.index > hook.dropped[0]]
    assert any(o.call == "ZL2BBB" and has(o.messages, Ack, decoded=True) for o in after)


def test_lost_data_over(tmp_path):
    """The sender's first data burst (with its Over) is lost entirely."""
    hook = DropFirst("ZL1AAA", lambda msgs: has(msgs, Over))
    r = run_loopback(small_picture(tmp_path), preset=SizePreset.SMALL, drop=hook)
    assert hook.dropped and r.success, r.failure


def test_no_callee_fails_cleanly(tmp_path):
    r = run_loopback(small_picture(tmp_path), preset=SizePreset.SMALL, callee="ZL9ZZZ",
                     drop=lambda i, call, msgs: call == "ZL9ZZZ")
    assert not r.success and "no answer" in r.failure
    assert r.elapsed_s < 95  # Ruling R8
    # + the first over's start (0.3 s) and the harness's 0.1 s steps: on_tx_done and
    # the connect-wait expiry each land on the next step, up to 0.2 s per attempt.
    # (The former 3.083 s frame lost ~0.03 s per attempt to this, the 3.613 s one 0.17 s.)
    assert r.elapsed_s <= no_callee_bound_s() + 0.3 + 6 * 0.2
    assert sum(has(o.messages, Connect) for o in r.over_log) == 6


def test_ask_mode_accept(tmp_path):
    img = small_picture(tmp_path)
    r = run_loopback(img, preset=SizePreset.SMALL, auto_accept=False)
    assert r.success, r.failure
    assert events_of(r.b_events, IncomingConnect)
    assert any(e.state == "PENDING_USER" for e in events_of(r.b_events, SessionUpdate))


def test_broadcast_small(tmp_path):
    img = small_picture(tmp_path)
    r = run_loopback(img, mode="broadcast", preset=SizePreset.SMALL, snr_db=10,
                     channel="moderate", save_dir=tmp_path / "overs")
    assert r.success, r.failure
    assert len(r.overs) == 1 and r.over_log[0].call == "ZL1AAA"
    got = events_of(r.b_events, RxImage)
    from hf_dsstv.picture.compress import load_image, prepare_image
    from hf_dsstv.picture.strips import encode_strips
    bands = encode_strips(prepare_image(load_image(img), SizePreset.SMALL), 60)
    assert {e.header.strip_index for e in got if e.webp == bands[e.header.strip_index]} == set(
        range(len(bands)))


def test_saved_overs_decode_with_plan1_rx(tmp_path, capsys):
    # the saved broadcast WAVs can be fed to `python -m hf_dsstv.tools rx` and give the same picture
    img = small_picture(tmp_path)
    r = run_loopback(img, mode="broadcast", preset=SizePreset.SMALL, save_dir=tmp_path / "overs")
    assert r.success
    out = tmp_path / "rx"
    assert cli(["rx", str(r.overs[0]), str(out)]) == 0
    # a broadcast over is striped: every band is saved as its own file, in order
    from hf_dsstv.picture.compress import load_image, prepare_image
    from hf_dsstv.picture.strips import encode_strips
    bands = encode_strips(prepare_image(load_image(img), SizePreset.SMALL), 60)
    files = sorted(out.glob("ZL1AAA_*_s*.webp"))
    assert len(files) == len(bands)
    assert [f.read_bytes() for f in files] == bands


def test_cli_loopback(tmp_path, capsys):
    img = small_picture(tmp_path)
    rc = cli(["loopback", str(img), "--preset", "SMALL", "--save-dir", str(tmp_path / "o")])
    out = capsys.readouterr().out
    assert rc == 0
    assert "TX connect" in out and "sender DONE" in out
    last = out.strip().splitlines()[-1]
    assert last.startswith("success") and "airtime" in last and "elapsed" in last
    assert "overs saved" in last
    assert list((tmp_path / "o").glob("over_*.wav"))


def test_cli_loopback_failure_exit_code(tmp_path, capsys):
    img = small_picture(tmp_path)
    rc = cli(["loopback", str(img), "--preset", "SMALL", "--callee", "ZL9ZZZ", "--deaf-callee"])
    out = capsys.readouterr().out
    assert rc == 2 and "no answer" in out


# ---------------------------------------------------------------- 5 KB picture runs
def test_connected_transfer_good_channel(tmp_path):
    # snr_db was 15: the CONNECT max_profile_id byte now carries the operator's family
    # (5 = family B top), which moved the measured connect SNR on this channel from 15.06 to
    # 13.27 dB, so 15 no longer tested a good channel. 20 is well above the FAST threshold.
    r = run_loopback(test_picture(tmp_path), snr_db=20, channel="good", save_dir=tmp_path / "overs")
    print(f"good: success={r.success} elapsed={r.elapsed_s:.1f} airtime={r.airtime_s:.1f} "
          f"profile={r.profile} overs={len(r.overs)} collisions={r.collisions}")
    assert r.success and r.failure is None, r.failure
    assert r.elapsed_s <= 4 * 60  # spec 13: connected 320x240 in <= 4 min on a working path
    assert len(r.overs) >= 4 and all(p.exists() for p in r.overs)
    got = events_of(r.b_events, RxImage)
    assert len(got) == 1 and got[0].webp == webp_of(test_picture(tmp_path))


def test_moderate_channel_completes(tmp_path):
    r = run_loopback(test_picture(tmp_path), snr_db=12, channel="moderate")
    print(f"moderate: success={r.success} elapsed={r.elapsed_s:.1f} airtime={r.airtime_s:.1f} "
          f"profile={r.profile} collisions={r.collisions}")
    assert r.success, r.failure


def test_lost_final_ack_5kb(tmp_path):
    hook = drop_first_decoded_ack()
    r = run_loopback(test_picture(tmp_path), snr_db=15, drop=hook)
    assert hook.dropped and r.success, r.failure
    # 6 min was set for the 3.083 s frame; airtime and the frame-derived timers
    # scale with the frame, so the bound scales to the 3.613 s dense frame (7.0 min).
    # Measured with the dense frame: 364.4 s.
    assert r.elapsed_s < 6 * 60 * FRAME_SECONDS / 3.083


def test_broadcast_mode(tmp_path):
    assert run_loopback(test_picture(tmp_path), mode="broadcast", snr_db=10,
                        channel="moderate").success


# ---------------------------------------------------------------- transfer timeout scales (fix round 1)
def test_moderate_seed9_robust_completes_with_margin(tmp_path):
    # this seed's CONNECT reads low, so the callee picks ROBUST; at a fixed 600 s
    # timeout it finished only 4 s inside it
    r = run_loopback(test_picture(tmp_path), snr_db=12, channel="moderate", seed=9)
    print(f"seed9: elapsed={r.elapsed_s:.1f} timeout={r.transfer_timeout_s:.1f} profile={r.profile}")
    assert r.success, r.failure
    # Starts at ROBUST; the dynamic rate may climb to STANDARD (same symbol size; PSK8 is manual-only) on the ACKs.
    assert r.profile in ("ROBUST", "STANDARD")
    assert r.transfer_timeout_s > 600
    assert r.elapsed_s < 0.75 * r.transfer_timeout_s


def test_robust_7kb_not_cut_off_by_timeout(tmp_path):
    img = big_picture(tmp_path)
    assert 7000 <= len(webp_of(img)) <= 8500
    r = run_loopback(img, snr_db=ROBUST_7KB_SNR, channel="awgn", max_s=2400.0)
    print(f"7KB: elapsed={r.elapsed_s:.1f} timeout={r.transfer_timeout_s:.1f} profile={r.profile}")
    assert r.success, r.failure
    assert r.profile == "ROBUST"
    assert r.elapsed_s > 600  # longer than the old fixed timeout allowed
    assert r.elapsed_s < r.transfer_timeout_s


# ---------------------------------------------------------------- CW ID (final review I1, I2)
def test_cw_id_on_both_stations_never_collides(tmp_path):
    for seed in (1, 2, 3):
        r = run_loopback(small_picture(tmp_path), seed=seed, snr_db=20, cw_id=True)
        assert r.success, r.failure
        assert r.collisions == 0, [(o.call, o.start_s, o.duration_s) for o in r.over_log]
        # the callee decoded the caller's Disconnect (despite the CW after it) and
        # answered with its own CW-only ID once the caller's had ended
        last, prev = r.over_log[-1], r.over_log[-2]
        assert last.call == "ZL2BBB" and last.messages == []
        assert has(prev.messages, Disconnect)
        assert last.start_s >= prev.start_s + prev.duration_s


def test_frame_before_a_cw_id_decodes():
    from hf_dsstv.link.control import DisconnectReason
    from hf_dsstv.modem.frames import FrameReceiver
    from hf_dsstv.modem.params import FS
    from hf_dsstv.rig.vox import VoxRig
    from hf_dsstv.session.actions import Transmit
    from hf_dsstv.session.common import control_frame
    from hf_dsstv.sim.channel import simulate
    from hf_dsstv.station.engine import Station
    from hf_dsstv.station.loopback import noise_sigma
    from hf_dsstv.station.ports import ManualClock, MemoryAudio
    from hf_dsstv.station.segments import SegmentTable

    clock = ManualClock()
    st = Station(StationConfig(callsign="ZL1AAA", cw_id=True), MemoryAudio(clock), VoxRig(),
                 clock, SegmentTable([], "x", False))
    msg = Disconnect("ZL1AAA", "ZL2BBB", 41, DisconnectReason.DONE)
    over = st._build_audio(Transmit([control_frame(msg)], cw_id=True, tx_id=1))
    for snr in (20.0, 10.0):
        sigma = noise_sigma(snr, st.cfg.tx_level, st.cfg.center_hz)
        ok = 0
        for seed in range(20):
            y = simulate(over, 300.0, "good", 0.0, 0.0, seed=seed)
            x = np.concatenate([np.zeros(2 * FS), y, np.zeros(8 * FS)])
            x = (x + np.random.default_rng(seed).standard_normal(x.size) * sigma).astype(np.float32)
            rx = FrameReceiver(st.cfg.center_hz)
            got = []
            for i in range(0, x.size, 800):
                got += rx.feed(x[i:i + 800])
            ok += any(g.payloads and g.payloads[0] for g in got)
        assert ok == 20, (snr, ok)  # with the old 0.25 s gap: 14/20 and 13/20

def test_slow_caller_cw_id_never_collides(tmp_path, monkeypatch):
    # re-review R2: the caller sends its CW ID at 8 wpm, the callee at 20 wpm
    import hf_dsstv.station.loopback as lb
    real = lb.StationConfig
    monkeypatch.setattr(lb, "StationConfig", lambda **kw: real(
        **kw, cw_wpm=8 if kw["callsign"] == "ZL1AAA" else 20))
    for seed in (1, 2, 3):
        r = run_loopback(small_picture(tmp_path), seed=seed, snr_db=20, cw_id=True)
        assert r.success, r.failure
        assert r.collisions == 0, [(o.call, o.start_s, o.duration_s) for o in r.over_log]