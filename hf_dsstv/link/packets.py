"""Link-layer packets filling one LDPC codeword payload.

Layout: type(1) | transfer_id(1) | index(2, big-endian) | payload (size-6,
zero-padded) | crc16(2, big-endian). The CRC covers all preceding bytes.
"""
from dataclasses import dataclass
from enum import IntEnum

from hf_dsstv.link.crc import crc16

PACKET_OVERHEAD = 6


class PacketType(IntEnum):
    IMAGE_HEADER = 1
    DATA = 2
    CONNECT = 3
    ACCEPT = 4
    ACK = 5
    DISCONNECT = 6
    COMPACT_HEADER = 7
    OVER = 8


@dataclass
class Packet:
    ptype: PacketType
    transfer_id: int
    index: int
    payload: bytes


def pack_packet(pkt: Packet, size: int) -> bytes:
    if size < PACKET_OVERHEAD:
        raise ValueError(f"packet size must be at least {PACKET_OVERHEAD}")
    if not 0 <= pkt.transfer_id <= 255:
        raise ValueError(f"transfer_id out of range: {pkt.transfer_id}")
    if not 0 <= pkt.index <= 65535:
        raise ValueError(f"index out of range: {pkt.index}")
    capacity = size - PACKET_OVERHEAD
    if len(pkt.payload) > capacity:
        raise ValueError(f"payload too long: {len(pkt.payload)} > {capacity}")
    body = (
        bytes([int(pkt.ptype), pkt.transfer_id])
        + pkt.index.to_bytes(2, "big")
        + bytes(pkt.payload).ljust(capacity, b"\x00")
    )
    return body + crc16(body).to_bytes(2, "big")


def unpack_packet(data: bytes) -> Packet | None:
    if len(data) < PACKET_OVERHEAD:
        return None
    body, tail = data[:-2], data[-2:]
    if crc16(body) != int.from_bytes(tail, "big"):
        return None
    try:
        ptype = PacketType(body[0])
    except ValueError:
        return None
    return Packet(
        ptype=ptype,
        transfer_id=body[1],
        index=int.from_bytes(body[2:4], "big"),
        payload=bytes(body[4:]),
    )
