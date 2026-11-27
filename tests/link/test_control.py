import pytest

from hf_dsstv.link.callsign import pack_callsign
from hf_dsstv.link.control import (
    Accept,
    Ack,
    Connect,
    Disconnect,
    DisconnectReason,
    Over,
    from_packet,
    to_packet,
)
from hf_dsstv.link.packets import Packet, PacketType, pack_packet, unpack_packet

MESSAGES = [
    Connect("ZL1ABC", "ZL2XYZ", 7, attempt=2, max_profile_id=2),
    Accept("ZL2XYZ", "ZL1ABC", 7, profile_id=1, snr_db=-5),
    Ack("ZL2XYZ", "ZL1ABC", 7, received=300, needed=1000, decoded=True, snr_db=12),
    Ack("ZL2XYZ", "ZL1ABC", 255, received=0, needed=65535, decoded=False, snr_db=-128),
    Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.BLOCKED),
    Over("ZL1ABC", "ZL2XYZ", 7, frames_in_burst=48),
]


def _roundtrip(msg, size=42):
    return from_packet(unpack_packet(pack_packet(to_packet(msg), size)))


@pytest.mark.parametrize("msg", MESSAGES, ids=lambda m: type(m).__name__)
def test_roundtrip(msg):
    pkt = to_packet(msg)
    assert pkt.transfer_id == msg.session_id
    assert pkt.index == 0
    assert len(pkt.payload) <= 36
    assert _roundtrip(msg) == msg


def test_over_roundtrips_in_fast_slot():
    msg = Over("ZL1ABC", "ZL2XYZ", 3, frames_in_burst=5)
    assert _roundtrip(msg, size=63) == msg


def test_snr_clamps():
    assert _roundtrip(Accept("A1A", "B1B", 1, profile_id=0, snr_db=300)).snr_db == 127
    assert _roundtrip(Accept("A1A", "B1B", 1, profile_id=0, snr_db=-300)).snr_db == -128


def test_packet_types():
    assert PacketType.OVER == 8
    assert to_packet(Over("A1A", "B1B", 1, 1)).ptype == PacketType.OVER
    assert to_packet(Connect("A1A", "B1B", 1, 0, 2)).ptype == PacketType.CONNECT


def test_data_packet_is_none():
    assert from_packet(Packet(PacketType.DATA, 1, 0, b"\x00" * 36)) is None


def test_bad_callsign_code_is_none():
    bad = b"\xff" * 8 + pack_callsign("B1B") + bytes([0, 2])
    assert from_packet(Packet(PacketType.CONNECT, 1, 0, bad)) is None


def test_empty_callsign_is_none():
    payload = pack_callsign("A1A")[:0] + b"\x00" * 8 + pack_callsign("B1B") + bytes([0, 2])
    assert from_packet(Packet(PacketType.CONNECT, 1, 0, payload)) is None


def test_short_payload_is_none():
    payload = pack_callsign("A1A") + pack_callsign("B1B") + bytes([0])
    assert from_packet(Packet(PacketType.CONNECT, 1, 0, payload)) is None


def test_bad_reason_is_none():
    payload = pack_callsign("A1A") + pack_callsign("B1B") + bytes([9])
    assert from_packet(Packet(PacketType.DISCONNECT, 1, 0, payload)) is None
