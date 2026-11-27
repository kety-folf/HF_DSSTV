import socket
import threading
import time

import pytest

from hf_dsstv.rig.base import RigError
from hf_dsstv.rig.hamlib import HamlibRig


class _FakeRigctld:
    def __init__(self, ptt_reply="RPRT 0", mute_reconnects=False):
        self.ptt_reply = ptt_reply
        self.mute_reconnects = mute_reconnects
        self.commands = []
        self.connections = 0
        self.sock = socket.socket()
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(4)
        self.port = self.sock.getsockname()[1]
        self.client = None
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self):
        while True:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                return
            self.connections += 1
            self.client = conn
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()

    def _handle(self, conn):
        f = conn.makefile("rwb")
        try:
            for raw in f:
                cmd = raw.decode().strip()
                self.commands.append(cmd)
                if self.mute_reconnects and self.connections > 1:
                    continue
                if cmd.startswith("T "):
                    out = self.ptt_reply + "\n"
                elif cmd == "f":
                    out = "14071000\n"
                elif cmd.startswith("F "):
                    out = "RPRT 0\n"
                elif cmd == "m":
                    out = "USB\n2400\n"
                else:
                    out = "RPRT -11\n"
                f.write(out.encode())
                f.flush()
        except OSError:
            pass

    def stop(self):
        self.sock.close()


def test_commands():
    srv = _FakeRigctld()
    rig = HamlibRig(port=srv.port)
    rig.ptt(True)
    rig.ptt(False)
    assert rig.get_freq() == 14071000.0
    rig.set_freq(7071000)
    assert rig.get_mode() == "USB"
    # passband line consumed: the next query still parses correctly
    assert rig.get_freq() == 14071000.0
    assert srv.commands[:4] == ["T 1", "T 0", "f", "F 7071000"]
    assert rig.name == "hamlib"
    rig.close()
    srv.stop()


def test_rprt_error_raises():
    srv = _FakeRigctld(ptt_reply="RPRT -1")
    rig = HamlibRig(port=srv.port)
    with pytest.raises(RigError, match="hamlib"):
        rig.ptt(True)
    rig.close()
    srv.stop()


def test_connection_refused_fast():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    t0 = time.monotonic()
    with pytest.raises(RigError, match="rigctld"):
        rig = HamlibRig(port=port)
        rig.get_freq()
    assert time.monotonic() - t0 < 3.0


def test_reconnects_once_after_broken_connection():
    srv = _FakeRigctld()
    rig = HamlibRig(port=srv.port)
    assert rig.get_freq() == 14071000.0
    # server drops the connection
    srv.client.shutdown(socket.SHUT_RDWR)
    srv.client.close()
    time.sleep(0.05)
    assert rig.get_freq() == 14071000.0
    assert srv.connections == 2
    rig.close()
    srv.stop()


def _kill_client(srv):
    srv.client.shutdown(socket.SHUT_RDWR)
    srv.client.close()
    time.sleep(0.05)


def test_drop_between_key_and_unkey_release_gets_through():
    from hf_dsstv.rig.base import release_ptt

    srv = _FakeRigctld()
    rig = HamlibRig(port=srv.port)
    rig.ptt(True)
    _kill_client(srv)
    t0 = time.monotonic()
    release_ptt(rig)
    assert time.monotonic() - t0 < 5.0
    assert srv.connections == 2
    assert srv.commands[-1] == "T 0"
    rig.close()
    srv.stop()


def test_reconnect_that_never_answers_raises_rigerror():
    from hf_dsstv.rig.base import release_ptt

    srv = _FakeRigctld(mute_reconnects=True)
    rig = HamlibRig(port=srv.port)
    rig.ptt(True)
    _kill_client(srv)
    t0 = time.monotonic()
    with pytest.raises(RigError, match="hamlib"):
        release_ptt(rig)
    assert time.monotonic() - t0 < 10.0
    assert rig._sock is None  # socket closed, no pending reply left behind
    rig.close()
    srv.stop()
