"""Hamlib rigctld TCP backend (newline protocol, persistent connection)."""
from __future__ import annotations

import socket

from hf_dsstv.rig.base import NET_TIMEOUT_S, RigError


class _Broken(Exception):
    pass


class HamlibRig:
    name = "hamlib"

    def __init__(self, host: str = "127.0.0.1", port: int = 4532):
        self.host = host
        self.port = port
        self._sock: socket.socket | None = None
        self._file = None

    def _where(self) -> str:
        return f"rigctld at {self.host}:{self.port}"

    def _connect(self) -> None:
        self._drop()
        try:
            s = socket.create_connection((self.host, self.port), timeout=NET_TIMEOUT_S)
        except OSError as e:
            raise RigError(f"hamlib: {self._where()} not reachable — is rigctld running? ({e})") from e
        s.settimeout(NET_TIMEOUT_S)
        self._sock = s
        self._file = s.makefile("rwb")

    def _drop(self) -> None:
        for obj in (self._file, self._sock):
            if obj is not None:
                try:
                    obj.close()
                except OSError:
                    pass
        self._sock = None
        self._file = None

    def _exchange(self, cmd: str, nlines: int) -> list[str]:
        f = self._file
        try:
            f.write((cmd + "\n").encode())
            f.flush()
            lines = []
            for _ in range(nlines):
                raw = f.readline()
                if not raw:
                    raise _Broken()
                lines.append(raw.decode(errors="replace").strip())
            return lines
        except (BrokenPipeError, ConnectionError, _Broken) as e:
            raise _Broken() from e

    def _cmd(self, cmd: str, nlines: int = 1) -> list[str]:
        if self._sock is None:
            self._connect()
        try:
            return self._exchange(cmd, nlines)
        except _Broken:
            pass
        except OSError as e:  # timeouts etc.
            self._drop()
            raise RigError(f"hamlib: '{cmd}' to {self._where()} failed: {e}") from e
        # Reconnect once and resend. Resending any command (T 1 included) is
        # acceptable: the caller asked for that state anyway.
        self._connect()
        try:
            return self._exchange(cmd, nlines)
        except (_Broken, OSError) as e:
            self._drop()
            raise RigError(
                f"hamlib: connection to {self._where()} lost during '{cmd}' (after reconnect): {e}"
            ) from e

    def _expect_ok(self, cmd: str) -> None:
        (reply,) = self._cmd(cmd)
        if reply != "RPRT 0":
            raise RigError(f"hamlib: {self._where()} rejected '{cmd}' ({reply})")

    def ptt(self, on: bool) -> None:
        self._expect_ok("T 1" if on else "T 0")

    def get_freq(self) -> float | None:
        (line,) = self._cmd("f")
        if line.startswith("RPRT"):
            raise RigError(f"hamlib: {self._where()} rejected 'f' ({line})")
        try:
            return float(line)
        except ValueError as e:
            raise RigError(f"hamlib: bad frequency reply {line!r} from {self._where()}") from e

    def set_freq(self, hz: float) -> None:
        self._expect_ok(f"F {int(round(hz))}")

    def get_mode(self) -> str | None:
        (line,) = self._cmd("m")
        if line.startswith("RPRT"):
            raise RigError(f"hamlib: {self._where()} rejected 'm' ({line})")
        # Consume the passband line separately: an RPRT error to 'm' is a
        # single line, so reading two lines up front would block to timeout.
        self._cmd_read_line("m")
        return line

    def _cmd_read_line(self, cmd: str) -> str:
        try:
            raw = self._file.readline()
        except OSError as e:
            self._drop()
            raise RigError(f"hamlib: '{cmd}' to {self._where()} failed: {e}") from e
        if not raw:
            self._drop()
            raise RigError(f"hamlib: connection to {self._where()} lost during '{cmd}'")
        return raw.decode(errors="replace").strip()

    def close(self) -> None:
        self._drop()
