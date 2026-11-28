"""Connected-mode (ARQ) configuration shared by the sender and the receiver.

``ArqConfig`` is frozen (it is used as a shared default argument). Timers left
at ``None`` are derived from the modem by ``resolved()``; nothing hard-codes a
frame length. With F = frame_seconds(ROBUST) (3.613 s with the dense pilot
layout, 68 symbols; it was 3.083 s with the former 58-symbol frame),
L = rx_latency_s (frame end -> frame returned by FrameReceiver; every wait
covers two decodes, so 2L must cover the pair, see below) and
T = turnaround_s (PTT lead + tail + poll slack) and Ls = rx_latency_single_s
(the same latency for a single frame after silence):

    connect_wait_s = max(8.0, F + 2Ls + T)           9.61 s  (Ruling R1)
    silence_s      = 3F + 2.5                       13.34 s  (R3, revisited)
    ack_wait_s     = silence_s + 2L + T             21.34 s  (R2)
    linger_s       = 2 * ack_wait_s + 2F            49.90 s  (R4)
    idle_s         = max(60, max_missed_acks * (ack_wait_s + 2F + T))  88.70 s (R5)
    pending_s      = 50.0 (not derived)

rx_latency_s: the receiver needs its search LOOKAHEAD past the search
position, which grows with the pilot comb (21 pairs at 3 symbols). Measured
with 50 ms feeds (docs/perf/dense_default.md): frame end -> decode 1.99 s for
a frame after silence (a single-frame over: CONNECT, ACCEPT, ACK), up to
3.96 s for later frames of a burst, its last one included; the former
58-symbol frame gave 1.37 s and 3.32 s. The worst pair in one wait is a
burst's last frame plus a single-frame reply, 3.96 + 1.99 = 5.95 s; L = 3.5 s
covers it with 1.05 s to spare (the former frame with L = 3.0 s: 4.69 s, 1.31 s
to spare).

rx_latency_single_s: the connect wait only ever covers two single-frame overs
(the callee decodes the CONNECT, then the caller decodes the ACCEPT), 2 x 1.99 =
3.98 s, so it uses Ls = 2.5 s (1.02 s to spare) instead of L. With L the six
unanswered attempts took 94.9 s in the loopback, 0.1 s inside Ruling R8's 95 s;
with Ls they take about 83 s.

silence_s: decode times jitter by up to 2.0 s (2.0..4.0 s after a frame ends),
so with two consecutive frames lost mid-burst the receiver can see a gap of
3F + 2.0 = 12.84 s between decodes. 3F + 2.5 keeps it from keying over the
sender's burst in that case (the first revision, 2F + 2.5, tolerated only one).
The receiver's hard session bound is transfer_timeout_s + linger_s (649.90 s).

The transfer timeout scales with the transfer (Task 8 fix round 1 ruling):
``transfer_timeout_for(bytes, header)`` = max(transfer_timeout_s,
2.5 x estimate_airtime_s(bytes, profile, 0.25) + 120 s). The sender restarts
its "transfer" timer with it when the profile becomes known (the Accept), and
the receiver its hard bound (+ linger_s) when the image header arrives, in
each case only if it is longer than the configured value, so a deadline is
never brought forward. Until then the configured value applies.
"""
from __future__ import annotations

import logging
import math
from dataclasses import dataclass

from hf_dsstv.modem.frames import frame_seconds
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.transfer import ImageHeader, estimate_airtime_s

log = logging.getLogger(__name__)

SPEC_CONNECT_WAIT_S = 8.0


@dataclass(frozen=True)
class ArqTimings:
    """Concrete timer values (seconds) derived from an ArqConfig."""
    frame_s: float
    connect_wait_s: float
    silence_s: float
    ack_wait_s: float
    linger_s: float
    idle_s: float
    pending_s: float


