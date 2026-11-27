"""Start the HF DSSTV window: ``python -m hf_dsstv.ui``.

If the sound card or rig cannot be opened the window still starts, with sending
and receiving off, so export and decode keep working.
"""
from __future__ import annotations

import sys
from dataclasses import replace
from pathlib import Path

from PySide6.QtWidgets import QApplication, QMessageBox

from hf_dsstv.station import live
from hf_dsstv.station.config import default_config_path, load_config, save_config
from hf_dsstv.station.engine import Station, load_busy_floor
from hf_dsstv.station.segments import load_segments
from hf_dsstv.ui.tap import AudioTap
from hf_dsstv.ui.window import MainWindow


def build_station(cfg):
    """A running Station, or (None, reason) if the audio or rig cannot be opened."""
    try:
        segments = load_segments(Path(cfg.segments_file) if cfg.segments_file else None)
        rx_cfg = replace(cfg, rx_dir=str(live.effective_rx_dir(cfg)))
        rig = live._make_rig(rx_cfg)
        audio = AudioTap(live._make_audio(rx_cfg))
        clock = live._make_clock()
        floor = load_busy_floor(live.default_state_path())
        return Station(rx_cfg, audio, rig, clock, segments, busy_floor_db=floor), None
    except Exception as e:  # reported in the window, never a crash
        return None, f"{type(e).__name__}: {e}"


def main(argv=None) -> int:
    app = QApplication(sys.argv if argv is None else argv)
    cfg = load_config()
    station, reason = build_station(cfg)
    tap = station.audio if station is not None and isinstance(station.audio, AudioTap) else None
    win = MainWindow(cfg, station, save_settings=lambda c: save_config(c, default_config_path()),
                     audio_tap=tap)
    if reason is not None:
        QMessageBox.warning(win, "Station", f"Sending and receiving are off:\n{reason}")
    win.show()
    code = app.exec()
    return code


if __name__ == "__main__":
    sys.exit(main())
