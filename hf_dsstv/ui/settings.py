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


DEFAULT_DEVICE = "default device"


def device_choices(kind: str) -> list[tuple[str, str]]:
    """(label, device name) for each sound device with channels in this direction.
    Empty if the sound system cannot be queried (the field is still editable)."""
    from hf_dsstv.audio.live import list_devices
    key = "max_input_channels" if kind == "input" else "max_output_channels"
    try:
        devs = list_devices()
    except Exception:
        return []
    out = []
    for d in devs:
        if d[key] > 0:
            out.append((f"{d['name']}  ({d['hostapi']})", d["name"]))
    return out


def _device_combo(current: str | None, kind: str) -> QComboBox:
    """Editable dropdown: the default device first, then each device by name."""
    box = QComboBox()
    box.setEditable(True)
    box.addItem(DEFAULT_DEVICE, None)
    for label, name in device_choices(kind):
        box.addItem(label, name)
    if current:
        idx = box.findData(current)
        if idx >= 0:
            box.setCurrentIndex(idx)
        else:
            box.setEditText(current)  # a device not in the list (typed in): keep it
    else:
        box.setCurrentIndex(0)
    return box


def _device_value(box: QComboBox) -> str | None:
    """The device name to store: the chosen entry's name, or the typed text."""
    text = box.currentText().strip()
    if text in ("", DEFAULT_DEVICE):
        return None
    idx = box.findText(text)  # a dropdown label: use its device name
    if idx >= 0 and box.itemData(idx):
        return box.itemData(idx)
    return text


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
        self.audio_in = _device_combo(cfg.audio_in, "input")
        self.audio_out = _device_combo(cfg.audio_out, "output")
        self.country = QComboBox()
        self.country.addItem("New Zealand (checked band plan)", "NZ")
        self.country.addItem("My country is not listed (no band-plan check)", "NOT_LISTED")
        self._not_listed_ack = cfg.not_listed_ack
        self.country.setCurrentIndex(max(0, self.country.findData(cfg.country)))
        self._country_before = self.country.currentIndex()
        self.country.activated.connect(self._country_chosen)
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
        self.serial_port.setToolTip("serial: the PTT port (e.g. the Digirig's COM port). "
                                    "pmr171: the radio's own USB COM port.")
        self.serial_baud = QComboBox()
        self.serial_baud.addItems(["9600", "19200", "38400", "57600", "115200"])
        if self.serial_baud.findText(str(cfg.rig.serial_baud)) < 0:
            self.serial_baud.addItem(str(cfg.rig.serial_baud))  # keep a custom config value
        self.serial_baud.setCurrentText(str(cfg.rig.serial_baud))
        self.serial_baud.setToolTip("CAT baud rate (pmr171 only). Over USB it is usually ignored.")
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
            ("Band-plan country", self.country),
            ("Default profile", self.profile),
            ("Broadcast redundancy", self.redundancy),
            ("", self.auto_accept),
            ("", self.cw_id),
            ("CW speed (WPM)", self.cw_wpm),
            ("Rig backend", self.rig_backend),
            ("Rig host", self.rig_host),
            ("Rig port (0 = default)", self.rig_port),
            ("Serial port", self.serial_port),
            ("CAT baud (PMR-171)", self.serial_baud),
            ("PTT lead", self.ptt_lead),
            ("PTT tail", self.ptt_tail),
        ]
        for label, widget in rows:
            form.addRow(label, widget)

        buttons = QDialogButtonBox(QDialogButtonBox.Save | QDialogButtonBox.Cancel)
        buttons.accepted.connect(self._save)
        buttons.rejected.connect(self.reject)
        form.addRow(buttons)

    def _country_chosen(self, index: int) -> None:
        """"Not listed" needs the operator's acknowledgement before it is kept."""
        if self.country.itemData(index) != "NOT_LISTED":
            self._not_listed_ack = False
            self._country_before = index
            return
        answer = QMessageBox.warning(
            self, "Band-plan country",
            "This turns OFF the band-plan segment check. The software does not check that "
            "your frequency is permitted, and it is not responsible if you transmit "
            "outside your permitted band. The check stays off until you change this "
            "setting back, and the log records that it is off.\n\nTurn the check off?",
            QMessageBox.Yes | QMessageBox.No, QMessageBox.No)
        if answer == QMessageBox.Yes:
            self._not_listed_ack = True
            self._country_before = index
        else:
            self._not_listed_ack = False
            self.country.setCurrentIndex(self._country_before)

    def _data(self) -> dict:
        d = asdict(self._cfg)
        d.update({
            "country": self.country.currentData(),
            "not_listed_ack": self._not_listed_ack,
            "callsign": self.callsign.text().strip(),
            "rx_dir": self.rx_dir.text().strip(),
            "audio_in": _device_value(self.audio_in),
            "audio_out": _device_value(self.audio_out),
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
            "serial_baud": int(self.serial_baud.currentText()),
        }
        return d

    def _save(self) -> None:
        try:
            self.result_config = config_from_dict(self._data())
        except (ValueError, TypeError) as e:
            QMessageBox.warning(self, "Settings", str(e))
            return
        self.accept()
