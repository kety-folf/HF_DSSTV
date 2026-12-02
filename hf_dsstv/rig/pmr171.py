"""Guohe PMR-171 CAT backend: binary frames over the radio's USB virtual COM port.

Protocol (manual Appendix 2, Control Protocol V1.5, cross-checked with Hamlib's guohetec
driver; summarised in the "PMR-171 CAT Protocol" page by ZL2AXB):

    A5 A5 A5 A5 | length | command | data ... | CRC hi | CRC lo

``length`` counts the bytes after it (command + data + 2 CRC bytes). The CRC is
CRC-16/CCITT-FALSE over the length byte up to the last data byte. Numbers are big-endian.

Commands used here:
    0x07 PTT        data 00 keys the transmitter, 01 releases it (inverted!); echoed
    0x09 set freq   VFO A Hz (u32) + VFO B Hz (u32), always both; echoed
    0x0B status     no data; reply data: TX/RX, mode A, mode B, freq A, freq B, active VFO, ...

Not verified on a real radio yet: the baud rate (the manual gives none; a USB virtual COM
port usually ignores it) and the mode table order (7 = DMR, printed "DIGI" in the manual;
8 = PKT).
"""
from __future__ import annotations

import time
from dataclasses import dataclass

import serial

from hf_dsstv.rig.base import RigError

HEADER = b"\xA5\xA5\xA5\xA5"
CMD_PTT = 0x07
CMD_SET_FREQ = 0x09
CMD_STATUS = 0x0B
PTT_KEY = 0x00
PTT_RELEASE = 0x01
# Index 7 is printed "DIGI" in the manual but is the radio's DMR mode, not a data/SSB mode:
# HF_DSSTV must run in USB (0) or LSB (1).
MODES = ("USB", "LSB", "CWR", "CWL", "AM", "WFM", "NFM", "DMR", "PKT")
DEFAULT_BAUD = 115200
REPLY_TIMEOUT_S = 1.0


def crc16(data: bytes) -> int:
    """CRC-16/CCITT-FALSE: poly 0x1021, init 0xFFFF, no reflection, no final XOR."""
    crc = 0xFFFF
    for b in data:
        crc ^= b << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) if crc & 0x8000 else crc << 1
            crc &= 0xFFFF
    return crc


def frame(cmd: int, data: bytes = b"") -> bytes:
    body = bytes([len(data) + 3, cmd]) + bytes(data)
    c = crc16(body)
    return HEADER + body + bytes([c >> 8, c & 0xFF])


def parse_frames(buf: bytearray) -> list[tuple[int, bytes]]:
    """Take every complete frame off the front of ``buf`` as (command, data).

    Frames with a bad CRC or length are skipped (the parser re-syncs on the next header).
    An incomplete frame at the end stays in ``buf`` for the next read."""
    out: list[tuple[int, bytes]] = []
    while True:
        i = buf.find(HEADER)
        if i < 0:
            del buf[:max(0, len(buf) - (len(HEADER) - 1))]  # keep a possible partial header
            return out
        if i:
            del buf[:i]
        if len(buf) < 5:
            return out
        n = buf[4]
        if n < 3:
            del buf[:1]
            continue
        total = 5 + n
        if len(buf) < total:
            return out
        body = bytes(buf[4:total - 2])
        got = (buf[total - 2] << 8) | buf[total - 1]
        if crc16(body) != got:
            del buf[:1]
            continue
        out.append((body[1], body[2:]))
        del buf[:total]


@dataclass(frozen=True)
class Status:
    transmitting: bool
    mode_a: int
    mode_b: int
    freq_a: int
    freq_b: int
    vfo_b: bool  # True when VFO B is the active VFO

    @property
    def freq(self) -> int:
        return self.freq_b if self.vfo_b else self.freq_a

    @property
    def mode(self) -> int:
        return self.mode_b if self.vfo_b else self.mode_a