@dataclass(frozen=True)
class ArqConfig:
    connect_attempts: int = 6
    connect_wait_s: float | None = None
    burst_frames: int = 8
    ack_wait_s: float | None = None
    silence_s: float | None = None
    max_missed_acks: int = 3
    transfer_timeout_s: float = 600.0
    margin_packets: int = 4
    rx_latency_s: float = 3.5  # 68-symbol frame (was 3.0 for 58 symbols), see module docstring
    rx_latency_single_s: float = 2.5  # single frame after silence (connect wait only)
    turnaround_s: float = 1.0
    max_burst_frames: int = 48
    pending_s: float = 50.0
    linger_s: float | None = None
    idle_s: float | None = None
    # effective transfer timeout = max(transfer_timeout_s,
    #   timeout_airtime_factor * estimate_airtime_s(bytes, profile, timeout_redundancy)
    #   + timeout_margin_s)  (Task 8 fix round 1 ruling)
    timeout_airtime_factor: float = 2.5
    timeout_margin_s: float = 120.0
    timeout_redundancy: float = 0.25

    def transfer_timeout_for(self, n_bytes: int, header: ImageHeader) -> float:
        """Effective transfer timeout for a picture of ``n_bytes`` sent with
        ``header.profile_id``: it scales with the estimated airtime and is never
        below ``transfer_timeout_s``. Always finite; an unusable header (bad
        profile, size) gives ``transfer_timeout_s``."""
        base = float(self.transfer_timeout_s)
        try:
            est = estimate_airtime_s(int(n_bytes), header, self.timeout_redundancy)
        except (ValueError, TypeError, OverflowError):
            return base
        v = self.timeout_airtime_factor * est + self.timeout_margin_s
        return max(base, v) if math.isfinite(v) else base

    def __post_init__(self) -> None:
        for name in ("connect_attempts", "burst_frames", "max_missed_acks", "max_burst_frames"):
            if int(getattr(self, name)) < 1:
                raise ValueError(f"{name} must be at least 1")
        if self.margin_packets < 0:
            raise ValueError("margin_packets must be >= 0")
        for name in ("transfer_timeout_s", "pending_s"):
            v = getattr(self, name)
            if not (v > 0 and math.isfinite(v)):  # the only overall bound must be finite
                raise ValueError(f"{name} must be positive and finite")
        for name in ("timeout_airtime_factor", "timeout_margin_s"):
            v = getattr(self, name)
            if not (v >= 0 and math.isfinite(v)):
                raise ValueError(f"{name} must be >= 0 and finite")
        if not 0 <= self.timeout_redundancy <= 1:
            raise ValueError("timeout_redundancy must be in [0, 1]")
        for name in ("rx_latency_s", "rx_latency_single_s", "turnaround_s"):
            if not getattr(self, name) >= 0:
                raise ValueError(f"{name} must be >= 0")
        for name in ("connect_wait_s", "ack_wait_s", "silence_s", "linger_s", "idle_s"):
            v = getattr(self, name)
            if v is not None and not (v > 0 and math.isfinite(v)):
                raise ValueError(f"{name} must be positive")

    def resolved(self) -> ArqTimings:
        f = frame_seconds(PROFILES["ROBUST"])
        lat, turn = self.rx_latency_s, self.turnaround_s
        if self.connect_wait_s is not None:
            connect = float(self.connect_wait_s)
        else:
            derived = f + 2 * self.rx_latency_single_s + turn
            connect = max(SPEC_CONNECT_WAIT_S, derived)
            if derived > SPEC_CONNECT_WAIT_S:
                log.debug("connect wait %.2f s exceeds the spec's %.1f s (frame %.3f s)",
                          connect, SPEC_CONNECT_WAIT_S, f)
        silence = float(self.silence_s) if self.silence_s is not None else 3 * f + 2.5
        ack = float(self.ack_wait_s) if self.ack_wait_s is not None else silence + 2 * lat + turn
        linger = float(self.linger_s) if self.linger_s is not None else 2 * ack + 2 * f
        idle = (float(self.idle_s) if self.idle_s is not None
                else max(60.0, self.max_missed_acks * (ack + 2 * f + turn)))
        return ArqTimings(f, connect, silence, ack, linger, idle, float(self.pending_s))
