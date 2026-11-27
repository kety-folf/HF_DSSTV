"""Run a Station live: sound card, rig, wall clock, printed one-line event log.

``run_station`` builds its parts through the module-level factories below
(``_make_audio``, ``_make_rig``, ``_make_clock``, ``_sleep``, ``_read_key``) so
tests can swap in MemoryAudio, a fake rig and a ManualClock and still exercise
the real loop, exit codes and un-keying (Ruling R24).

Exit codes: 0 done (or ``listen`` stopped); 1 bad config, rig or sound-card
error, or an internal error (one-line message on stderr); 2 the transfer
failed or ``max_s`` ran out; 3 blocked by a guard (band segment); 130
``send``/``connect`` interrupted with Ctrl+C.

PTT safety: Ctrl+C calls ``Station.abort()`` (audio stopped, un-keyed at once),
lets a pending Disconnect go out for a few seconds (a second Ctrl+C skips it),
and ``Station.close()`` un-keys again in ``finally`` on every way out,
exceptions included.
"""
from __future__ import annotations

import sys
import time
from dataclasses import replace
from pathlib import Path

import numpy as np

from hf_dsstv.audio.live import AudioError, SoundDeviceAudio, list_devices  # noqa: F401
from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.picture.compress import SizePreset
from hf_dsstv.rig import make_rig
from hf_dsstv.rig.base import RigError
from hf_dsstv.station import engine as E
from hf_dsstv.station.config import StationConfig, default_config_path
from hf_dsstv.station.engine import Station, load_busy_floor, save_busy_floor
from hf_dsstv.station.segments import load_segments

POLL_S = 0.05  # <= 100 ms: the engine's half-duplex mute margin assumes it
LEVEL_EVERY_S = 5.0  # listen: input level line
FLOOR_SAVE_EVERY_S = 60.0
ABORT_GRACE_S = 15.0  # after Ctrl+C: time allowed for a Disconnect over to go out
EXIT_OK, EXIT_ERROR, EXIT_FAILED, EXIT_BLOCKED, EXIT_ABORTED = 0, 1, 2, 3, 130
COMMANDS = ("listen", "send", "connect")
KEYS_HELP = ("keys: R relearn the noise floor, O send the next over despite the guards, "
             "A/D accept/decline an incoming call, Ctrl+C stop")
_RIG_BLOCKS = ("could not key", "transmit failed", "could not build", E.FREQ_READ_FAILED)
PTT_STUCK_MSG = ("the transmitter may still be keyed: un-key the radio by hand "
                 "(check the PTT / rig connection)")
# Task 4 carry-forward: pyserial clears both lines before and after open, but
# the Linux kernel can raise DTR/RTS for a few ms while the port opens.
SERIAL_LINUX_NOTE = ("note: on Linux the serial driver may raise DTR/RTS for a few ms when "
                     "the port opens, which can blip PTT; if your interface keys on that, "
                     "use flrig/hamlib (CAT) PTT or an interface that ignores it")


class WallClock:
    """The engine's Clock on real time (``time.monotonic``)."""

    def now(self) -> float:
        return time.monotonic()


def default_rx_dir() -> Path:
    """Where received pictures go when ``rx_dir`` is not set."""
    return Path.home() / "HF_DSSTV" / "received"


def effective_rx_dir(cfg: StationConfig) -> Path:
    return Path(cfg.rx_dir).expanduser() if cfg.rx_dir else default_rx_dir()


def default_state_path() -> Path:
    """Run-to-run station state (the busy detector's noise floor), next to the
    config file but never in it."""
    return default_config_path().parent / "state.json"


# ---------------------------------------------------------------- factories (tests patch these)
def _make_audio(cfg: StationConfig):
    return SoundDeviceAudio(cfg.audio_in, cfg.audio_out)


def _make_rig(cfg: StationConfig):
    return make_rig(cfg.rig)


def _make_clock():
    return WallClock()


def _sleep(s: float) -> None:
    time.sleep(s)


