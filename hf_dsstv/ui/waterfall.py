"""Band view: spectrum rows, frequency <-> pixel mapping, and the waterfall widget.

The maths is plain numpy so it can be tested without Qt. Audio is 8 kHz, so the
display runs 0..4000 Hz. The passband marker is the modem's 16-carrier band,
centre +/- PASSBAND_HALF_HZ.
"""
from __future__ import annotations

import numpy as np

FS = 8000
NFFT = 512
FMAX = FS / 2
PASSBAND_HALF_HZ = 200.0
HISTORY_ROWS = 300
WF_COLS = 512  # the waterfall's stored width; the widget scales it to its size


def spectrum_db(x: np.ndarray, nfft: int = NFFT) -> np.ndarray:
    """dB magnitude of the last ``nfft`` samples (Hann window), 0..FMAX, nfft//2+1 bins."""
    x = np.asarray(x, dtype=np.float64).ravel()
    if x.size < nfft:
        x = np.concatenate([np.zeros(nfft - x.size), x])
    seg = x[-nfft:] * np.hanning(nfft)
    mag = np.abs(np.fft.rfft(seg)) / nfft
    return 20 * np.log10(np.maximum(mag, 1e-12))


def freq_to_x(f: float, width: int, fmax: float = FMAX) -> float:
    """Pixel column for frequency f (Hz), left = 0 Hz, right = fmax."""
    return float(np.clip(f, 0.0, fmax)) / fmax * (width - 1)


def x_to_freq(x: float, width: int, fmax: float = FMAX) -> float:
    """Frequency (Hz) at pixel column x."""
    if width <= 1:
        return 0.0
    return float(np.clip(x, 0, width - 1)) / (width - 1) * fmax


def passband(center_hz: float) -> tuple[float, float]:
    """(low, high) Hz of the modem passband for a centre frequency."""
    return center_hz - PASSBAND_HALF_HZ, center_hz + PASSBAND_HALF_HZ


def colour(level: float) -> tuple[int, int, int]:
    """0..1 -> RGB, dark blue through red to yellow."""
    t = float(np.clip(level, 0.0, 1.0))
    r = int(255 * min(1.0, 2 * t))
    g = int(255 * max(0.0, 2 * t - 1.0))
    b = int(255 * max(0.0, 1.0 - 2 * t) * 0.6 + 40 * (t > 0))
    return r, g, b


def colour_array(levels: np.ndarray) -> np.ndarray:
    """Vectorised ``colour``: 0..1 levels -> packed RGB32 pixels (uint32)."""
    t = np.clip(np.asarray(levels, dtype=np.float64), 0.0, 1.0)
    r = (255 * np.minimum(1.0, 2 * t)).astype(np.uint32)
    g = (255 * np.maximum(0.0, 2 * t - 1.0)).astype(np.uint32)
    b = (255 * np.maximum(0.0, 1.0 - 2 * t) * 0.6 + 40 * (t > 0)).astype(np.uint32)
    return (r << 16) | (g << 8) | np.minimum(b, 255).astype(np.uint32)


def row_to_levels(db: np.ndarray, width: int, floor_db: float = -90.0,
                  top_db: float = -30.0) -> np.ndarray:
    """Resample a dB spectrum to ``width`` pixels, scaled to 0..1 between floor and top."""
    idx = np.linspace(0, db.size - 1, width)
    v = np.interp(idx, np.arange(db.size), db)
    return np.clip((v - floor_db) / (top_db - floor_db), 0.0, 1.0)


from PySide6.QtCore import Qt, QPointF, Signal
from PySide6.QtGui import QColor, QImage, QPainter, QPen
from PySide6.QtWidgets import QWidget


class WaterfallWidget(QWidget):
    """Scrolling spectrogram. Click to choose a new centre frequency."""

    centre_clicked = Signal(float)

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        # newest row at the bottom; painted as one image, never pixel by pixel
        self._grid = np.zeros((HISTORY_ROWS, WF_COLS), dtype=np.uint32)
        self._nrows = 0
        self._centre = 1500.0
        self._pending = np.zeros(0, dtype=np.float64)
        self.setMinimumHeight(220)
        self.setMouseTracking(False)

    # data
    def push(self, samples) -> None:
        """Add new 8 kHz samples; one spectrum row per NFFT//2 new samples."""
        x = np.concatenate([self._pending, np.asarray(samples, dtype=np.float64).ravel()])
        hop = NFFT // 2
        n = (x.size - NFFT) // hop + 1 if x.size >= NFFT else 0
        for i in range(n):
            levels = row_to_levels(spectrum_db(x[i * hop:i * hop + NFFT]), WF_COLS)
            self._grid[:-1] = self._grid[1:]  # scroll up one row
            self._grid[-1] = colour_array(levels)
        self._nrows = min(self._nrows + n, HISTORY_ROWS)
        keep = (n * hop) if n else 0
        self._pending = x[keep:]
        if n:
            self.update()

    def set_centre(self, hz: float) -> None:
        self._centre = float(hz)
        self.update()

    def centre(self) -> float:
        return self._centre

    # drawing
    def paintEvent(self, event) -> None:  # noqa: N802 (Qt name)
        w, h = self.width(), self.height()
        painter = QPainter(self)
        painter.fillRect(self.rect(), QColor(10, 10, 20))
        # the grid is shared with Qt without a copy; it is drawn scaled to the widget
        img = QImage(self._grid.data, WF_COLS, HISTORY_ROWS, WF_COLS * 4,
                     QImage.Format.Format_RGB32)
        painter.drawImage(self.rect(), img)
        lo, hi = passband(self._centre)
        pen = QPen(QColor(255, 255, 255, 200))
        pen.setStyle(Qt.PenStyle.DashLine)
        painter.setPen(pen)
        for f in (lo, self._centre, hi):
            x = freq_to_x(f, w)
            painter.drawLine(QPointF(x, 0), QPointF(x, h))
        painter.end()

    def mousePressEvent(self, event) -> None:  # noqa: N802 (Qt name)
        f = x_to_freq(event.position().x(), self.width())
        self.centre_clicked.emit(f)
        super().mousePressEvent(event)
