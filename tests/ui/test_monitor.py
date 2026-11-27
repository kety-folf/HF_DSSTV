import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import numpy as np  # noqa: E402
import pytest  # noqa: E402

pytest.importorskip("PySide6")
from PySide6.QtWidgets import QApplication  # noqa: E402

from hf_dsstv.link.frame_header import FrameClass  # noqa: E402
from hf_dsstv.modem.frames import FrameReceiver, build_frame  # noqa: E402
from hf_dsstv.modem.params import DATA_CELLS, PROFILES  # noqa: E402
from hf_dsstv.ui import monitor as M  # noqa: E402


@pytest.fixture(scope="module")
def qapp():
    app = QApplication.instance() or QApplication([])
    yield app


def test_snr_meter_scale_clamps():
    assert M.snr_fraction(-10) == 0.0
    assert M.snr_fraction(40) == 1.0
    assert M.snr_fraction(15) == pytest.approx(0.5)
    assert M.snr_fraction(float("nan")) == 0.0


def test_constellation_centre_and_range():
    pts = M.constellation_points(np.array([0j, 1.5 + 0j, 5 + 5j]), 200, 200)
    assert pts[0] == pytest.approx((100.0, 100.0))  # origin maps to the centre
    assert pts[1][0] == pytest.approx(100 + 1.5 / 1.6 * 100)  # inside the plot
    assert len(pts) == 2  # the 5+5j point is outside the plot and dropped


def test_monitor_on_frame_updates_meter(qapp):
    win = M.MonitorWindow()
    win.on_frame(12.3, np.array([1 + 1j, -1 - 1j]))
    assert win.meter.value() == round(M.snr_fraction(12.3) * 100)
    assert "+12.3 dB" in win.meter.format()
    assert win.last_snr.text() == "+12.3 dB"
    win.close()


def test_reference_points_match_each_mode():
    assert len(M.reference_points("ROBUST")) == 2  # BPSK
    assert len(M.reference_points("STANDARD")) == 4  # QPSK
    assert len(M.reference_points("FAST")) == 4
    assert len(M.reference_points("HYPER")) == 16  # 16-QAM
    assert M.reference_points("NOPE").size == 0


def test_mode_change_clears_the_density(qapp):
    w = M.ConstellationWidget()
    cells = np.array([1 + 1j] * 50)
    w.set_frame(cells, "STANDARD")
    assert w._density.sum() > 0
    w.set_frame(np.zeros(0, dtype=complex), "HYPER")
    assert w.profile() == "HYPER"
    assert w._density.sum() == pytest.approx(0.0)  # no STANDARD points carried over
    assert len(w._ref) == 16


def test_density_builds_up_and_fades(qapp):
    w = M.ConstellationWidget()
    w.set_frame(np.array([0.5 + 0.5j]), "FAST")
    first = w._density.sum()
    w.set_frame(np.zeros(0, dtype=complex), "FAST")  # no new symbols: the old ones fade
    assert 0 < w._density.sum() < first


def test_decoded_frame_carries_equalised_cells():
    prof = PROFILES["STANDARD"]
    rng = np.random.default_rng(5)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    x = np.concatenate([np.zeros(4000, np.float32),
                        build_frame(prof, FrameClass.DATA, pl, 1500.0),
                        np.zeros(4000, np.float32)])
    rx = FrameReceiver(1500.0)
    out = rx.feed(x) + rx.flush()
    assert len(out) == 1
    assert out[0].cells is not None and out[0].cells.shape == (DATA_CELLS,)