def _read_key() -> str | None:
    """A key pressed since the last call, lower-cased, or None (never blocks)."""
    try:
        if sys.platform == "win32":
            import msvcrt
            if msvcrt.kbhit():
                return msvcrt.getwch().lower()
            return None
        import select
        if sys.stdin is None or not sys.stdin.isatty():
            return None
        if select.select([sys.stdin], [], [], 0)[0]:
            return (sys.stdin.readline().strip()[:1] or "").lower() or None
    except (OSError, ValueError):
        return None
    return None


# ---------------------------------------------------------------- event text
def describe_event(ev) -> str | None:
    """One line for an engine event (None for events not worth a line)."""
    if isinstance(ev, E.SessionUpdate):
        return f"{ev.role} {ev.state}: {ev.detail}"
    if isinstance(ev, E.TxStarted):
        return f"TX {ev.kind}"
    if isinstance(ev, E.TxProgress):
        return f"{ev.to_call} has {ev.received}/{ev.needed} packets"
    if isinstance(ev, E.RxProgress):
        return f"receiving from {ev.from_call}: {ev.received}/{ev.needed} packets"
    if isinstance(ev, E.IncomingConnect):
        return f"incoming call from {ev.from_call}"
    if isinstance(ev, E.RxThumbnail):
        return f"thumbnail from {ev.from_call}"
    if isinstance(ev, E.RxImage):
        return f"picture from {ev.from_call} ({len(ev.webp)} bytes) saved as {ev.path}"
    if isinstance(ev, E.Blocked):
        return f"Blocked: {ev.reason}"
    if isinstance(ev, E.RigProblem):
        return f"RigProblem: {ev.message}"
    if isinstance(ev, E.BusyWarning):
        return (f"channel busy for {ev.busy_for_s:.0f} s; if the band noise has risen, "
                "press R to relearn the noise floor (O sends the next over anyway)")
    if isinstance(ev, E.Log):
        return ev.msg
    return None  # TxFinished


class _Meter:
    """AudioPort wrapper that measures the input level for the listen log."""

    def __init__(self, audio):
        self.audio = audio
        self._sum = 0.0
        self._n = 0
        self._peak = 0.0

    def read(self):
        x = self.audio.read()
        a = np.asarray(x, dtype=np.float64)
        if a.size:
            a = a[np.isfinite(a)]
            self._sum += float(np.sum(a * a))
            self._n += a.size
            self._peak = max(self._peak, float(np.max(np.abs(a))) if a.size else 0.0)
        return x

    def take(self) -> tuple[float, float] | None:
        """(rms dBFS, peak dBFS) since the last take, or None without audio."""
        if not self._n:
            return None
        rms = (self._sum / self._n) ** 0.5
        out = (20 * np.log10(max(rms, 1e-10)), 20 * np.log10(max(self._peak, 1e-10)))
        self._sum, self._n, self._peak = 0.0, 0, 0.0
        return out

    def play(self, x):
        self.audio.play(x)

    def is_playing(self):
        return self.audio.is_playing()

    def stop(self):
        self.audio.stop()


def _out(msg: str) -> None:
    print(msg, flush=True)


def _err(msg: str) -> None:
    print(f"error: {' '.join(str(msg).split())}", file=sys.stderr, flush=True)


