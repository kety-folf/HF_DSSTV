"""Qt-free wrapper around the station: the window calls ``pump`` on a timer and
gets back the engine events; commands return an error string instead of raising,
so the UI can show it. Everything runs on the UI thread (no locks needed)."""
from __future__ import annotations


class StationController:
    def __init__(self, station) -> None:
        self.station = station

    def pump(self) -> list:
        """Advance the station one step and return the events it produced."""
        self.station.poll()
        return self.station.events()

    def send_broadcast(self, image_path: str, preset, quality: int,
                       profile: str | None = None) -> str | None:
        return self._command(self.station.send_broadcast, image_path, preset, quality, profile)

    def connect(self, callsign: str, image_path: str, preset, quality: int) -> str | None:
        return self._command(self.station.connect, callsign, image_path, preset, quality)

    def abort(self) -> str | None:
        return self._command(self.station.abort)

    def send_busy_anyway(self) -> str | None:
        return self._command(self.station.send_busy_anyway_once)

    def set_ignore_bandplan(self, on: bool) -> str | None:
        return self._command(self.station.set_ignore_bandplan, on)

    def estimate_broadcast_s(self, image_path: str, preset, quality: int,
                             profile: str | None = None) -> float | None:
        """Estimated on-air seconds for a broadcast, or None if it cannot be worked out
        (no station, unreadable picture). Never raises into Qt."""
        if self.station is None:
            return None
        try:
            return float(self.station.estimate_broadcast_s(image_path, preset, quality, profile))
        except Exception:
            return None

    @property
    def ignore_bandplan(self) -> bool:
        return bool(getattr(self.station, "ignore_bandplan", False))

    def accept(self) -> str | None:
        return self._command(self.station.accept_incoming)

    def decline(self) -> str | None:
        return self._command(self.station.decline_incoming)

    def session_summary(self) -> str:
        s = self.station.session
        if s is None:
            return "idle"
        role = self.station.role or "session"
        state = getattr(s, "state", None)
        return f"{role} {getattr(state, 'value', state) or ''}".strip()

    def close(self) -> None:
        self.station.close()

    @staticmethod
    def _command(fn, *args) -> str | None:
        try:
            fn(*args)
            return None
        except Exception as e:  # shown to the operator, never raised into Qt
            return f"{type(e).__name__}: {e}"
