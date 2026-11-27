"""flrig XML-RPC backend."""
from __future__ import annotations

import http.client
import xmlrpc.client
from xml.parsers.expat import ExpatError

from hf_dsstv.rig.base import NET_TIMEOUT_S, RigError


class _TimeoutTransport(xmlrpc.client.Transport):
    def make_connection(self, host):
        conn = super().make_connection(host)
        conn.timeout = NET_TIMEOUT_S
        return conn


class FlrigRig:
    name = "flrig"

    def __init__(self, host: str = "127.0.0.1", port: int = 12345):
        self.host = host
        self.port = port
        self._proxy = xmlrpc.client.ServerProxy(
            f"http://{host}:{port}/RPC2", transport=_TimeoutTransport(), allow_none=True
        )

    def _call(self, what: str, method: str, *args):
        try:
            return getattr(self._proxy, method)(*args)
        except (OSError, http.client.HTTPException) as e:
            raise RigError(
                f"flrig not reachable at {self.host}:{self.port} — is flrig running? ({what}: {e})"
            ) from e
        except (xmlrpc.client.Error, ExpatError, ValueError, TypeError) as e:
            raise RigError(f"flrig {what} failed at {self.host}:{self.port}: {e}") from e

    def ptt(self, on: bool) -> None:
        self._call("set PTT", "rig.set_ptt", 1 if on else 0)

    def get_freq(self) -> float | None:
        v = self._call("get frequency", "rig.get_vfo")
        try:
            return float(v)
        except (TypeError, ValueError) as e:
            raise RigError(f"flrig returned a bad frequency {v!r}") from e

    def set_freq(self, hz: float) -> None:
        self._call("set frequency", "rig.set_vfo", float(hz))

    def get_mode(self) -> str | None:
        v = self._call("get mode", "rig.get_mode")
        return str(v) if v is not None else None

    def close(self) -> None:
        try:
            self._proxy("close")()
        except Exception:
            pass
