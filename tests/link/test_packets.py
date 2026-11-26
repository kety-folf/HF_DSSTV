import pytest

from hf_dsstv.link.crc import crc16
from hf_dsstv.link.callsign import normalize_callsign, pack_callsign, unpack_callsign
from hf_dsstv.link.packets import Packet, PacketType, pack_packet, unpack_packet


def test_crc_check_value():
    assert crc16(b"123456789") == 0x29B1


def test_crc_empty_is_init_value():
    assert crc16(b"") == 0xFFFF


def test_callsign_normalise_and_pack():
    assert normalize_callsign(" zl4dog/p ") == "ZL4DOG/P"
    assert unpack_callsign(pack_callsign("ZL4DOG/P")) == "ZL4DOG/P"
    assert len(pack_callsign("ZL4DOG")) == 8
    for bad in ["ZL4DOGXXXXX", "ZL4-DOG", ""]:
        with pytest.raises(ValueError):
            normalize_callsign(bad)


def test_cq_is_allowed_callsign():
    assert normalize_callsign("cq") == "CQ"
    assert unpack_callsign(pack_callsign("CQ")) == "CQ"


def test_pack_callsign_normalises_first():
    assert pack_callsign(" zl4dog ") == pack_callsign("ZL4DOG")


def test_pack_callsign_rejects_invalid():
    with pytest.raises(ValueError):
        pack_callsign("ZL4-DOG")


def test_unpack_callsign_rejects_invalid_code():
    # 6-bit code 38 (>= charset size) in the first character slot
    bad = bytes([0b11100000]) + bytes(7)
    with pytest.raises(ValueError):
        unpack_callsign(bad)


def test_unpack_callsign_rejects_wrong_length():
    with pytest.raises(ValueError):
        unpack_callsign(bytes(7))


def test_packet_roundtrip_and_crc():
    pkt = Packet(PacketType.DATA, 7, 513, b"hello")
    raw = pack_packet(pkt, 42)
    assert len(raw) == 42
    back = unpack_packet(raw)
    assert back.ptype == PacketType.DATA and back.transfer_id == 7 and back.index == 513
    assert back.payload[:5] == b"hello" and len(back.payload) == 36
    corrupt = bytearray(raw)
    corrupt[10] ^= 1
    assert unpack_packet(bytes(corrupt)) is None
    with pytest.raises(ValueError):
        pack_packet(Packet(PacketType.DATA, 0, 0, b"x" * 37), 42)


def test_packet_layout_is_big_endian_with_crc_tail():
    raw = pack_packet(Packet(PacketType.ACK, 0xAB, 0x0102, b"\x55"), 10)
    assert raw[0] == int(PacketType.ACK)
    assert raw[1] == 0xAB
    assert raw[2:4] == b"\x01\x02"
    assert raw[4] == 0x55
    assert raw[4:8] == b"\x55\x00\x00\x00"
    assert raw[8:10] == crc16(raw[:8]).to_bytes(2, "big")


def test_packet_zero_pads_payload():
    raw = pack_packet(Packet(PacketType.CONNECT, 1, 0, b"ab"), 12)
    back = unpack_packet(raw)
    assert back.payload == b"ab" + bytes(4)


def test_unpack_rejects_unknown_type():
    body = bytes([99, 0, 0, 0, 0, 0])
    raw = body + crc16(body).to_bytes(2, "big")
    assert unpack_packet(raw) is None


def test_unpack_rejects_short_input():
    assert unpack_packet(b"\x01\x02") is None


def test_transfer_id_range_enforced():
    with pytest.raises(ValueError):
        pack_packet(Packet(PacketType.DATA, 256, 0, b""), 20)
    with pytest.raises(ValueError):
        pack_packet(Packet(PacketType.DATA, -1, 0, b""), 20)
    pack_packet(Packet(PacketType.DATA, 255, 0, b""), 20)


def test_index_range_enforced():
    with pytest.raises(ValueError):
        pack_packet(Packet(PacketType.DATA, 0, 65536, b""), 20)
    with pytest.raises(ValueError):
        pack_packet(Packet(PacketType.DATA, 0, -1, b""), 20)
    pack_packet(Packet(PacketType.DATA, 0, 65535, b""), 20)
