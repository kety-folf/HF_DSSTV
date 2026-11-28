"""Connected-mode control messages carried in link packets.

Payload layout (big-endian): from(8) | to(8) | fields...  The session id is
stored in the packet's transfer_id; index is always 0. Trailing payload bytes
(zero padding to the slot capacity) are ignored on decode.
"""
import struct
from dataclasses import dataclass
from enum import IntEnum

from hf_dsstv.link.callsign import pack_callsign, unpack_callsign
from hf_dsstv.link.packets import Packet, PacketType


class DisconnectReason(IntEnum):
    DONE = 0
    ABORT = 1
    TIMEOUT = 2
    DECLINED = 3
    BLOCKED = 4


@dataclass(frozen=True)
class Connect:
    """CONNECT: fields after the callsigns are attempt (u8) | max_profile_id (u8).

    max_profile_id (payload byte 17, all 8 bits) also carries the operator's
    family choice: the sender offers the top rung of its family (PSK8 = 4 for
    family A, QAM32 = 5 for family B), and the receiver decodes the family from
    it (session.profile_select.offered_family). Ids 0..5 are in use; 6..255
    are spare, so the byte has room for all six profiles.
    """
    from_call: str
    to_call: str
    session_id: int
    attempt: int
    max_profile_id: int


@dataclass(frozen=True)
class Accept:
    from_call: str
    to_call: str
    session_id: int
    profile_id: int
    snr_db: int


@dataclass(frozen=True)
class Ack:
    from_call: str
    to_call: str
    session_id: int
    received: int
    needed: int
    decoded: bool
    snr_db: int


@dataclass(frozen=True)
class Disconnect:
    from_call: str
    to_call: str
    session_id: int
    reason: DisconnectReason


@dataclass(frozen=True)
class Over:
    from_call: str
    to_call: str
    session_id: int
    frames_in_burst: int


ControlMessage = Connect | Accept | Ack | Disconnect | Over

_CALLS = 16


def _snr(v: int) -> int:
    return max(-128, min(127, int(v)))


# type -> (ptype, struct format of the fields after the callsigns)
_SPEC = {
    Connect: (PacketType.CONNECT, ">BB"),
    Accept: (PacketType.ACCEPT, ">Bb"),
    Ack: (PacketType.ACK, ">HHBb"),
    Disconnect: (PacketType.DISCONNECT, ">B"),
    Over: (PacketType.OVER, ">B"),
}
_BY_PTYPE = {ptype: (cls, fmt) for cls, (ptype, fmt) in _SPEC.items()}


def _fields(msg) -> tuple:
    if isinstance(msg, Connect):
        return (msg.attempt, msg.max_profile_id)
    if isinstance(msg, Accept):
        return (msg.profile_id, _snr(msg.snr_db))
    if isinstance(msg, Ack):
        return (msg.received, msg.needed, int(bool(msg.decoded)), _snr(msg.snr_db))
    if isinstance(msg, Disconnect):
        return (int(msg.reason),)
    return (msg.frames_in_burst,)


def to_packet(msg: ControlMessage) -> Packet:
    ptype, fmt = _SPEC[type(msg)]
    payload = (
        pack_callsign(msg.from_call)
        + pack_callsign(msg.to_call)
        + struct.pack(fmt, *_fields(msg))
    )
    return Packet(ptype=ptype, transfer_id=msg.session_id, index=0, payload=payload)


def from_packet(pkt: Packet) -> ControlMessage | None:
    spec = _BY_PTYPE.get(pkt.ptype)
    if spec is None:
        return None
    cls, fmt = spec
    need = _CALLS + struct.calcsize(fmt)
    if len(pkt.payload) < need:
        return None
    try:
        frm = unpack_callsign(pkt.payload[0:8])
        to = unpack_callsign(pkt.payload[8:16])
    except ValueError:
        return None
    if not frm or not to:
        return None
    vals = struct.unpack(fmt, pkt.payload[_CALLS:need])
    head = (frm, to, pkt.transfer_id)
    if cls is Ack:
        if vals[2] > 1:
            return None
        return Ack(*head, vals[0], vals[1], bool(vals[2]), vals[3])
    if cls is Disconnect:
        try:
            return Disconnect(*head, DisconnectReason(vals[0]))
        except ValueError:
            return None
    return cls(*head, *vals)
