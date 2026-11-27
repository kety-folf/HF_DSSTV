import threading
from xmlrpc.server import SimpleXMLRPCServer

import pytest

from hf_dsstv.rig.base import RigError
from hf_dsstv.rig.flrig import FlrigRig


class _FakeFlrig:
    def __init__(self):
        self.ptt_calls = []
        self.vfo_sets = []
        self.server = SimpleXMLRPCServer(("127.0.0.1", 0), logRequests=False, allow_none=True)
        self.server.register_function(self._set_ptt, "rig.set_ptt")
        self.server.register_function(lambda: "14071000", "rig.get_vfo")
        self.server.register_function(self._set_vfo, "rig.set_vfo")
        self.server.register_function(lambda: "USB", "rig.get_mode")
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def _set_ptt(self, v):
        self.ptt_calls.append(v)
        return 0

    def _set_vfo(self, hz):
        self.vfo_sets.append(hz)
        return 0

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture
def fake():
    f = _FakeFlrig()
    yield f
    try:
        f.stop()
    except Exception:
        pass


def test_ptt_freq_mode(fake):
    rig = FlrigRig(port=fake.port)
    rig.ptt(True)
    rig.ptt(False)
    assert fake.ptt_calls == [1, 0]
    assert rig.get_freq() == 14071000.0
    rig.set_freq(7071000.0)
    assert fake.vfo_sets == [7071000.0]
    assert rig.get_mode() == "USB"
    assert rig.name == "flrig"
    rig.close()


def test_stopped_server_raises_rigerror(fake):
    rig = FlrigRig(port=fake.port)
    fake.stop()
    with pytest.raises(RigError, match="flrig"):
        rig.get_freq()


def _garbage_server():
    import socket as _s

    srv = _s.socket()
    srv.bind(("127.0.0.1", 0))
    srv.listen(4)

    def serve():
        while True:
            try:
                c, _ = srv.accept()
            except OSError:
                return
            try:
                c.recv(65536)
                body = b"<<<not xml at all"
                c.sendall(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: "
                    + str(len(body)).encode() + b"\r\n\r\n" + body
                )
            finally:
                c.close()

    threading.Thread(target=serve, daemon=True).start()
    return srv


def test_garbage_response_is_rigerror():
    srv = _garbage_server()
    rig = FlrigRig(port=srv.getsockname()[1])
    with pytest.raises(RigError, match="flrig"):
        rig.get_freq()
    with pytest.raises(RigError, match="flrig"):
        rig.ptt(False)
    srv.close()


def test_drop_between_key_and_unkey(fake):
    import time
    from hf_dsstv.rig.base import release_ptt

    rig = FlrigRig(port=fake.port)
    rig.ptt(True)
    fake.stop()
    t0 = time.monotonic()
    with pytest.raises(RigError, match="flrig"):
        release_ptt(rig)
    assert time.monotonic() - t0 < 10.0
    assert fake.ptt_calls == [1]


def test_unkey_gets_through_after_server_restart():
    from hf_dsstv.rig.base import release_ptt

    first = _FakeFlrig()
    rig = FlrigRig(port=first.port)
    rig.ptt(True)
    port = first.port
    first.stop()
    second = _FakeFlrig.__new__(_FakeFlrig)
    second.ptt_calls, second.vfo_sets = [], []
    second.server = SimpleXMLRPCServer(("127.0.0.1", port), logRequests=False, allow_none=True)
    second.server.register_function(second._set_ptt, "rig.set_ptt")
    second.thread = threading.Thread(target=second.server.serve_forever, daemon=True)
    second.thread.start()
    release_ptt(rig)
    assert second.ptt_calls == [0]
    second.stop()
