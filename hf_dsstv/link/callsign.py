"""Amateur callsign validation and 8-byte packing.

Packing: 10 characters, 6 bits each (60 bits), first character in the most
significant bits, followed by 4 zero pad bits to fill 8 bytes. Characters are
space-padded to 10 before packing.
"""
import re

_CHARSET = " 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/"
_INDEX = {c: i for i, c in enumerate(_CHARSET)}
_VALID = re.compile(r"[A-Z0-9/]{1,10}")
_WIDTH = 10
_PACKED_LEN = 8


def normalize_callsign(s: str) -> str:
    cleaned = s.strip().upper()
    if not _VALID.fullmatch(cleaned):
        raise ValueError(f"invalid callsign: {s!r}")
    return cleaned


def pack_callsign(s: str) -> bytes:
    text = normalize_callsign(s).ljust(_WIDTH)
    value = 0
    for ch in text:
        value = (value << 6) | _INDEX[ch]
    value <<= 4  # 60 bits -> 64 bits, zero pad at the end
    return value.to_bytes(_PACKED_LEN, "big")


def unpack_callsign(b: bytes) -> str:
    if len(b) != _PACKED_LEN:
        raise ValueError(f"packed callsign must be {_PACKED_LEN} bytes, got {len(b)}")
    value = int.from_bytes(b, "big") >> 4
    chars = []
    for shift in range((_WIDTH - 1) * 6, -1, -6):
        code = (value >> shift) & 0x3F
        if code >= len(_CHARSET):
            raise ValueError(f"invalid callsign code {code}")
        chars.append(_CHARSET[code])
    return "".join(chars).rstrip(" ")
