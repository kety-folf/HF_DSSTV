"""Which rig modes HF_DSSTV can run in: USB or LSB, or a sideband data mode.

HF_DSSTV is an audio-tone signal, so the radio must pass it as single sideband. Plain
USB/LSB works on every radio; data-sideband modes are better where the radio has them
(they use the rear/USB audio input and turn off speech processing):

    Icom USB-D / LSB-D (also -D1..-D3), Yaesu DATA-U / DATA-L, Kenwood "DATA USB",
    Hamlib PKTUSB / PKTLSB, Flex DIGU / DIGL.

Everything else is refused: CW, AM, FM, RTTY, DMR (the PMR-171's "DIGI" mode is DMR),
PKT without a sideband, and modes whose sideband cannot be told from the name (DATA,
DATA-R, DIG). A rig with no mode readout (VOX, serial PTT) returns None and is not checked.
"""
from __future__ import annotations

import re

_SIDEBAND_MODES = re.compile(
    r"^(?:"
    r"(?:USB|LSB)"                        # USB, LSB
    r"|(?:USB|LSB)-?D(?:ATA)?[1-3]?"      # USB-D, LSB-D1, USBD, USB-DATA
    r"|(?:USB|LSB)-?DIG(?:ITAL)?"         # USB-DIG
    r"|PKT-?(?:USB|LSB)"                  # PKTUSB, PKTLSB (Hamlib)
    r"|DATA-?(?:U|L|USB|LSB)"             # DATA-U, DATA-L (Yaesu), DATA USB (Kenwood)
    r"|DIG-?(?:U|L)"                      # DIGU, DIGL (Flex)
    r")$")

MODE_HINT = "set the radio to USB or LSB (or its data-sideband mode, e.g. USB-D / DATA-U)"


def normalize_mode(mode: str) -> str:
    """Upper case, with spaces and underscores turned into single hyphens."""
    return re.sub(r"[\s_]+", "-", str(mode).strip().upper())


def is_sideband_mode(mode: str | None) -> bool | None:
    """True for USB/LSB or a data-sideband mode, False for any other mode, None when the
    rig has no mode readout."""
    if mode is None or not str(mode).strip():
        return None
    return bool(_SIDEBAND_MODES.match(normalize_mode(mode)))
