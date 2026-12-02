"""Main window: Send, Receive and Gallery tabs, a log, the File menu and the timer
that pumps the station (50 ms, the same step as the live command line)."""
from __future__ import annotations

import json
from pathlib import Path

from dataclasses import asdict, replace

from hf_dsstv.ui.monitor import MonitorWindow
from hf_dsstv.ui.tap import AudioTap
from hf_dsstv.ui.waterfall import WaterfallWidget
from PySide6.QtWidgets import QCheckBox
from PySide6.QtCore import QSize, QTimer, Qt, QUrl
from PySide6.QtGui import QDesktopServices, QIcon, QPixmap
from PySide6.QtWidgets import (
    QApplication, QComboBox, QFileDialog, QGroupBox, QHBoxLayout, QLabel, QLineEdit,
    QListWidget, QListWidgetItem, QMainWindow, QMessageBox, QPlainTextEdit, QProgressBar,
    QPushButton, QSpinBox, QSplitter, QTabWidget, QVBoxLayout, QWidget, QRadioButton,
    QButtonGroup,
)

from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.compress import SizePreset
from hf_dsstv.station import engine as E
from hf_dsstv.ui.controller import StationController
from hf_dsstv.ui.files import decode_argv, export_argv, run_cli

PUMP_MS = 50
PRESETS = [s.name for s in SizePreset]


