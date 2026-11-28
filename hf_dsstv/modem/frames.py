"""Frame layer for HF_DSSTV: building frames and the streaming frame receiver.

Transmit (build_frame)
    payload bytes (MSB first) -> LDPC encode each codeword -> concatenate ->
    interleave (whole frame) -> XOR with WHITENING_PRBS -> modulate_frame.

    Whitening: the DVB-S energy-dispersal PRBS, generator 1 + x^14 + x^15,
    register (bits 1..15) loaded with 100101010000000 at the start of every
    frame; output bit = r14 XOR r15, fed back into r1. The first
    codewords_per_frame * 672 output bits are XORed onto the interleaved coded
    bits. Without it structured payloads (fountain padding, zero-filled
    packets) map whole symbols to one constellation point and line the
    carriers up into large peaks.

Receive (FrameReceiver)
    feed() converts the audio to complex baseband (sync.Baseband, input NaN /
    inf replaced by 0) and scans it with the pilot-comb metric (sync) in
    blocks of SEARCH_BLOCK candidate positions. At the first position where
    the smoothed metric reaches PILOT_THRESHOLD it takes the maximum of the
    raw comb correlation |Q| over the next REFINE_SPAN positions and the
    flat-top centre around it. The comb repeats every 3 symbols, so the
    candidates are that centre and its +/-1, +/-2 x 3-symbol aliases, ranked
    by |Q| (relative) + Schmidl-Cox metric; up to MAX_TRIES of them (plus up
    to MAX_TRIES around the expected start, below) are demodulated (ofdm_rx.demodulate) once the whole frame is buffered, best
    first, until one decodes.

    REFINE_SPAN reaches into the next frame(s), and raw |Q| scales with the
    signal power, so under fading a stronger later frame's comb alias could
    win the maximum and the frame that caused the crossing would never be
    tried. The maximum is therefore only taken on the crossing's comb grid:
    positions within GRID_HALF of k0 + j * PILOT_LAG, k0 = the |Q| peak in
    the first PILOT_LAG positions after the crossing (that period holds one
    comb point of the frame that crossed; the crossing itself can be an
    onset artefact off the grid, after silence). A following frame sits 68
    symbols later (2 mod 3), the one after 136 (1 mod 3), so their aliases
    are 1-2 symbols off this grid. Under fading the coherent |Q| of one of the
    frame's own aliases 3+ spacings away can also win (pair phases drift);
    for frames sent back to back that is avoided by also looking at the
    exact expected start after the last decoded frame (last start + m *
    FRAME_SAMPLES): if the metric crosses the threshold within one symbol of
    it (_expected_centre), that point and its aliases are tried first and
    the normal candidates after them. A comb point at the expected start
    does not prove the expected frame is there (after a gap of a fractional
    number of frames it can be an alias of a new transmission), so the
    normal candidates are always kept and the normal centre alone decides
    the skip after a failed detection.

    LLR signs are flipped where the PRBS bit is 1, the LLRs are
    deinterleaved, split per codeword and LDPC decoded.

    A candidate is dropped when its header does not decode (decode_header ->
    None, which includes profile id 3 and non-finite values) or fails the
    demodulator's plausibility checks. A frame in which NO codeword converges
    is dropped too: the 4-bit header passes by chance on ~1% of mis-timed
    candidates, so an all-failed frame is far more likely a false detection
    than a frame (and carries nothing for the link layer); dropping it also
    keeps the search from skipping the following frame span. Frames with at
    least one good codeword are returned with None for the codewords that did
    not converge.

    Former layout: FrameReceiver(pilot_spacing=5) runs the same search with
    the spacing-5 comb and the 58-symbol frame length (see _geometry), for
    experiments and comparisons only; the constants named here are those of
    the default spacing 3.

    Every decision depends only on the absolute sample numbers and the audio,
    never on the chunking, so any chunk size gives identical results. After a
    frame is decoded the search resumes one symbol before its end (so frames
    sent back to back are both found); after a failed detection it resumes
    past the detection's aliases. A frame is never returned twice (a decoded
    frame must start more than half a frame after the previous one). Audio
    older than KEEP samples (two alias spacings + margin) before the search
    position is discarded; detection needs LOOKAHEAD samples after the search
    position, so the buffer peaks at about 2.3 frames (~8.2 s of audio), and the
    detection latency is about one frame after the frame's end.

    flush() pushes the filter tail and zero padding through, decodes frames
    that are complete in the real input (through the last pilot symbol),
    discards partial ones, and resets the receiver; sample numbers then
    restart at 0.
"""
from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache

import numpy as np

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.interleave import deinterleave, interleave
from hf_dsstv.modem.ldpc import LdpcCode
from hf_dsstv.modem.ofdm_rx import EARLY, demodulate
from hf_dsstv.modem.ofdm_tx import _bins, modulate_frame
from hf_dsstv.modem.params import (
    DEFAULT_CENTER_HZ, FRAME_SAMPLES, FRAME_SYMBOLS, FS, LDPC_N, NCP, NSYM, PILOT_SPACING,
    Profile, frame_samples, frame_symbols,
)
from hf_dsstv.modem.sync import (
    ALIASES, LP_DELAY, PILOT_LAG, PILOT_SPAN, PILOT_THRESHOLD, REFINE_SPAN, SMOOTH, Baseband,
    comb, flat_top_centre, pilot_metric, pilot_metric_for, q_at, refine_span, sc_at,
    smooth_abs, smoothed,
)


@dataclass
class DecodedFrame:
    profile: Profile
    frame_class: FrameClass
    payloads: list[bytes | None]
    snr_db: float
    freq_offset_hz: float
    start_sample: int
    cells: np.ndarray | None = None  # equalised data cells (for display only)


def whitening_prbs(n: int) -> np.ndarray:
    """First n bits of the DVB-S PRBS 1 + x^14 + x^15, init 100101010000000."""
    reg = [1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0]  # r1 .. r15
    out = np.empty(n, dtype=np.uint8)
    for i in range(n):
        b = reg[13] ^ reg[14]
        out[i] = b
        reg = [b] + reg[:-1]
    return out


WHITENING_PRBS = whitening_prbs(5 * LDPC_N)  # longest frame: QAM32, 5 codewords
WHITENING_PRBS.setflags(write=False)


@lru_cache(maxsize=None)
def _code(rate: str) -> LdpcCode:
    return LdpcCode(rate)


def frame_coded_bits(profile: Profile, payloads: list[bytes]) -> np.ndarray:
    """Whitened, interleaved coded bits of one frame (codewords_per_frame * 672)."""
    if len(payloads) != profile.codewords_per_frame:
        raise ValueError(f"{profile.name} needs {profile.codewords_per_frame} payloads, got {len(payloads)}")
    code = _code(profile.ldpc_rate)
    cws = []
    for p in payloads:
        p = bytes(p)
        if len(p) != profile.info_bytes_per_codeword:
            raise ValueError(f"payload must be {profile.info_bytes_per_codeword} bytes, got {len(p)}")
        cws.append(code.encode(np.unpackbits(np.frombuffer(p, dtype=np.uint8))))
    coded = interleave(np.concatenate(cws))
    return (coded ^ WHITENING_PRBS[: len(coded)]).astype(np.uint8)


def build_frame(profile: Profile, frame_class: FrameClass, payloads: list[bytes],
                center_hz: float = DEFAULT_CENTER_HZ) -> np.ndarray:
    """float32 waveform of one frame carrying `payloads` (see module docstring)."""
    return modulate_frame(profile, frame_class, frame_coded_bits(profile, payloads), center_hz)


@lru_cache(maxsize=None)
def frame_seconds(profile: Profile) -> float:
    """Airtime of one built frame of `profile` (length of a built frame / FS).

    Session timers derive from this instead of a hard-coded figure; control
    frames are ROBUST, so pass PROFILES["ROBUST"] for them.
    """
    zeros = [bytes(profile.info_bytes_per_codeword)] * profile.codewords_per_frame
    return len(build_frame(profile, FrameClass.CONTROL, zeros)) / FS


