"""The transfer timeout scales with the transfer's airtime (Task 8 fix round 1 ruling):
effective = max(transfer_timeout_s, 2.5 x estimate_airtime_s(bytes, profile, redundancy) + 120 s),
set once the profile is known and never lowered."""
import math
import random
from dataclasses import replace

from hf_dsstv.link.control import Accept
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.transfer import MAX_IMAGE_BYTES, ImageHeader, estimate_airtime_s
from hf_dsstv.session import ArqConfig, ArqSender
from test_arq_receiver import (  # same directory (pytest prepends it to sys.path)
    ME, PEER, SID, connected, done, feed_tx, header, image, one_tx, timers_set,
)

ROBUST, FAST = PROFILES["ROBUST"], PROFILES["FAST"]


def hdr(n, prof, thumb=b"t" * 60):
    return ImageHeader(PEER, ME, SID, prof.id, 320, 240, n, thumb)


def accept(prof):
    return Accept(ME, PEER, SID, profile_id=prof.id, snr_db=10)


# ---------------------------------------------------------------- ArqConfig
def test_effective_timeout_small_picture_keeps_the_configured_value():
    cfg = ArqConfig()
    assert cfg.transfer_timeout_for(1500, hdr(1500, FAST)) == cfg.transfer_timeout_s


def test_effective_timeout_large_picture_scales_with_airtime():
    cfg = ArqConfig()
    h = hdr(7000, ROBUST)
    est = estimate_airtime_s(7000, h, cfg.timeout_redundancy)
    got = cfg.transfer_timeout_for(7000, h)
    assert got == 2.5 * est + 120.0 > cfg.transfer_timeout_s
    # a slower profile never gets a shorter timeout
    assert cfg.transfer_timeout_for(7000, hdr(7000, FAST)) < got


def test_effective_timeout_is_finite_and_never_below_config():
    cfg = ArqConfig(transfer_timeout_s=5000.0)
    assert cfg.transfer_timeout_for(7000, hdr(7000, ROBUST)) == 5000.0
    v = ArqConfig().transfer_timeout_for(MAX_IMAGE_BYTES, hdr(MAX_IMAGE_BYTES, ROBUST))
    assert math.isfinite(v) and v > 600
    # an unusable header falls back to the configured value
    assert ArqConfig().transfer_timeout_for(7000, replace(hdr(7000, ROBUST), profile_id=9)) == 600.0


# ---------------------------------------------------------------- sender
def sender(n):
    img = random.Random(3).randbytes(n)
    s = ArqSender(PEER, ME, SID, img, header(img), ArqConfig())
    return s, img


def test_sender_extends_transfer_timer_on_accept():
    s, img = sender(7000)
    s.start()
    done(s)
    acts = s.on_control(accept(ROBUST), 10.0)
    want = ArqConfig().transfer_timeout_for(len(img), replace(s.header, profile_id=ROBUST.id))
    assert want > 600
    assert timers_set(acts)["transfer"] == want
    assert s.transfer_timeout_s == want


def test_sender_small_picture_keeps_its_timer():
    s, img = sender(1500)
    s.start()
    done(s)
    acts = s.on_control(accept(FAST), 10.0)
    assert "transfer" not in timers_set(acts)
    assert s.transfer_timeout_s == 600.0


def test_sender_held_accept_extends_once():
    s, img = sender(7000)
    s.start()  # the CONNECT is still pending: the Accept is held
    held = s.on_control(accept(ROBUST), 10.0)
    assert "transfer" in timers_set(held)
    later = done(s)  # the first burst goes out now
    assert one_tx(later) and "transfer" not in timers_set(later)


# ---------------------------------------------------------------- receiver
def test_receiver_extends_hard_bound_from_header():
    cfg = ArqConfig()
    t = cfg.resolved()
    r, s, img, burst = connected(pid_snr=0.0, img=image(7000))  # ROBUST
    assert r.profile is ROBUST
    assert r.transfer_bound_s == cfg.transfer_timeout_s + t.linger_s  # no header yet
    acts = feed_tx(r, burst)
    # HeaderReceived carries no thumbnail yet, so the receiver's estimate leaves
    # out the thumbnail's header frames (a little shorter than the sender's)
    want = cfg.transfer_timeout_for(len(img), replace(r.header, thumbnail=b"")) + t.linger_s
    assert abs(want - t.linger_s - s.transfer_timeout_s) < 0.05 * s.transfer_timeout_s
    assert timers_set(acts)["transfer"] == want > 600 + t.linger_s
    assert r.transfer_bound_s == want
    # only once: later frames don't restart it
    again = feed_tx(r, burst)
    assert "transfer" not in timers_set(again)


def test_receiver_small_picture_keeps_its_bound():
    r, s, img, burst = connected(pid_snr=20.0, img=image(1500))  # FAST
    acts = feed_tx(r, burst)
    assert "transfer" not in timers_set(acts)
