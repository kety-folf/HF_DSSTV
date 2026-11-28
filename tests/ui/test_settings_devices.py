import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest  # noqa: E402

pytest.importorskip("PySide6")
from PySide6.QtWidgets import QApplication  # noqa: E402

from hf_dsstv.station.config import StationConfig  # noqa: E402
from hf_dsstv.ui import settings as S  # noqa: E402
from hf_dsstv.ui.window import MainWindow  # noqa: E402


@pytest.fixture(scope="module")
def qapp():
    app = QApplication.instance() or QApplication([])
    yield app


@pytest.fixture
def devices(monkeypatch):
    monkeypatch.setattr(S, "device_choices", lambda kind: [
        ("Line 1 (Virtual Audio Cable)  (MME)", "Line 1 (Virtual Audio Cable)"),
        ("USB Mic  (WASAPI)", "USB Mic"),
    ])


def test_default_device_stores_none(qapp, devices):
    box = S._device_combo(None, "input")
    assert box.currentText() == S.DEFAULT_DEVICE
    assert S._device_value(box) is None


def test_chosen_entry_stores_device_name(qapp, devices):
    box = S._device_combo(None, "input")
    box.setCurrentIndex(box.findText("USB Mic  (WASAPI)"))
    assert S._device_value(box) == "USB Mic"


def test_saved_name_is_preselected(qapp, devices):
    box = S._device_combo("Line 1 (Virtual Audio Cable)", "input")
    assert S._device_value(box) == "Line 1 (Virtual Audio Cable)"


def test_typed_device_not_in_list_is_kept(qapp, devices):
    box = S._device_combo(None, "output")
    box.setEditText("Some Other Device")
    assert S._device_value(box) == "Some Other Device"


def test_dialog_saves_chosen_devices(qapp, devices):
    dlg = S.SettingsDialog(StationConfig(callsign="ZL1AAA"))
    dlg.audio_in.setCurrentIndex(dlg.audio_in.findText("USB Mic  (WASAPI)"))
    dlg._save()
    assert dlg.result_config is not None
    assert dlg.result_config.audio_in == "USB Mic"
    assert dlg.result_config.audio_out is None


def test_bandplan_checkbox_follows_station_after_rebuild(qapp, monkeypatch):
    from hf_dsstv.ui import app as A

    class FakeStation:
        audio = None
        session = None

        def __init__(self, ignore: bool) -> None:
            self.ignore_bandplan = ignore

        def poll(self): pass
        def events(self): return []
        def close(self): pass
    monkeypatch.setattr(A, "build_station", lambda cfg: (FakeStation(False), ""))
    # the override is on when the window starts: the checkbox must show it (no signal,
    # so no warning dialog opens)
    win = MainWindow(StationConfig(), FakeStation(True))
    assert win.send_pane.bandplan_off.isChecked() is True
    win.cfg = StationConfig(audio_in="USB Mic")
    win.apply_station_settings()  # rebuilt station starts with the override off
    assert win.send_pane.bandplan_off.isChecked() is False
    assert win.controller.ignore_bandplan is False
    win.close()


def test_station_settings_change_rebuilds_without_restart(qapp, monkeypatch):
    from hf_dsstv.ui import app as A
    built = []

    def fake_build(cfg):
        built.append(cfg)
        return None, "no sound card in test"
    monkeypatch.setattr(A, "build_station", fake_build)
    win = MainWindow(StationConfig(), None)
    win.cfg = StationConfig(audio_in="USB Mic")
    win.apply_station_settings()
    assert built and built[-1].audio_in == "USB Mic"
    assert win.controller is None
    win.close()
