import json
import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest  # noqa: E402
from PIL import Image  # noqa: E402

pytest.importorskip("PySide6")
from PySide6.QtWidgets import QApplication  # noqa: E402

from hf_dsstv.picture.compress import SizePreset  # noqa: E402
from hf_dsstv.station import engine as E  # noqa: E402
from hf_dsstv.station.config import StationConfig  # noqa: E402
from hf_dsstv.ui.controller import StationController  # noqa: E402
from hf_dsstv.ui.files import export_argv, run_cli  # noqa: E402
from hf_dsstv.ui.settings import SettingsDialog  # noqa: E402
from hf_dsstv.ui.window import MainWindow  # noqa: E402


@pytest.fixture(scope="module")
def qapp():
    app = QApplication.instance() or QApplication([])
    yield app


class FakeStation:
    """The parts of Station the UI uses, with scripted events."""

    def __init__(self, events=None, fail=None):
        self._events = list(events or [])
        self.fail = fail
        self.session = None
        self.role = None
        self.sent = []
        self.closed = False

    def poll(self):
        pass

    def events(self):
        out, self._events = self._events, []
        return out

    def send_broadcast(self, path, preset, quality, profile=None):
        if self.fail:
            raise ValueError(self.fail)
        self.sent.append(("broadcast", path, preset, quality, profile))

    def connect(self, call, path, preset, quality):
        self.sent.append(("connect", call, path, preset, quality))

    def abort(self):
        pass

    def accept_incoming(self):
        pass

    def decline_incoming(self):
        pass

    def close(self):
        self.closed = True


def _picture(path, w=64, h=48):
    img = Image.new("RGB", (w, h), (40, 90, 160))
    img.save(path)
    return path


def test_controller_returns_events_and_errors_as_text():
    ev = E.Log("hello")
    c = StationController(FakeStation([ev]))
    assert c.pump() == [ev]
    assert c.pump() == []
    c2 = StationController(FakeStation(fail="not idle"))
    assert c2.send_broadcast("x.png", SizePreset.SMALL, 60) == "ValueError: not idle"
    assert c.session_summary() == "idle"


def test_window_shows_received_band_progress_and_gallery(qapp, tmp_path, monkeypatch):
    from hf_dsstv.station import live
    monkeypatch.setattr(live, "effective_rx_dir", lambda cfg: tmp_path)
    png = _picture(tmp_path / "ZL1AAA_5.png")
    (tmp_path / "ZL1AAA_5.json").write_text(json.dumps({
        "from_call": "ZL1AAA", "strips": 4, "received": [0, 1], "missing": [2, 3],
        "complete": False, "mean_snr_db": 3.5, "received_utc": "2026-11-28T00:00:00+00:00",
    }))
    fake = FakeStation([E.RxImage("ZL1AAA", _header(), b"", png), E.Log("note")])
    win = MainWindow(StationConfig(), fake)
    win.pump()
    text = win.receive_pane.status.text()
    assert "ZL1AAA" in text and "bands 2/4" in text and "SNR 3.5" in text
    assert "note" in win.log_view.toPlainText()
    win.gallery.refresh()
    assert win.gallery.list.count() == 1
    win.close()


def test_gallery_thumbnail_made_from_saved_file(qapp, tmp_path, monkeypatch):
    # stage 3 Task 1b: no thumbnail on air; the gallery scales the saved PNG
    # down in memory and writes nothing new to disk
    from hf_dsstv.station import live
    from hf_dsstv.ui.window import GALLERY_THUMB_SIZE, gallery_thumbnail
    monkeypatch.setattr(live, "effective_rx_dir", lambda cfg: tmp_path)
    png = _picture(tmp_path / "ZL1AAA_5.png", w=320, h=240)
    (tmp_path / "ZL1AAA_5.json").write_text(json.dumps({"from_call": "ZL1AAA"}))
    before = sorted(p.name for p in tmp_path.iterdir())
    pix = gallery_thumbnail(png)
    assert pix is not None and (pix.width(), pix.height()) == GALLERY_THUMB_SIZE
    assert gallery_thumbnail(tmp_path / "missing.png") is None
    win = MainWindow(StationConfig(), FakeStation())
    win.gallery.refresh()
    assert win.gallery.list.count() == 1
    assert not win.gallery.list.item(0).icon().isNull()
    win.close()
    assert sorted(p.name for p in tmp_path.iterdir()) == before


def _header():
    from hf_dsstv.picture.transfer import ImageHeader
    return ImageHeader("ZL1AAA", "CQ", 5, 1, 64, 16, 10, strip_index=0, strip_count=4)


def test_send_pane_passes_choices_to_station(qapp, tmp_path):
    img = _picture(tmp_path / "p.png")
    fake = FakeStation()
    win = MainWindow(StationConfig(callsign="ZL1AAA"), fake)
    win.send_pane.image_path = str(img)
    win.send_pane.quality.setValue(40)
    win.send_pane.send()
    assert fake.sent == [("broadcast", str(img), SizePreset.QVGA, 40, "STANDARD")]
    win.close()


def test_export_then_decode_round_trip(tmp_path):
    img = _picture(tmp_path / "pic.png")
    wav = tmp_path / "pic.wav"
    rc, text = run_cli(export_argv(str(img), str(wav), "ZL1AAA", "STANDARD", "SMALL", 60, 16))
    assert rc == 0 and wav.exists(), text
    out = tmp_path / "decoded"
    rc, text = run_cli(["rx", str(wav), str(out)])
    assert rc == 0, text
    pngs = list(out.glob("ZL1AAA_*.png"))
    assert pngs, text
    side = json.loads(pngs[0].with_suffix(".json").read_text())
    # SMALL preset is 160x120: 120 rows in 16-row bands = 8 bands
    assert side["complete"] is True and side["strips"] == 8


def test_settings_save_builds_valid_config(qapp):
    dlg = SettingsDialog(StationConfig(callsign="ZL1AAA"))
    dlg._save()
    assert dlg.result_config is not None
    assert dlg.result_config.callsign == "ZL1AAA"
    assert dlg.result_config.redundancy == pytest.approx(0.25)


def test_station_close_is_called_on_window_close(qapp):
    fake = FakeStation()
    win = MainWindow(StationConfig(), fake)
    win.close()
    assert fake.closed is True