SEARCH_BLOCK = 4 * NSYM
KEEP_MARGIN = 256  # samples a candidate needs before its FFT window
KEEP = max(-min(ALIASES), 0) * PILOT_LAG + 2 * KEEP_MARGIN  # kept before the search position
LOOKAHEAD = SEARCH_BLOCK + REFINE_SPAN + SMOOTH + PILOT_SPAN + max(ALIASES) * PILOT_LAG + NSYM
MAX_TRIES = 3  # alias candidates decoded per detection
# Half-width of the comb-grid windows the |Q| peak is searched in. Another
# frame's comb is 1 or 2 symbols off the grid (FRAME_SYMBOLS = 68 is 2 mod 3;
# frame after next: 1 mod 3; spacing 5: 58 is 3 mod 5, 116 is 1 mod 5), so
# half a symbol keeps it out.
GRID_HALF = NSYM // 2
WINDOW_TO_START = NCP - EARLY  # detected block-0 FFT-window start minus block-0 start (88)
NEED_AFTER_START = (FRAME_SYMBOLS - 1) * NSYM + NSYM + 160  # buffered past block-0 start before decoding
COMPLETE_SLACK = 8  # a frame is complete if real input reaches its last symbol end - slack
# zeros pushed through at flush() so the whole tail is searched and any
# candidate found there has its full frame span buffered
FLUSH_PAD = LOOKAHEAD + SEARCH_BLOCK + NEED_AFTER_START


@dataclass(frozen=True)
class _Geometry:
    """Layout-dependent receiver constants (the module constants are the default spacing 3)."""
    pilot_spacing: int
    metric: object  # sync pilot-comb metric function for the layout
    pilot_lag: int
    refine_span: int
    frame_symbols: int
    frame_samples: int
    keep: int
    lookahead: int
    need_after_start: int
    flush_pad: int


@lru_cache(maxsize=None)
def _geometry(pilot_spacing: int = PILOT_SPACING) -> _Geometry:
    """Receiver constants for a layout; the default spacing 3 reproduces the module constants.

    Spacing 5 (former layout, experiments): frame 58 symbols (58 mod 5 = 3,
    the frame after next 116 mod 5 = 1), so following frames are again 1-2
    symbols off the crossing's comb grid and GRID_HALF still keeps them out.
    """
    _, lag, span = comb(pilot_spacing)
    ref = refine_span(pilot_spacing)
    nsym = frame_symbols(pilot_spacing)
    keep = max(-min(ALIASES), 0) * lag + 2 * KEEP_MARGIN
    look = SEARCH_BLOCK + ref + SMOOTH + span + max(ALIASES) * lag + NSYM
    need = (nsym - 1) * NSYM + NSYM + 160
    g = _Geometry(pilot_spacing, pilot_metric_for(pilot_spacing), lag, ref, nsym,
                  frame_samples(pilot_spacing), keep, look, need, look + SEARCH_BLOCK + need)
    if pilot_spacing == PILOT_SPACING:
        assert (g.pilot_lag, g.refine_span, g.frame_symbols, g.frame_samples, g.keep,
                g.lookahead, g.need_after_start, g.flush_pad) == (
            PILOT_LAG, REFINE_SPAN, FRAME_SYMBOLS, FRAME_SAMPLES, KEEP, LOOKAHEAD,
            NEED_AFTER_START, FLUSH_PAD)
    return g


