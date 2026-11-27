"""Serial-port RTS/DTR PTT backend (pyserial)."""
from __future__ import annotations

import serial

from hf_dsstv.rig.base import RigError


class SerialPttRig:
    name = "serial"

    def __init__(self, port: str, line: str = "RTS", invert: bool = False):
        line = line.upper()
        if line not in ("RTS", "DTR"):
            raise RigError(f"serial PTT: line must be RTS or DTR, not {line!r}")
        self.port = port
        self.line = line
        self.invert = invert
        # pyserial asserts RTS and DTR on open() unless preset, so create the
        # port unopened, preset both lines inactive (non-PTT line: False), open.
        ser = serial.Serial()
        try:
            ser.port = port
            ser.rts = invert if line == "RTS" else False
            ser.dtr = invert if line == "DTR" else False
            ser.open()
        except (serial.SerialException, OSError, ValueError) as e:
            raise RigError(f"serial PTT: cannot open {port}: {e}") from e
        self._ser = ser
        try:
            self._set(False)  # re-assert inactive after open
        except RigError:
            try:
                ser.close()
            except (serial.SerialException, OSError):
                pass
            raise

    def _set(self, keyed: bool) -> None:
        level = keyed != self.invert
        try:
            setattr(self._ser, self.line.lower(), level)
        except (serial.SerialException, OSError, ValueError) as e:
            raise RigError(f"serial PTT: setting {self.line} on {self.port} failed: {e}") from e

    def ptt(self, on: bool) -> None:
        self._set(bool(on))

    def get_freq(self) -> float | None:
        return None

    def set_freq(self, hz: float) -> None:
        pass

    def get_mode(self) -> str | None:
        return None

    def close(self) -> None:
        try:
            self._set(False)
        finally:
            try:
                self._ser.close()
            except (serial.SerialException, OSError) as e:
                raise RigError(f"serial PTT: closing {self.port} failed: {e}") from e