# ---------------------------------------------------------------- run
def run_station(cfg: StationConfig, command: str, *, image: str | None = None,
                callsign: str | None = None, preset: SizePreset = SizePreset.QVGA,
                quality: int = 60, seconds: float | None = None, max_s: float | None = None,
                state_path: Path | None = None) -> int:
    """Run ``listen``, ``send`` (broadcast ``image``) or ``connect`` (send
    ``image`` to ``callsign``) on the live station; returns the exit code."""
    if command not in COMMANDS:
        raise ValueError(f"unknown station command {command!r}")
    if command in ("send", "connect"):
        if not cfg.callsign:
            _err("set your callsign first: python -m hf_dsstv.tools config --set callsign=YOURCALL")
            return EXIT_ERROR
        if not image or not Path(image).is_file():
            _err(f"picture not found: {image}")
            return EXIT_ERROR
    their = None
    if command == "connect":
        try:
            their = normalize_callsign(callsign or "")
        except ValueError as e:
            _err(f"callsign to connect to: {e}")
            return EXIT_ERROR
    try:
        segments = load_segments(Path(cfg.segments_file) if cfg.segments_file else None)
    except Exception as e:
        _err(f"cannot read the segments file {cfg.segments_file or '(packaged)'}: "
             f"{type(e).__name__}: {e}")
        return EXIT_ERROR
    cfg = replace(cfg, rx_dir=str(effective_rx_dir(cfg)))
    state_path = Path(state_path) if state_path is not None else default_state_path()

    rig = audio = station = None
    if cfg.rig.backend.lower() == "serial" and sys.platform.startswith("linux"):
        _out(SERIAL_LINUX_NOTE)
    try:
        try:
            rig = _make_rig(cfg)
        except (RigError, OSError, ValueError) as e:
            _err(f"rig: {e}")
            return EXIT_ERROR
        try:
            audio = _make_audio(cfg)
        except (AudioError, OSError, ValueError) as e:
            _err(str(e))
            return EXIT_ERROR
        meter = _Meter(audio)
        clock = _make_clock()
        floor = load_busy_floor(state_path)
        station = Station(cfg, meter, rig, clock, segments, busy_floor_db=floor)
        _out(f"station {cfg.callsign or '(no callsign: receive only)'}, rig {rig.name}, "
             f"pictures saved to {cfg.rx_dir}")
        if floor is not None:
            _out(f"busy detector: restored the noise floor from {state_path}")
        _out(KEYS_HELP)
        return _Run(station, meter, clock, command, their, image, preset, quality,
                    seconds, max_s, state_path).loop()
    except KeyboardInterrupt:  # outside the loop's own handling (e.g. while starting)
        return EXIT_OK if command == "listen" else EXIT_ABORTED
    except Exception as e:
        _err(f"internal error: {type(e).__name__}: {e}")
        return EXIT_ERROR
    finally:
        _shutdown(station, audio, rig, state_path)


def _shutdown(station, audio, rig, state_path: Path) -> None:
    """Un-key (repeated if a Ctrl+C interrupts it), persist the floor, close."""
    for _ in range(3):
        try:
            if station is not None:
                station.close()
            break
        except KeyboardInterrupt:
            continue
        except Exception as e:
            _err(f"could not release the transmitter: {e}")
            break
    if station is not None:
        # close() never raises: a failed un-key is only an event, so show it here
        try:
            for ev in station.events():
                if isinstance(ev, E.RigProblem):
                    _err(ev.message)
            if station.ptt_stuck:
                _err(PTT_STUCK_MSG)
        except Exception as e:
            _err(f"could not check the transmitter state: {e}")
        _save_floor(station, state_path)
    for part in (audio, rig):
        if part is None or not hasattr(part, "close"):  # the AudioPort protocol has no close
            continue
        try:
            part.close()
        except Exception as e:
            _err(f"closing {getattr(part, 'name', type(part).__name__)}: {e}")


def _save_floor(station: Station, path: Path) -> None:
    try:
        save_busy_floor(path, station.busy_floor_db())  # writes only a finite floor
    except OSError as e:
        _err(f"could not save the noise floor to {path}: {e}")


