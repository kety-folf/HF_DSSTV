"""Always-on monitor window: waterfall, constellation, and a frame SNR meter.

The constellation is a persistence density plot: symbols from recent frames build
up, older ones fade, like other modem constellation displays. The ideal points for
the current mode are overlaid, taken from the transmitter's own mapping, so BPSK
(ROBUST), QPSK (STANDARD, FAST) and 16-QAM (HYPER) each look right. The plot
clears when the mode changes.
"""
from __future__ import annotations

import itertools

import numpy as np
from PySide6.QtCore import QPointF, Qt
from PySide6.QtGui import QColor, QImage, QPainter, QPen
from PySide6.QtWidgets import (
    QHBoxLayout, QLabel, QProgressBar, QSizePolicy, QVBoxLayout, QWidget,
)

from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.ui.waterfall import WaterfallWidget, colour_array

SNR_MIN_DB = -10.0
SNR_MAX_DB = 40.0
CONSTELLATION_RANGE = 1.6  # plot half-width for unit-amplitude equalised cells
BINS = 160  # persistence grid resolution
DECAY = 0.85  # density kept from one frame to the next


def snr_fraction(snr_db: float) -> float:
    """0..1 position of an SNR on the meter."""
    if not np.isfinite(snr_db):
        return 0.0
    return float(np.clip((snr_db - SNR_MIN_DB) / (SNR_MAX_DB - SNR_MIN_DB), 0.0, 1.0))


def constellation_points(cells, width: int, height: int) -> list[tuple[float, float]]:
    """Pixel positions of symbols in a width x height plot (centre = origin)."""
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


def reference_points(profile_name: str) -> np.ndarray:
    """The ideal constellation for a profile, from the transmitter's own mapping."""
    prof = PROFILES.get(profile_name)
    if prof is None:
        return np.zeros(0, dtype=np.complex128)
    bpc = prof.bits_per_cell
    labels = np.array(list(itertools.product([0, 1], repeat=bpc)), dtype=np.uint8).ravel()
    return map_bits(labels, bpc)


def density_grid(cells, bins: int = BINS, rng_half: float = CONSTELLATION_RANGE) -> np.ndarray:
    """Symbol counts on a bins x bins grid (rows = imaginary part, top is +)."""
    z = np.asarray(cells, dtype=np.complex128).ravel() if cells is not None else np.zeros(0)
    z = z[np.isfinite(z.real) & np.isfinite(z.imag)]
    h, _, _ = np.histogram2d(z.real, z.imag, bins=bins,
                             range=[[-rng_half, rng_half], [-rng_half, rng_half]])
    return h.T[::-1]  # x across, imaginary increasing upward


class ConstellationWidget(QWidget):
    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self._density = np.zeros((BINS, BINS), dtype=np.float64)
        self._grid = np.zeros((BINS, BINS), dtype=np.uint32)
        self._profile = ""
        self._ref = np.zeros(0, dtype=np.complex128)
        self.setMinimumSize(220, 220)
        self.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Expanding)

    def profile(self) -> str:
        return self._profile

    def set_frame(self, cells, profile: str = "") -> None:
        """Add one frame's symbols. A new mode clears the plot and shows its own points."""
        if profile != self._profile:
            self._profile = profile
            self._density[:] = 0
            self._ref = reference_points(profile)
        self._density = self._density * DECAY + density_grid(cells)
        top = self._density.max()
        level = np.sqrt(self._density / top) if top > 0 else self._density
        self._grid = colour_array(level)
        self.update()

    def paintEvent(self, event) -> None:  # noqa: N802 (Qt name)
        p = QPainter(self)
        w, h = self.width(), self.height()
        p.fillRect(self.rect(), QColor(10, 10, 20))
        img = QImage(self._grid.data, BINS, BINS, BINS * 4, QImage.Format.Format_RGB32)
        p.drawImage(self.rect(), img)
        p.setPen(QPen(QColor(70, 70, 90)))
        p.drawLine(QPointF(w / 2, 0), QPointF(w / 2, h))
        p.drawLine(QPointF(0, h / 2), QPointF(w, h / 2))
        p.setPen(QPen(QColor(255, 255, 255), 2))
        for c in self._ref:  # the ideal points for this mode
            x = (c.real / CONSTELLATION_RANGE + 1) / 2 * w
            y = (1 - c.imag / CONSTELLATION_RANGE) / 2 * h
            p.drawLine(QPointF(x - 4, y), QPointF(x + 4, y))
            p.drawLine(QPointF(x, y - 4), QPointF(x, y + 4))
        p.setPen(QPen(QColor(200, 200, 200)))
        label = f"{self._profile or 'no frame yet'}"
        p.drawText(6, 14, label)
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

    def on_frame(self, snr_db: float, cells, profile: str = "") -> None:
        self.constellation.set_frame(cells, profile)
        if np.isfinite(snr_db):
            self.meter.setValue(round(snr_fraction(snr_db) * 100))
            self.meter.setFormat(f"frame SNR: {snr_db:+.1f} dB")
            self.last_snr.setText(f"{snr_db:+.1f} dB")