def _picture_info(path: Path | None) -> str:
    """Band progress and SNR from the picture's JSON sidecar, if it has one."""
    if path is None:
        return ""
    side = path.with_suffix(".json")
    if not side.exists():
        return ""
    try:
        meta = json.loads(side.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return ""
    if meta.get("strips"):
        got = len(meta.get("received", []))
        total = meta["strips"]
        state = "complete" if meta.get("complete") else f"missing bands {meta.get('missing', [])}"
        text = f"bands {got}/{total}, {state}"
    else:
        text = "whole picture"
    snr = meta.get("mean_snr_db")
    if snr is not None:
        text += f", SNR {snr:.1f} dB"
    return text


class SendPane(QWidget):
    def __init__(self, window: "MainWindow") -> None:
        super().__init__()
        self.window = window
        self.image_path: str | None = None
        lay = QVBoxLayout(self)

        pick = QHBoxLayout()
        self.image_label = QLabel("No picture chosen")
        browse = QPushButton("Choose picture…")
        browse.clicked.connect(self.choose)
        pick.addWidget(browse)
        pick.addWidget(self.image_label, 1)
        lay.addLayout(pick)

        form = QHBoxLayout()
        self.preset = QComboBox()
        self.preset.addItems(PRESETS)
        self.preset.setCurrentText("QVGA")
        self.quality = QSpinBox()
        self.quality.setRange(1, 100)
        self.quality.setValue(60)
        self.mode = QComboBox()
        self.mode.addItems(list(PROFILES))
        self.mode.setCurrentText(window.cfg.default_profile)
        self.mode.setToolTip("Broadcast speed. Connected mode picks its speed at connect.")
        form.addWidget(QLabel("Size"))
        form.addWidget(self.preset)
        form.addWidget(QLabel("Quality"))
        form.addWidget(self.quality)
        form.addWidget(QLabel("Mode"))
        form.addWidget(self.mode)
        form.addStretch(1)
        lay.addLayout(form)

        mode = QGroupBox("Send to")
        mlay = QHBoxLayout(mode)
        self.broadcast = QRadioButton("Everyone (broadcast)")
        self.broadcast.setChecked(True)
        self.connect_radio = QRadioButton("One station (connect)")
        self.callsign = QLineEdit()
        self.callsign.setPlaceholderText("callsign")
        self.callsign.setEnabled(False)
        self.connect_radio.toggled.connect(self.callsign.setEnabled)
        self.connect_radio.toggled.connect(lambda on: self.mode.setEnabled(not on))
        group = QButtonGroup(self)
        group.addButton(self.broadcast)
        group.addButton(self.connect_radio)
        mlay.addWidget(self.broadcast)
        mlay.addWidget(self.connect_radio)
        mlay.addWidget(self.callsign, 1)
        lay.addWidget(mode)

        buttons = QHBoxLayout()
        self.send_btn = QPushButton("Send")
        self.send_btn.clicked.connect(self.send)
        self.file_btn = QPushButton("Send to file…")
        self.file_btn.clicked.connect(self.send_to_file)
        self.abort_btn = QPushButton("Abort")
        self.abort_btn.clicked.connect(self.abort)
        self.busy_anyway_btn = QPushButton("Send anyway (ignore busy)")
        self.busy_anyway_btn.setToolTip(
            "Transmit the next over even if the channel reads busy (band noise too high). "
            "Only that one over; the band plan check still applies.")
        self.busy_anyway_btn.clicked.connect(self.busy_anyway)
        buttons.addWidget(self.send_btn)
        buttons.addWidget(self.file_btn)
        buttons.addWidget(self.abort_btn)
        buttons.addWidget(self.busy_anyway_btn)
        buttons.addStretch(1)
        lay.addLayout(buttons)

        self.bandplan_off = QCheckBox("Ignore band plan (transmit on any segment)")
        self.bandplan_off.setToolTip("Skips the band-plan segment check until unticked. "
                                     "Only tick this if you know the frequency is allowed.")
        self.bandplan_off.toggled.connect(self.set_ignore_bandplan)
        lay.addWidget(self.bandplan_off)

        self.info = QLabel("")
        self.info.setWordWrap(True)
        lay.addWidget(self.info)
        self.eta = QLabel("")
        self.eta.setWordWrap(True)
        lay.addWidget(self.eta)
        self.tx_bar = QProgressBar()
        self.tx_bar.setRange(0, 1000)
        self.tx_bar.setFormat("Sending on air: %p%")
        self.tx_bar.setVisible(False)
        lay.addWidget(self.tx_bar)
        self.preset.currentTextChanged.connect(self._refresh_eta)
        self.quality.valueChanged.connect(self._refresh_eta)
        self.mode.currentTextChanged.connect(self._refresh_eta)
        self.broadcast.toggled.connect(self._refresh_eta)
        lay.addStretch(1)

    def choose(self) -> None:
        path, _ = QFileDialog.getOpenFileName(
            self, "Choose a picture", "", "Pictures (*.bmp *.png *.jpg *.jpeg *.webp)")
        if not path:
            return
        self.image_path = path
        self.image_label.setText(Path(path).name)
        self._update_info()
        self._refresh_eta()

    def _refresh_eta(self, *_) -> None:
        """Estimated on-air time for the current picture and settings (the same plan the
        sender uses). Connected mode: the speed is chosen on the call, so it is an
        estimate at the selected mode, and the speed can change during the transfer."""
        if not self.image_path or self.window.controller is None:
            self.eta.setText("")
            return
        secs = self.window.controller.estimate_broadcast_s(
            self.image_path, SizePreset[self.preset.currentText()],
            self.quality.value(), self.mode.currentText())
        if secs is None:
            self.eta.setText("Estimated time: not available for this picture")
            return
        mins, s = divmod(round(secs), 60)
        text = f"Estimated on-air time: about {mins} min {s:02d} s at {self.mode.currentText()}"
        if not self.broadcast.isChecked():
            text += " (connected: speed can change during the transfer, so the time can differ)"
        self.eta.setText(text + ". Excludes CW ID and tail.")

    def _update_info(self) -> None:
        if not self.image_path:
            self.info.setText("")
            return
        self.info.setText(f"{Path(self.image_path).name}: {self.preset.currentText()} "
                          f"at quality {self.quality.value()}")

    def _ready(self) -> bool:
        if not self.image_path:
            QMessageBox.information(self, "Send", "Choose a picture first.")
            return False
        return True

    def send(self) -> None:
        if not self._ready():
            return
        preset = SizePreset[self.preset.currentText()]
        if self.broadcast.isChecked():
            err = self.window.controller.send_broadcast(self.image_path, preset,
                                                        self.quality.value(),
                                                        self.mode.currentText())
        else:
            err = self.window.controller.connect(self.callsign.text().strip(), self.image_path,
                                                 preset, self.quality.value())
        if err:
            QMessageBox.warning(self, "Send", err)

    def send_to_file(self) -> None:
        if not self._ready():
            return
        cfg = self.window.cfg
        if not cfg.callsign:
            QMessageBox.warning(self, "Send to file", "Set your callsign in Settings first.")
            return
        out, _ = QFileDialog.getSaveFileName(self, "Save transmission", "", "WAV audio (*.wav)")
        if not out:
            return
        rc, text = run_cli(export_argv(self.image_path, out, cfg.callsign, cfg.default_profile,
                                       self.preset.currentText(), self.quality.value()))
        self.window.log(text or f"export exit {rc}")
        if rc != 0:
            QMessageBox.warning(self, "Send to file", text or f"exit {rc}")

    def show_tx_progress(self, elapsed_s: float, total_s: float) -> None:
        if total_s <= 0:
            return
        self.tx_bar.setVisible(True)
        self.tx_bar.setValue(int(1000 * min(max(elapsed_s / total_s, 0.0), 1.0)))

    def hide_tx_progress(self) -> None:
        self.tx_bar.setVisible(False)
        self.tx_bar.setValue(0)

    def abort(self) -> None:
        self.hide_tx_progress()
        err = self.window.controller.abort()
        self.sync_bandplan(self.window.controller.ignore_bandplan)
        if err:
            QMessageBox.warning(self, "Abort", err)

    def sync_bandplan(self, on: bool) -> None:
        """Show the station's band-plan override state in the checkbox (no signal)."""
        self.bandplan_off.blockSignals(True)
        self.bandplan_off.setChecked(bool(on))
        self.bandplan_off.blockSignals(False)

    def busy_anyway(self) -> None:
        err = self.window.controller.send_busy_anyway()
        if err:
            QMessageBox.warning(self, "Send anyway", err)

    def set_ignore_bandplan(self, on: bool) -> None:
        if on:
            ok = QMessageBox.question(
                self, "Ignore band plan",
                "Transmit without the band-plan check? The app will no longer stop you "
                "transmitting outside the digital segments. Continue?")
            if ok != QMessageBox.StandardButton.Yes:
                self.bandplan_off.blockSignals(True)
                self.bandplan_off.setChecked(False)
                self.bandplan_off.blockSignals(False)
                return
        err = self.window.controller.set_ignore_bandplan(on)
        if err:
            QMessageBox.warning(self, "Band plan", err)


class ReceivePane(QWidget):
    def __init__(self) -> None:
        super().__init__()
        lay = QVBoxLayout(self)
        self.picture = QLabel("Waiting for a picture")
        self.picture.setAlignment(Qt.AlignCenter)
        self.picture.setMinimumSize(320, 240)
        self.status = QLabel("")
        self.status.setWordWrap(True)
        self.accept_btn = QPushButton("Accept call")
        self.decline_btn = QPushButton("Decline call")
        self.accept_btn.setEnabled(False)
        self.decline_btn.setEnabled(False)
        row = QHBoxLayout()
        row.addWidget(self.accept_btn)
        row.addWidget(self.decline_btn)
        row.addStretch(1)
        lay.addWidget(self.picture, 1)
        lay.addWidget(self.status)
        lay.addLayout(row)

    def show_picture(self, from_call: str, path: Path | None) -> None:
        if path is not None and path.suffix.lower() == ".png" and path.exists():
            pix = QPixmap(str(path))
            if not pix.isNull():
                self.picture.setPixmap(pix.scaled(self.picture.size(), Qt.KeepAspectRatio,
                                                  Qt.SmoothTransformation))
        info = _picture_info(path)
        self.status.setText(f"from {from_call}: {info}" if info else f"from {from_call}")

    def show_progress(self, from_call: str, received: int, needed: int) -> None:
        self.status.setText(f"receiving from {from_call}: {received}/{needed} packets")


GALLERY_THUMB_SIZE = (80, 60)


def gallery_thumbnail(png: Path) -> QPixmap | None:
    """A thumbnail of a saved picture, scaled down in memory from the PNG.

    No thumbnail is sent on air (stage 3 Task 1b): it is made here from the
    decoded file, and nothing is written to disk."""
    if not png.exists():
        return None
    pix = QPixmap(str(png))
    if pix.isNull():
        return None
    w, h = GALLERY_THUMB_SIZE
    return pix.scaled(w, h, Qt.KeepAspectRatio, Qt.SmoothTransformation)


class GalleryPane(QWidget):
    def __init__(self, window: "MainWindow") -> None:
        super().__init__()
        self.window = window
        lay = QVBoxLayout(self)
        self.list = QListWidget()
        self.list.setIconSize(QSize(*GALLERY_THUMB_SIZE))
        self.list.itemDoubleClicked.connect(self.open_item)
        refresh = QPushButton("Refresh")
        refresh.clicked.connect(self.refresh)
        lay.addWidget(refresh)
        lay.addWidget(self.list, 1)

    def refresh(self) -> None:
        self.list.clear()
        folder = self.window.rx_folder()
        if not folder.is_dir():
            return
        for side in sorted(folder.glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True):
            try:
                meta = json.loads(side.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                continue
            png = side.with_suffix(".png")
            when = meta.get("received_utc", "")
            item = QListWidgetItem(f"{meta.get('from_call', '?')}  {when}  {_picture_info(png)}")
            thumb = gallery_thumbnail(png)
            if thumb is not None:
                item.setIcon(QIcon(thumb))
            item.setData(Qt.UserRole, str(png if png.exists() else side))
            self.list.addItem(item)

    def open_item(self, item: QListWidgetItem) -> None:
        QDesktopServices.openUrl(QUrl.fromLocalFile(item.data(Qt.UserRole)))


class MainWindow(QMainWindow):
    def __init__(self, cfg, station, *, save_settings=None, audio_tap=None) -> None:
        super().__init__()
        self.setWindowTitle("HF DSSTV")
        self.cfg = cfg
        self.controller = StationController(station) if station is not None else None
        self._save_settings = save_settings
        self._audio_tap = audio_tap
        self.send_pane = SendPane(self)
        self.receive_pane = ReceivePane()
        self.gallery = GalleryPane(self)
        self.band = WaterfallWidget()
        self.band.set_centre(float(cfg.center_hz))
        self.band.centre_clicked.connect(self._set_centre)
        self.monitor = MonitorWindow()
        self.monitor.set_centre(float(cfg.center_hz))
        self.monitor.band.centre_clicked.connect(self._set_centre)
        self.tabs = QTabWidget()
        self.tabs.addTab(self.send_pane, "Send")
        self.tabs.addTab(self.receive_pane, "Receive")
        self.tabs.addTab(self.band, "Band")
        self.tabs.addTab(self.gallery, "Gallery")
        self.log_view = QPlainTextEdit()
        self.log_view.setReadOnly(True)
        split = QSplitter(Qt.Vertical)
        split.addWidget(self.tabs)
        split.addWidget(self.log_view)
        split.setSizes([520, 160])
        self.setCentralWidget(split)
        self.state_label = QLabel("")
        self.statusBar().addPermanentWidget(self.state_label)

        self._build_menu()
        if self.controller is not None:
            self.send_pane.sync_bandplan(self.controller.ignore_bandplan)
        self.receive_pane.accept_btn.clicked.connect(self._accept)
        self.receive_pane.decline_btn.clicked.connect(self._decline)
        self.timer = QTimer(self)
        self.timer.timeout.connect(self.pump)
        if self.controller is not None:
            self.timer.start(PUMP_MS)
        else:
            self.log("station not running: sending and receiving are off; "
                     "export and decode still work")
        self.gallery.refresh()
        self.resize(900, 720)
        self.monitor.show()

    # ---- menu
    def _build_menu(self) -> None:
        file_menu = self.menuBar().addMenu("&File")
        export = file_menu.addAction("Export transmission…")
        export.triggered.connect(self.send_pane.send_to_file)
        decode = file_menu.addAction("Decode audio file…")
        decode.triggered.connect(self.decode_file)
        file_menu.addSeparator()
        quit_act = file_menu.addAction("Quit")
        quit_act.triggered.connect(self.close)
        settings_menu = self.menuBar().addMenu("&Settings")
        open_settings = settings_menu.addAction("Settings…")
        open_settings.triggered.connect(self.open_settings)

    def open_settings(self) -> None:
        from hf_dsstv.ui.settings import SettingsDialog
        dlg = SettingsDialog(self.cfg, self)
        if dlg.exec() and dlg.result_config is not None:
            old, self.cfg = self.cfg, dlg.result_config
            if self._save_settings is not None:
                self._save_settings(self.cfg)
            self.band.set_centre(float(self.cfg.center_hz))
            self.monitor.set_centre(float(self.cfg.center_hz))
            if asdict(old) != asdict(self.cfg):
                self.apply_station_settings()
            else:
                self.log("settings saved")

    def apply_station_settings(self) -> None:
        """Rebuild the station from self.cfg so audio, rig and centre changes apply
        without a restart. Waits if a transfer is in progress."""
        from hf_dsstv.ui.app import build_station  # lazy: app imports this module
        if self.controller is not None and self.controller.station.session is not None:
            self.log("settings saved; they apply when the current transfer ends")
            return
        if self.controller is not None:
            try:
                self.controller.close()
            except Exception as e:
                self.log(f"could not close the old station cleanly: {type(e).__name__}: {e}")
        station, reason = build_station(self.cfg)
        if station is None:
            self.controller = None
            self._audio_tap = None
            self.timer.stop()
            self.log(f"station off: {reason}")
            return
        was_off = self.send_pane.bandplan_off.isChecked()
        self.controller = StationController(station)
        self._audio_tap = station.audio if isinstance(station.audio, AudioTap) else None
        self.timer.start(PUMP_MS)
        self.send_pane.sync_bandplan(self.controller.ignore_bandplan)
        if was_off and not self.controller.ignore_bandplan:
            self.log("band plan check is back ON: the station was restarted, so the "
                     "'Ignore band plan' override was cleared")
        self.log("station restarted with the new settings")

    def decode_file(self) -> None:
        path, _ = QFileDialog.getOpenFileName(
            self, "Decode an audio file", "", "Audio (*.wav *.flac)")
        if not path:
            return
        rc, text = run_cli(decode_argv(path, str(self.rx_folder())))
        self.log(text or f"decode exit {rc}")
        self.gallery.refresh()
        if rc != 0 and not text:
            QMessageBox.warning(self, "Decode", f"exit {rc}")

    # ---- helpers
    def rx_folder(self) -> Path:
        from hf_dsstv.station.live import effective_rx_dir
        return effective_rx_dir(self.cfg)

    def log(self, msg: str) -> None:
        self.log_view.appendPlainText(msg)

    def _set_centre(self, hz: float) -> None:
        """Click on the band view: choose the centre (25 Hz steps, carriers sit on bins)."""
        hz = round(min(max(hz, 300.0), 2700.0) / 25.0) * 25.0
        self.cfg = replace(self.cfg, center_hz=hz)
        self.band.set_centre(hz)
        self.monitor.set_centre(hz)
        if self._save_settings is not None:
            self._save_settings(self.cfg)
        self.log(f"centre frequency set to {hz:g} Hz")
        self.apply_station_settings()

    def pump(self) -> None:
        if self._audio_tap is not None:
            samples = self._audio_tap.take_new()
            self.band.push(samples)
            self.monitor.push_audio(samples)
        if self.controller is None:
            return
        try:
            events = self.controller.pump()
        except Exception as e:  # keep the window alive; the station logs its own failures
            self.log(f"internal error: {type(e).__name__}: {e}")
            return
        for ev in events:
            self._handle(ev)
        self.state_label.setText(self.controller.session_summary())

    def _handle(self, ev) -> None:
        if isinstance(ev, E.RxImage):
            self.receive_pane.show_picture(ev.from_call, ev.path)
            self.gallery.refresh()
            self.log(f"picture from {ev.from_call}: {ev.path}")
        elif isinstance(ev, E.FrameSeen):
            self.monitor.on_frame(ev.snr_db, ev.cells, ev.profile)
        elif isinstance(ev, E.RxProgress):
            self.receive_pane.show_progress(ev.from_call, ev.received, ev.needed)
        elif isinstance(ev, E.IncomingConnect):
            self.receive_pane.accept_btn.setEnabled(True)
            self.receive_pane.decline_btn.setEnabled(True)
            self.log(f"incoming call from {ev.from_call}")
        elif isinstance(ev, E.RigProblem):
            QMessageBox.warning(self, "Rig", ev.message)
            self.log(f"rig: {ev.message}")
        elif isinstance(ev, E.Blocked):
            self.log(f"blocked: {ev.reason}")
        elif isinstance(ev, E.SessionUpdate):
            self.log(f"{ev.role} {ev.state}: {ev.detail}")
            if ev.state in ("DONE", "FAILED"):
                self.receive_pane.accept_btn.setEnabled(False)
                self.receive_pane.decline_btn.setEnabled(False)
        elif isinstance(ev, E.Log):
            self.log(ev.msg)
        elif isinstance(ev, E.TxStarted):
            self.log(f"transmitting: {ev.kind}")
        elif isinstance(ev, E.BusyWarning):
            self.log(f"channel busy for {ev.busy_for_s:.0f} s")
        elif isinstance(ev, E.TxAudioProgress):
            self.send_pane.show_tx_progress(ev.elapsed_s, ev.total_s)
        elif isinstance(ev, E.TxFinished):
            self.send_pane.hide_tx_progress()

    def _accept(self) -> None:
        err = self.controller.accept() if self.controller else "station not running"
        if err:
            QMessageBox.warning(self, "Accept", err)

    def _decline(self) -> None:
        err = self.controller.decline() if self.controller else "station not running"
        if err:
            QMessageBox.warning(self, "Decline", err)
        self.receive_pane.accept_btn.setEnabled(False)
        self.receive_pane.decline_btn.setEnabled(False)

    def closeEvent(self, event) -> None:  # noqa: N802 (Qt name)
        self.timer.stop()
        if self.controller is not None:
            try:
                self.controller.close()  # un-keys the transmitter
            except Exception as e:
                self.log(f"could not close the station cleanly: {e}")
        self.monitor.close()
        super().closeEvent(event)