class FrameReceiver:
    """Streaming frame finder/decoder (see module docstring).

    pilot_spacing selects the frame layout it looks for (params.symbol_layout):
    3, the on-air layout (default), or 5, the former layout (experiments and
    comparisons only; nothing in the station uses it). A
    receiver finds one layout only: its pilot comb has that lag and does not
    respond to the other layout's pilots (see sync.comb). Decoded frames carry
    the profile with that spacing (the header does not say which).
    """

    def __init__(self, center_hz: float = DEFAULT_CENTER_HZ,
                 pilot_spacing: int = PILOT_SPACING):
        _bins(center_hz)  # validates the centre frequency
        self.center_hz = float(center_hz)
        self.pilot_spacing = int(pilot_spacing)
        self._g = _geometry(self.pilot_spacing)
        self._reset()

    def _reset(self) -> None:
        self._bb = Baseband(self.center_hz)
        self._buf = np.zeros(0, dtype=np.complex128)
        self._buf0 = -LP_DELAY  # input sample number of _buf[0]
        self._pos = 0  # next candidate start position to test
        self._pending = None  # cached detection for the current _pos
        self._last_start = -10 * self._g.frame_samples

    def buffered_samples(self) -> int:
        return len(self._buf)

    def feed(self, samples: np.ndarray) -> list[DecodedFrame]:
        x = np.asarray(samples, dtype=np.float64).ravel()
        if x.size == 0:
            return []
        x = np.where(np.isfinite(x), x, 0.0)
        self._append(self._bb.process(x))
        return self._run(None)

    def flush(self) -> list[DecodedFrame]:
        real_end = self._bb.n_in
        self._append(self._bb.process(np.zeros(LP_DELAY + self._g.flush_pad)))
        out = self._run(real_end)
        self._reset()
        return out

    # internals ---------------------------------------------------------
    def _append(self, y: np.ndarray) -> None:
        self._buf = np.concatenate([self._buf, y]) if len(self._buf) else y

    def _trim(self) -> None:
        cut = self._pos - self._g.keep - self._buf0
        if cut > 0:
            self._buf = self._buf[cut:]
            self._buf0 += cut

    def _run(self, real_end: int | None) -> list[DecodedFrame]:
        out: list[DecodedFrame] = []
        while True:
            end = self._buf0 + len(self._buf)
            d0 = self._pos
            if real_end is not None and d0 >= real_end:
                break
            if d0 + self._g.lookahead > end:
                break
            if self._pending is not None and self._pending[0] == d0:
                cand = self._pending
            else:
                cand = self._detect(d0)
                if cand is None:
                    self._pos = d0 + SEARCH_BLOCK
                    self._trim()
                    continue
                self._pending = cand
            _, d1, dstar, tries = cand
            if tries and max(c for c, _ in tries) - WINDOW_TO_START + self._g.need_after_start > end:
                break  # wait for the rest of the frame
            self._pending = None
            frame = None
            for c, p in tries:
                complete = (real_end is None
                            or c - WINDOW_TO_START + self._g.frame_symbols * NSYM - COMPLETE_SLACK <= real_end)
                if complete:
                    frame = self._decode(c, p)
                if frame is not None and frame.start_sample > self._last_start + self._g.frame_samples // 2:
                    break
                frame = None
            if frame is not None:
                out.append(frame)
                self._last_start = frame.start_sample
                self._pos = max(d1 + 1, frame.start_sample + self._g.frame_samples - NSYM)
            else:  # skip this detection and its comb aliases
                self._pos = max(d1 + 1, int(np.floor(dstar)) + max(ALIASES) * self._g.pilot_lag + 200)
            self._trim()
        return out

    def _detect(self, d0: int):
        """Pilot-comb detection in [d0, d0 + SEARCH_BLOCK); None if nothing crosses.

        Returns (d0, first crossing, flat-top centre, [(candidate, P_sc), ...])
        with the alias candidates ordered by pilot + SC metric, best first.
        """
        b0 = self._buf0
        m, _ = smoothed(self._g.metric, self._buf, d0 - b0, SEARCH_BLOCK)
        hits = np.flatnonzero(m >= PILOT_THRESHOLD)
        if hits.size == 0:
            return None
        d1 = d0 + int(hits[0])
        # Peak = max of the raw |Q| (it grows with the number of valid pilot
        # pairs, so the true position beats its aliases even next to
        # silence), then the flat-top centre of the normalised metric around
        # it. The max is only taken on the comb grid of the crossing
        # (k0 + j * PILOT_LAG, +/- GRID_HALF): REFINE_SPAN reaches into the
        # following frames, whose aliases are off that grid, and raw |Q|
        # scales with the signal power, so under fading a stronger later
        # frame would otherwise win.
        mr, q = smoothed(self._g.metric, self._buf, d1 - b0, self._g.refine_span)
        sq = smooth_abs(q)
        k0 = int(np.argmax(sq[:self._g.pilot_lag]))
        on_grid = (np.arange(len(sq)) - k0 + GRID_HALF) % self._g.pilot_lag < 2 * GRID_HALF
        k = int(np.argmax(np.where(on_grid, sq, -1.0)))
        lo, hi = max(0, k - NSYM), min(len(mr), k + NSYM)
        dstar = d1 + lo + flat_top_centre(mr[lo:hi])[0]
        tries = self._alias_tries(dstar)
        # A loud tone after the frame (e.g. a CW ID) can win the raw-|Q| peak above
        # while the true frame has the best energy-normalised comb. Keep the raw
        # candidates first (unchanged behaviour) and add the normalised peak's
        # candidates after them, so the decoder can still find the frame.
        kn = int(np.argmax(np.where(on_grid, mr, -1.0)))
        lo_n, hi_n = max(0, kn - NSYM), min(len(mr), kn + NSYM)
        dstar_n = d1 + lo_n + flat_top_centre(mr[lo_n:hi_n])[0]
        if abs(dstar_n - dstar) > GRID_HALF:
            tries = tries + [t for t in self._alias_tries(dstar_n)
                             if all(abs(t[0] - c) > GRID_HALF for c, _ in tries)]
        # The expected back-to-back start (if any) is tried first; the normal
        # candidates follow, so a wrong E (e.g. on an alias of an unrelated
        # later transmission) never costs a frame. dstar (the normal search)
        # alone decides the skip after a failed detection.
        e = self._expected_centre(d0, d1)
        if e is not None:
            first = self._alias_tries(e)
            tries = first + [t for t in tries
                             if all(abs(t[0] - c) > GRID_HALF for c, _ in first)]
        return d0, d1, dstar, tries

    def _alias_tries(self, centre: float) -> list[tuple[float, complex]]:
        """centre and its ALIASES, ranked by pilot comb + Schmidl-Cox, best MAX_TRIES."""
        b0 = self._buf0
        cands = []
        for j in ALIASES:
            c = centre + j * self._g.pilot_lag
            if c - WINDOW_TO_START <= self._last_start + self._g.frame_samples // 2 or c - KEEP_MARGIN < b0:
                continue
            s, p = sc_at(self._buf, c - b0)
            cands.append((q_at(self._buf, c - b0, self.pilot_spacing), s, c, p))
        if not cands:
            return []
        qmax = max(t[0] for t in cands) or 1.0
        cands.sort(key=lambda t: -(t[0] / qmax + t[1]))  # pilot comb + Schmidl-Cox
        return [(c, p) for _, _, c, p in cands[:MAX_TRIES]]

    def _expected_centre(self, d0: int, d1: int) -> float | None:
        """Flat-top centre of a frame sent back to back after the last decoded one.

        Frames of one transmission follow each other at exactly FRAME_SAMPLES,
        so the next one's block-0 FFT window is expected at
        E = last_start + m * FRAME_SAMPLES + WINDOW_TO_START (m > 1 when frames
        in between were lost). Only the first E at or after the search
        position is tested, and only if it lies inside the refine span; it is
        returned when the smoothed pilot metric reaches PILOT_THRESHOLD within
        one symbol of it. That only shows that SOME comb point is there: for
        the frame expected at E no other alias of its own is that close, but
        when a new transmission starts after a gap that is not a whole number
        of frames, E can fall on one of its aliases. The result is therefore
        only a set of extra candidates tried before the normal ones (see
        _detect), never a replacement for them. It matters because under
        fading the coherent |Q| peak over the refine span can be one of the
        frame's own aliases 3+ spacings away, outside the +/-2 candidates.
        None: no comb point near E.
        """
        if self._last_start <= -self._g.frame_samples:  # nothing decoded since the reset
            return None
        b0 = self._buf0
        base = self._last_start + WINDOW_TO_START
        m = max(1, -(-(d0 - NSYM - base) // self._g.frame_samples))
        e = base + m * self._g.frame_samples
        if e + 2 * NSYM > d1 + self._g.refine_span or e - 2 * NSYM - SMOOTH < b0:
            return None
        s = e - 2 * NSYM
        mr, q = smoothed(self._g.metric, self._buf, s - b0, 4 * NSYM)
        if mr[NSYM:3 * NSYM].max() < PILOT_THRESHOLD:
            return None
        k = NSYM + int(np.argmax(smooth_abs(q)[NSYM:3 * NSYM]))
        lo, hi = k - NSYM, k + NSYM
        return s + lo + flat_top_centre(mr[lo:hi])[0]

    def _decode(self, centre: float, p: complex) -> DecodedFrame | None:
        res = demodulate(self._buf, centre - self._buf0, p, self.center_hz, self._buf0,
                         self.pilot_spacing)
        if res is None:
            return None
        prof = res.profile
        n = prof.codewords_per_frame * LDPC_N
        if len(res.llr) != n:
            return None
        llr = np.where(WHITENING_PRBS[:n] == 1, -res.llr, res.llr)
        llr = deinterleave(llr)
        code = _code(prof.ldpc_rate)
        payloads: list[bytes | None] = []
        for i in range(prof.codewords_per_frame):
            info, ok = code.decode(llr[i * LDPC_N:(i + 1) * LDPC_N])
            payloads.append(np.packbits(info).tobytes() if ok else None)
        if all(p is None for p in payloads):
            return None  # no codeword converged: treat as no frame (see module docstring)
        return DecodedFrame(prof, res.frame_class, payloads, res.snr_db, res.freq_offset_hz,
                            int(round(self._buf0 + res.start)), cells=res.cells)
