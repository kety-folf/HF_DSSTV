"""Always-on monitor window: waterfall, constellation of the last decoded frame,
and a frame SNR meter. A separate top-level window, shown when the app starts."""
from __future__ import annotations

import numpy as np
from PySide6.QtCore import QPointF, Qt
from PySide6.QtGui import QColor, QPainter, QPen
from PySide6.QtWidgets import (
    QHBoxLayout, QLabel, QProgressBar, QSizePolicy, QVBoxLayout, QWidget,
)

from hf_dsstv.ui.waterfall import WaterfallWidget

SNR_MIN_DB = -10.0
SNR_MAX_DB = 40.0
CONSTELLATION_RANGE = 1.6  # plot half-width for unit-amplitude equalised cells


def snr_fraction(snr_db: float) -> float:
    """0..1 position of an SNR on the meter."""
    if not np.isfinite(snr_db):
        return 0.0
    return float(np.clip((snr_db - SNR_MIN_DB) / (SNR_MAX_DB - SNR_MIN_DB), 0.0, 1.0))


def constellation_points(cells, width: int, height: int) -> list[tuple[float, float]]:
    """Pixel positions of equalised cells in a width x height plot (centre = origin)."""
    if cells is None:
        return []
    z = np.asarray(cells, dtype=np.complex128).ravel()
    z = z[np.isfinite(z.real) & np.isfinite(z.imag)]
    out = []
    for c in z:
        x = width / 2 + c.real / CONSTELLATION_RANGE * (width / 2)
        y = height / 2 - c.imag / CONSTELLATION_RANGE * (height / 2)
        if 0 <= x < width and 0 <= y < height:
            out.append((float(x), float(y)))
    return out


class ConstellationWidget(QWidget):
    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self._cells = None
        self.setMinimumSize(220, 220)
        self.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Expanding)

    def set_cells(self, cells) -> None:
        self._cells = None if cells is None else np.asarray(cells)
        self.update()

    def paintEvent(self, event) -> None:  # noqa: N802 (Qt name)
        p = QPainter(self)
        p.fillRect(self.rect(), QColor(10, 10, 20))
        w, h = self.width(), self.height()
        p.setPen(QPen(QColor(70, 70, 90)))
        p.drawLine(QPointF(w / 2, 0), QPointF(w / 2, h))
        p.drawLine(QPointF(0, h / 2), QPointF(w, h / 2))
        p.setPen(QPen(QColor(120, 220, 140)))
        for x, y in constellation_points(self._cells, w, h):
            p.drawPoint(QPointF(x, y))
        p.setPen(QPen(QColor(200, 200, 200)))
        p.drawText(6, 14, "last frame")
        p.end()


class MonitorWindow(QWidget):
    def __init__(self, parent=None) -> None:
        super().__init__(parent, Qt.WindowType.Window)
        self.setWindowTitle("HF DSSTV monitor")
        self.band = WaterfallWidget()
        self.constellation = ConstellationWidget()
        self.meter = QProgressBar()
        self.meter.setRange(0, 100)
        self.meter.setFormat("frame SNR: —")
        self.meter.setTextVisible(True)
        self.last_snr = QLabel("no frame yet")
        bottom = QHBoxLayout()
        bottom.addWidget(self.meter, 1)
        bottom.addWidget(self.last_snr)
        top = QHBoxLayout()
        top.addWidget(self.band, 2)
        top.addWidget(self.constellation, 1)
        lay = QVBoxLayout(self)
        lay.addLayout(top, 1)
        lay.addLayout(bottom)
        self.resize(900, 420)

    def push_audio(self, samples) -> None:
        self.band.push(samples)

    def set_centre(self, hz: float) -> None:
        self.band.set_centre(hz)

    def on_frame(self, snr_db: float, cells) -> None:
        self.constellation.set_cells(cells)
        if np.isfinite(snr_db):
            self.meter.setValue(round(snr_fraction(snr_db) * 100))
            self.meter.setFormat(f"frame SNR: {snr_db:+.1f} dB")
            self.last_snr.setText(f"{snr_db:+.1f} dB")