def parse_status(data: bytes) -> Status:
    """Status reply data (the bytes after command 0x0B). Only the first 12 bytes are
    used (frame offsets 6-17, as Hamlib does), so shorter firmware replies still work."""
    if len(data) < 12:
        raise ValueError(f"PMR-171 status reply too short ({len(data)} data bytes)")
    return Status(
        transmitting=bool(data[0]),
        mode_a=data[1],
        mode_b=data[2],
        freq_a=int.from_bytes(data[3:7], "big"),
        freq_b=int.from_bytes(data[7:11], "big"),
        vfo_b=bool(data[11]),
    )


def mode_name(code: int) -> str:
    return MODES[code] if 0 <= code < len(MODES) else f"mode {code}"


class Pmr171Rig:
    """PTT, frequency and mode over the PMR-171's own CAT port (no Digirig needed)."""

    name = "pmr171"

    def __init__(self, port: str, baud: int = DEFAULT_BAUD,
                 timeout_s: float = REPLY_TIMEOUT_S, clock=time.monotonic):
        self.port = port
        self.baud = baud
        self.timeout_s = timeout_s
        self._clock = clock
        self._buf = bytearray()
        # Open with RTS and DTR low: some CAT ports also key on a control line.
        ser = serial.Serial()
        try:
            ser.port = port
            ser.baudrate = baud
            ser.timeout = 0.05
            ser.write_timeout = 1.0
            ser.rts = False
            ser.dtr = False
            ser.open()
        except (serial.SerialException, OSError, ValueError) as e:
            raise RigError(f"PMR-171: cannot open {port}: {e}") from e
        self._ser = ser
        try:
            self.status()  # the radio answers: right port, right radio
            self.ptt(False)  # never start keyed
        except RigError:
            try:
                ser.close()
            except (serial.SerialException, OSError):
                pass
            raise

    # ---- transport
    def _request(self, cmd: int, data: bytes = b"", reply: int | None = None) -> bytes:
        reply = cmd if reply is None else reply
        try:
            self._ser.reset_input_buffer()
            self._buf.clear()
            self._ser.write(frame(cmd, data))
            self._ser.flush()
        except (serial.SerialException, OSError, ValueError) as e:
            raise RigError(f"PMR-171: writing command 0x{cmd:02X} to {self.port} failed: {e}") from e
        deadline = self._clock() + self.timeout_s
        while True:
            try:
                chunk = self._ser.read(64)
            except (serial.SerialException, OSError) as e:
                raise RigError(f"PMR-171: reading from {self.port} failed: {e}") from e
            if chunk:
                self._buf.extend(chunk)
                for got, payload in parse_frames(self._buf):
                    if got == reply:
                        return payload
            if self._clock() >= deadline:
                raise RigError(f"PMR-171: no reply to command 0x{cmd:02X} on {self.port} "
                               f"within {self.timeout_s:g} s (check the port and that the "
                               f"radio is on)")

    # ---- Rig protocol
    def status(self) -> Status:
        data = self._request(CMD_STATUS)
        try:
            return parse_status(data)
        except ValueError as e:
            raise RigError(str(e)) from e

    def ptt(self, on: bool) -> None:
        # inverted on this radio: 00 keys, 01 releases
        self._request(CMD_PTT, bytes([PTT_KEY if on else PTT_RELEASE]))

    def get_freq(self) -> float | None:
        return float(self.status().freq)

    def set_freq(self, hz: float) -> None:
        # 0x09 always sets both VFOs: keep the one we are not changing
        st = self.status()
        hz = int(round(hz))
        a, b = (st.freq_a, hz) if st.vfo_b else (hz, st.freq_b)
        self._request(CMD_SET_FREQ, a.to_bytes(4, "big") + b.to_bytes(4, "big"))

    def get_mode(self) -> str | None:
        return mode_name(self.status().mode)

    def close(self) -> None:
        try:
            self.ptt(False)  # always release on exit
        finally:
            try:
                self._ser.close()
            except (serial.SerialException, OSError) as e:
                raise RigError(f"PMR-171: closing {self.port} failed: {e}") from e
