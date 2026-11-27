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
