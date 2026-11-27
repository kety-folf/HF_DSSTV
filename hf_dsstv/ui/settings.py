"""Settings dialog. Values go through ``config_from_dict`` (the same validation as
config.json), so an invalid value is shown and nothing is saved."""
from __future__ import annotations

from dataclasses import asdict

from PySide6.QtWidgets import (
    QCheckBox, QComboBox, QDialog, QDialogButtonBox, QDoubleSpinBox, QFormLayout, QLineEdit,
    QMessageBox, QSpinBox,
)

from hf_dsstv.modem.params import PROFILES
from hf_dsstv.station.config import _BACKENDS, StationConfig, config_from_dict


class SettingsDialog(QDialog):
    def __init__(self, cfg: StationConfig, parent=None) -> None:
        super().__init__(parent)
        self.setWindowTitle("Settings")
        self.result_config: StationConfig | None = None
        self._cfg = cfg
        form = QFormLayout(self)

        self.callsign = QLineEdit(cfg.callsign)
        self.rx_dir = QLineEdit(cfg.rx_dir)
        self.rx_dir.setPlaceholderText("default: ~/HF_DSSTV/received")
        self.audio_in = QLineEdit(cfg.audio_in or "")
        self.audio_out = QLineEdit(cfg.audio_out or "")
        self.audio_in.setPlaceholderText("default device")
        self.audio_out.setPlaceholderText("default device")
        self.center = QDoubleSpinBox()
        self.center.setRange(300, 2700)
        self.center.setDecimals(0)
        self.center.setValue(cfg.center_hz)
        self.profile = QComboBox()
        self.profile.addItems(list(PROFILES))
        self.profile.setCurrentText(cfg.default_profile)
        self.redundancy = QSpinBox()
        self.redundancy.setRange(0, 100)
        self.redundancy.setSuffix(" %")
        self.redundancy.setValue(round(cfg.redundancy * 100))
        self.auto_accept = QCheckBox("Accept incoming calls automatically")
        self.auto_accept.setChecked(cfg.auto_accept)
        self.cw_id = QCheckBox("Send CW identification at the end of each over")
        self.cw_id.setChecked(cfg.cw_id)
        self.cw_wpm = QSpinBox()
        self.cw_wpm.setRange(5, 60)
        self.cw_wpm.setValue(cfg.cw_wpm)
        self.rig_backend = QComboBox()
        self.rig_backend.addItems(list(_BACKENDS))
        self.rig_backend.setCurrentText(cfg.rig.backend)
        self.rig_host = QLineEdit(cfg.rig.host)
        self.rig_port = QSpinBox()
        self.rig_port.setRange(0, 65535)
        self.rig_port.setSpecialValueText("default")
        self.rig_port.setValue(cfg.rig.port or 0)
        self.serial_port = QLineEdit(cfg.rig.serial_port)
        self.ptt_lead = QSpinBox()
        self.ptt_lead.setRange(0, 5000)
        self.ptt_lead.setSuffix(" ms")
        self.ptt_lead.setValue(cfg.ptt_lead_ms)
        self.ptt_tail = QSpinBox()
        self.ptt_tail.setRange(0, 5000)
        self.ptt_tail.setSuffix(" ms")
        self.ptt_tail.setValue(cfg.ptt_tail_ms)

        rows = [
            ("Callsign", self.callsign),
            ("Received pictures folder", self.rx_dir),
            ("Audio in device", self.audio_in),
            ("Audio out device", self.audio_out),
            ("Audio centre (Hz)", self.center),
            ("Default profile", self.profile),
            ("Broadcast redundancy", self.redundancy),
            ("", self.auto_accept),
            ("", self.cw_id),
            ("CW speed (WPM)", self.cw_wpm),
            ("Rig backend", self.rig_backend),
            ("Rig host", self.rig_host),
            ("Rig port (0 = default)", self.rig_port),
            ("Serial port", self.serial_port),
            ("PTT lead", self.ptt_lead),
            ("PTT tail", self.ptt_tail),
        ]
        for label, widget in rows:
            form.addRow(label, widget)

        buttons = QDialogButtonBox(QDialogButtonBox.Save | QDialogButtonBox.Cancel)
        buttons.accepted.connect(self._save)
        buttons.rejected.connect(self.reject)
        form.addRow(buttons)

    def _data(self) -> dict:
        d = asdict(self._cfg)
        d.update({
            "callsign": self.callsign.text().strip(),
            "rx_dir": self.rx_dir.text().strip(),
            "audio_in": self.audio_in.text().strip() or None,
            "audio_out": self.audio_out.text().strip() or None,
            "center_hz": float(self.center.value()),
            "default_profile": self.profile.currentText(),
            "redundancy": self.redundancy.value() / 100.0,
            "auto_accept": self.auto_accept.isChecked(),
            "cw_id": self.cw_id.isChecked(),
            "cw_wpm": self.cw_wpm.value(),
            "ptt_lead_ms": self.ptt_lead.value(),
            "ptt_tail_ms": self.ptt_tail.value(),
        })
        d["rig"] = {
            **d["rig"],
            "backend": self.rig_backend.currentText(),
            "host": self.rig_host.text().strip() or "127.0.0.1",
            "port": self.rig_port.value() or None,
            "serial_port": self.serial_port.text().strip(),
        }
        return d

    def _save(self) -> None:
        try:
            self.result_config = config_from_dict(self._data())
        except (ValueError, TypeError) as e:
            QMessageBox.warning(self, "Settings", str(e))
            return
        self.accept()
