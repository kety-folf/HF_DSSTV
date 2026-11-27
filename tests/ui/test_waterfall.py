import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import numpy as np  # noqa: E402
import pytest  # noqa: E402

pytest.importorskip("PySide6")
from PySide6.QtWidgets import QApplication  # noqa: E402

from hf_dsstv.station.config import StationConfig  # noqa: E402
from hf_dsstv.ui import waterfall as W  # noqa: E402
from hf_dsstv.ui.tap import AudioTap  # noqa: E402
from hf_dsstv.ui.window import MainWindow  # noqa: E402


@pytest.fixture(scope="module")
def qapp():
    app = QApplication.instance() or QApplication([])
    yield app


def test_freq_pixel_round_trip():
    for f in (0.0, 300.0, 1500.0, 3999.0):
        x = W.freq_to_x(f, 801)
        assert W.x_to_freq(x, 801) == pytest.approx(f, abs=W.FMAX / 800)
    assert W.x_to_freq(0, 801) == 0.0
    assert W.x_to_freq(800, 801) == pytest.approx(W.FMAX)


def test_passband_is_centre_plus_minus_200():
    assert W.passband(1500.0) == (1300.0, 1700.0)


def test_spectrum_peak_is_at_the_tone():
    t = np.arange(4096) / W.FS
    db = W.spectrum_db(np.sin(2 * np.pi * 1500 * t))
    peak_hz = np.argmax(db) * W.FS / W.NFFT
    assert abs(peak_hz - 1500) <= W.FS / W.NFFT


def test_levels_are_scaled_zero_to_one():
    lv = W.row_to_levels(np.array([-120.0, -60.0, 0.0]), 9)
    assert lv.min() >= 0.0 and lv.max() <= 1.0
    assert lv[0] == 0.0 and lv[-1] == 1.0


def test_widget_click_emits_frequency(qapp):
    w = W.WaterfallWidget()
    w.resize(400, 200)
    got = []
    w.centre_clicked.connect(got.append)
    from PySide6.QtCore import QPointF, Qt
    from PySide6.QtGui import QMouseEvent
    from PySide6.QtCore import QEvent
    x = 400 * 1500 / W.FMAX
    ev = QMouseEvent(QEvent.Type.MouseButtonPress, QPointF(x, 100), QPointF(x, 100),
                     Qt.MouseButton.LeftButton, Qt.MouseButton.LeftButton, Qt.KeyboardModifier.NoModifier)
    w.mousePressEvent(ev)
    assert len(got) == 1 and got[0] == pytest.approx(1500.0, abs=W.FMAX / 399)


def test_widget_push_builds_rows(qapp):
    w = W.WaterfallWidget()
    w.push(np.zeros(W.NFFT * 3))
    assert w._nrows == (W.NFFT * 3 - W.NFFT) // (W.NFFT // 2) + 1
    assert w._grid.shape == (W.HISTORY_ROWS, W.WF_COLS)


def test_tap_passes_through_and_keeps_new_samples():
    class Port:
        def __init__(self):
            self.played = []
            self.n = 0
        def read(self):
            self.n += 1
            return np.full(4, self.n, dtype=np.float32)
        def play(self, x):
            self.played.append(x)
        def is_playing(self):
            return False
        def stop(self):
            pass

    p = Port()
    tap = AudioTap(p)
    assert tap.read().tolist() == [1, 1, 1, 1]
    tap.read()
    assert tap.take_new().tolist() == [1, 1, 1, 1, 2, 2, 2, 2]
    assert tap.take_new().size == 0
    tap.play([0.5])
    assert p.played == [[0.5]]


def test_click_sets_centre_on_grid_and_saves(qapp):
    saved = []
    win = MainWindow(StationConfig(center_hz=1500.0), None, save_settings=saved.append)
    win.band.centre_clicked.emit(1733.0)
    assert win.cfg.center_hz == 1725.0  # 25 Hz steps
    assert saved and saved[-1].center_hz == 1725.0
    assert win.band.centre() == 1725.0
    win.close()