class _Run:
    def __init__(self, station: Station, meter: _Meter, clock, command, their, image, preset,
                 quality, seconds, max_s, state_path):
        self.st, self.meter, self.clock = station, meter, clock
        self.command, self.their, self.image = command, their, image
        self.preset, self.quality = preset, quality
        self.seconds, self.max_s, self.state_path = seconds, max_s, state_path
        self.t0 = clock.now()
        self.final_state: str | None = None
        self.guard_block: str | None = None
        self.rig_block: str | None = None
        self.shown: set[str] = set()

    def now(self) -> float:
        return self.clock.now() - self.t0

    def say(self, text: str) -> None:
        _out(f"{self.now():7.1f} s  {text}")

    def loop(self) -> int:
        st = self.st
        try:
            if self.command == "send":
                st.send_broadcast(self.image, self.preset, self.quality)
            elif self.command == "connect":
                st.connect(self.their, self.image, self.preset, self.quality)
        except (ValueError, OSError, RuntimeError) as e:
            self.drain()
            _err(str(e))
            return EXIT_ERROR
        next_level = LEVEL_EVERY_S
        next_save = FLOOR_SAVE_EVERY_S
        try:
            while True:
                self.keys()
                st.poll()
                self.drain()
                t = self.now()
                if self.command != "listen" and st.session is None:
                    return self.result()
                if self.command == "listen" and self.seconds is not None and t >= self.seconds:
                    return EXIT_OK
                if self.max_s is not None and t >= self.max_s:
                    self.say(f"stopping: time limit of {self.max_s:g} s reached")
                    self.stop()
                    return EXIT_FAILED
                if self.command == "listen" and t >= next_level:
                    next_level = t + LEVEL_EVERY_S
                    self.level()
                if t >= next_save:
                    next_save = t + FLOOR_SAVE_EVERY_S
                    _save_floor(st, self.state_path)
                _sleep(POLL_S)
        except KeyboardInterrupt:
            self.say("Ctrl+C: aborting" if st.session is not None else "Ctrl+C: stopping")
            self.stop()
            return EXIT_OK if self.command == "listen" else EXIT_ABORTED

    def stop(self) -> None:
        """Abort (un-keys at once), then give a Disconnect over time to go out."""
        st = self.st
        st.abort()
        self.drain()
        if st.session is None:
            return
        self.say("sending the disconnect (Ctrl+C again to skip)")
        end = self.clock.now() + ABORT_GRACE_S
        try:
            while st.session is not None and self.clock.now() < end:
                st.poll()
                self.drain()
                _sleep(POLL_S)
        except KeyboardInterrupt:
            self.say("disconnect skipped")

    def keys(self) -> None:
        k = _read_key()
        if not k:
            return
        st = self.st
        if k == "r":
            st.reseed_busy()
        elif k == "o":
            st.override_guards_once()
        elif k == "a":
            st.accept_incoming()
        elif k == "d":
            st.decline_incoming()

    def level(self) -> None:
        m = self.meter.take()
        d = self.st.busy_detector
        if m is None:
            self.say("input: no audio from the sound card")
            return
        rms, peak = m
        text = f"input {rms:.1f} dBFS rms, peak {peak:.1f} dBFS"
        if peak > -1.0:
            text += " (clipping: turn the receive audio down)"
        if not d.ready():
            text += "; learning the noise floor"
        else:
            over = d.abs_level_db()
            text += (f"; band {over:+.1f} dB over the floor, in-band {d.level_db():+.1f} dB, "
                     f"{'busy' if d.is_busy() else 'clear'}")
        self.say(text)

    def drain(self) -> None:
        mine = {"send": "broadcast", "connect": "sender"}.get(self.command)
        for ev in self.st.events():
            if isinstance(ev, E.SessionUpdate) and ev.role == mine:
                self.final_state = ev.state
            elif isinstance(ev, E.Blocked) and ev.reason != "channel busy":
                if ev.reason.startswith(_RIG_BLOCKS):
                    self.rig_block = ev.reason
                else:
                    self.guard_block = ev.reason
            elif isinstance(ev, E.IncomingConnect) and not self.st.cfg.auto_accept:
                self.say(f"incoming call from {ev.from_call}: press A to accept, D to decline")
                continue
            text = describe_event(ev)
            if text is None:
                continue
            if isinstance(ev, E.Log) and text.startswith("warning:"):
                if text in self.shown:
                    continue  # e.g. "no frequency readout" before every over with VOX
                self.shown.add(text)
            self.say(text)

    def result(self) -> int:
        if self.final_state == "DONE":
            return EXIT_OK
        if self.guard_block:
            return EXIT_BLOCKED
        if self.rig_block:
            return EXIT_ERROR
        return EXIT_FAILED
