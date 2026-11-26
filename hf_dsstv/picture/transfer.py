"""Broadcast transfer planning (TX) and reassembly (RX), headless.

Wire formats (all big-endian)
    Compact header payload (25 B, COMPACT_HEADER packet, index 0):
        pack_callsign(from)(8) | pack_callsign(to)(8) | codec(1) | width(2) |
        height(2) | length(4)
    Full header (IMAGE_HEADER packets): index 0 carries the 25 compact fields
    plus n_parts(1) (total IMAGE_HEADER packets including index 0) and
    thumb_len(2); indices 1.. carry the thumbnail in order, ``size - 6`` bytes
    per packet (the last one zero padded).
    DATA packets carry one fountain packet each; ``index`` is the packet order
    number handed to ``FountainEncoder.packet``.

The profile id is not in the header payloads: it comes from the frame header
(``DecodedFrame.profile``).

Plan layout (see ``plan_broadcast``): full header frames, data frames with a
compact-header frame after every 8 data frames, and one more copy of the full
header after half of the data frames. Frames always hold exactly
``profile.codewords_per_frame`` packets. Spare slots are filled with extra
repair packets (data) or a compact header packet (full-header frames).
"""
from __future__ import annotations

import math
from dataclasses import dataclass, replace

from hf_dsstv.link.callsign import pack_callsign, unpack_callsign
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import PACKET_OVERHEAD, Packet, PacketType, pack_packet, unpack_packet
from hf_dsstv.modem import params
from hf_dsstv.modem.frames import DecodedFrame
from hf_dsstv.modem.params import PROFILE_BY_ID, Profile
from hf_dsstv.picture.fountain import FountainDecoder, FountainEncoder, symbol_size

CODEC_WEBP = 1
COMPACT_LEN = 25
DATA_FRAMES_PER_COMPACT = 8
MAX_BUFFERED_PACKETS = 2000


@dataclass
class ImageHeader:
    from_call: str
    to_call: str  # "CQ" for broadcast
    transfer_id: int
    profile_id: int
    width: int
    height: int
    length: int
    thumbnail: bytes = b""


# ---------------------------------------------------------------- events
@dataclass
class HeaderReceived:
    header: ImageHeader


@dataclass
class ThumbnailReceived:
    transfer_id: int
    webp: bytes


@dataclass
class Progress:
    transfer_id: int
    received: int
    k: int


@dataclass
class ImageComplete:
    transfer_id: int
    header: ImageHeader
    webp: bytes


TransferEvent = HeaderReceived | ThumbnailReceived | Progress | ImageComplete


# ---------------------------------------------------------------- header coding
def _compact_bytes(h: ImageHeader) -> bytes:
    return (
        pack_callsign(h.from_call)
        + pack_callsign(h.to_call)
        + bytes([CODEC_WEBP])
        + h.width.to_bytes(2, "big")
        + h.height.to_bytes(2, "big")
        + h.length.to_bytes(4, "big")
    )


def _parse_compact(b: bytes, transfer_id: int, profile_id: int) -> ImageHeader:
    if len(b) < COMPACT_LEN:
        raise ValueError("short compact header")
    return ImageHeader(
        from_call=unpack_callsign(b[0:8]),
        to_call=unpack_callsign(b[8:16]),
        transfer_id=transfer_id,
        profile_id=profile_id,
        width=int.from_bytes(b[17:19], "big"),
        height=int.from_bytes(b[19:21], "big"),
        length=int.from_bytes(b[21:25], "big"),
    )


def _validate(header: ImageHeader) -> Profile:
    prof = PROFILE_BY_ID.get(header.profile_id)
    if prof is None:
        raise ValueError(f"unknown profile id {header.profile_id}")
    if header.length <= 0:
        raise ValueError("image length must be positive")
    return prof


def _thumb_chunks(thumb: bytes, size: int) -> list[bytes]:
    cap = size - PACKET_OVERHEAD
    return [thumb[i:i + cap] for i in range(0, len(thumb), cap)]


def _n_header_packets(thumb_len: int, size: int) -> int:
    return 1 + math.ceil(thumb_len / (size - PACKET_OVERHEAD))


# ---------------------------------------------------------------- plan layout
# Slot kinds: ("full", i) full header packet i, ("compact",), ("data",).
def _layout(n_data: int, cw: int, n_hdr: int) -> list[tuple[FrameClass, list[tuple]]]:
    """Frame layout shared by plan_broadcast and estimate_airtime_s."""
    head: list[tuple[FrameClass, list[tuple]]] = []

    def full_header_frames() -> list[tuple[FrameClass, list[tuple]]]:
        out = []
        for s in range(0, n_hdr, cw):
            slots = [("full", i) for i in range(s, min(s + cw, n_hdr))]
            slots += [("compact",)] * (cw - len(slots))
            out.append((FrameClass.HEADER, slots))
        return out

    body: list[tuple[FrameClass, list[tuple]]] = []
    remaining = n_data
    data_frames = 0
    while remaining > 0:
        body.append((FrameClass.DATA, [("data",)] * cw))
        remaining -= cw
        data_frames += 1
        if data_frames % DATA_FRAMES_PER_COMPACT == 0 and remaining > 0:
            body.append((FrameClass.HEADER, [("compact",)] + [("data",)] * (cw - 1)))
            remaining -= cw - 1
    # repeat of the full header after half of the data frames
    half = max(1, data_frames // 2)
    seen = 0
    cut = len(body)
    for i, (fc, _) in enumerate(body):
        if fc == FrameClass.DATA:
            seen += 1
            if seen == half:
                cut = i + 1
                break
    return full_header_frames() + body[:cut] + full_header_frames() + body[cut:] + head


def _n_data_packets(k: int, redundancy: float) -> int:
    return math.ceil(k * (1 + redundancy))


def plan_broadcast(
    image_bytes: bytes, header: ImageHeader, redundancy: float = 0.25
) -> list[tuple[FrameClass, list[bytes]]]:
    """Frame-by-frame packet bytes for ``frames.build_frame``."""
    prof = _validate(header)
    if len(image_bytes) != header.length:
        raise ValueError("header.length does not match the image size")
    if redundancy < 0:
        raise ValueError("redundancy must be >= 0")
    size = prof.info_bytes_per_codeword
    cap = size - PACKET_OVERHEAD
    thumb = bytes(header.thumbnail)
    chunks = _thumb_chunks(thumb, size)
    n_hdr = 1 + len(chunks)
    if n_hdr > 255 or len(thumb) > 65535:
        raise ValueError("thumbnail too large")
    tid = header.transfer_id

    enc = FountainEncoder(bytes(image_bytes), symbol_size(prof))
    n_data = _n_data_packets(enc.k, redundancy)
    layout = _layout(n_data, prof.codewords_per_frame, n_hdr)

    compact = pack_packet(Packet(PacketType.COMPACT_HEADER, tid, 0, _compact_bytes(header)), size)
    full: list[bytes] = [
        pack_packet(
            Packet(
                PacketType.IMAGE_HEADER, tid, 0,
                _compact_bytes(header) + bytes([n_hdr]) + len(thumb).to_bytes(2, "big"),
            ),
            size,
        )
    ]
    for i, c in enumerate(chunks, start=1):
        full.append(pack_packet(Packet(PacketType.IMAGE_HEADER, tid, i, c), size))
    assert all(len(c) <= cap for c in chunks)

    order = 0
    plan: list[tuple[FrameClass, list[bytes]]] = []
    for fc, slots in layout:
        pkts: list[bytes] = []
        for slot in slots:
            if slot[0] == "full":
                pkts.append(full[slot[1]])
            elif slot[0] == "compact":
                pkts.append(compact)
            else:
                pkts.append(
                    pack_packet(Packet(PacketType.DATA, tid, order, enc.packet(order)), size)
                )
                order += 1
        plan.append((fc, pkts))
    return plan


def estimate_airtime_s(n_bytes: int, header: ImageHeader, redundancy: float) -> float:
    """Airtime of ``plan_broadcast`` without fountain-encoding anything."""
    prof = _validate(header)
    size = prof.info_bytes_per_codeword
    k = math.ceil(n_bytes / symbol_size(prof))
    n_hdr = _n_header_packets(len(header.thumbnail), size)
    frames = len(_layout(_n_data_packets(k, redundancy), prof.codewords_per_frame, n_hdr))
    return frames * (params.FRAME_SYMBOLS * params.NSYM) / params.FS


# ---------------------------------------------------------------- receiver
class _Transfer:
    def __init__(self, key: tuple[str, int], header: ImageHeader, profile: Profile):
        self.key = key
        self.header = header
        self.profile = profile
        self.sym = symbol_size(profile)
        self.k = math.ceil(header.length / self.sym)
        self.decoder: FountainDecoder | None = FountainDecoder(header.length, self.sym)
        self.seen: set[int] = set()
        self.complete = False
        self.thumb_done = False


class TransferReceiver:
    def __init__(self) -> None:
        self._transfers: dict[tuple[str, int], _Transfer] = {}
        self._tid_key: dict[int, tuple[str, int]] = {}
        self._pending_data: dict[int, list[tuple[int, bytes]]] = {}
        self._thumb_parts: dict[int, dict[int, bytes]] = {}
        # tid -> (key, n_parts, thumb_len) from a full-header index 0
        self._thumb_meta: dict[int, tuple[tuple[str, int], int, int]] = {}

    def add_frame(self, frame: DecodedFrame) -> list[TransferEvent]:
        events: list[TransferEvent] = []
        touched: dict[tuple[str, int], _Transfer] = {}
        for raw in frame.payloads:
            if raw is None:
                continue
            pkt = unpack_packet(raw)
            if pkt is None:
                continue
            try:
                self._handle(pkt, frame.profile, events, touched)
            except ValueError:
                continue
        for t in touched.values():
            if not t.complete and t.decoder is not None:
                events.append(Progress(t.header.transfer_id, t.decoder.received, t.k))
        return events

    # -- packet routing
    def _handle(self, pkt: Packet, profile: Profile, events: list, touched: dict) -> None:
        if pkt.ptype == PacketType.COMPACT_HEADER:
            h = _parse_compact(pkt.payload, pkt.transfer_id, profile.id)
            self._on_header(h, profile, events, touched)
        elif pkt.ptype == PacketType.IMAGE_HEADER:
            if pkt.index == 0:
                p = pkt.payload
                h = _parse_compact(p, pkt.transfer_id, profile.id)
                n_parts = p[25]
                thumb_len = int.from_bytes(p[26:28], "big")
                key = (h.from_call, h.transfer_id)
                if n_parts < 1:
                    return
                self._thumb_meta[pkt.transfer_id] = (key, n_parts, thumb_len)
                self._on_header(h, profile, events, touched)
            else:
                self._thumb_parts.setdefault(pkt.transfer_id, {})[pkt.index] = pkt.payload
            self._check_thumbnail(pkt.transfer_id, events)
        elif pkt.ptype == PacketType.DATA:
            key = self._tid_key.get(pkt.transfer_id)
            t = self._transfers.get(key) if key else None
            if t is None:
                buf = self._pending_data.setdefault(pkt.transfer_id, [])
                if len(buf) < MAX_BUFFERED_PACKETS:
                    buf.append((pkt.index, pkt.payload))
            else:
                self._feed(t, pkt.index, pkt.payload, events, touched)

    def _on_header(self, h: ImageHeader, profile: Profile, events: list, touched: dict) -> None:
        if h.length <= 0:
            return
        key = (h.from_call, h.transfer_id)
        if key in self._transfers:
            return
        t = _Transfer(key, h, profile)
        self._transfers[key] = t
        self._tid_key[h.transfer_id] = key
        events.append(HeaderReceived(replace(h)))
        for index, payload in self._pending_data.pop(h.transfer_id, []):
            self._feed(t, index, payload, events, touched)

    def _feed(self, t: _Transfer, index: int, payload: bytes, events: list, touched: dict) -> None:
        if t.complete or t.decoder is None or index in t.seen:
            return
        t.seen.add(index)
        out = t.decoder.add(payload[: t.sym + 4])
        touched[t.key] = t
        if out is not None and len(out) >= t.header.length:
            t.complete = True
            t.decoder = None
            events.append(ImageComplete(t.header.transfer_id, t.header, out[: t.header.length]))

    def _check_thumbnail(self, tid: int, events: list) -> None:
        meta = self._thumb_meta.get(tid)
        if meta is None:
            return
        key, n_parts, thumb_len = meta
        t = self._transfers.get(key)
        if t is None or t.thumb_done:
            return
        parts = self._thumb_parts.get(tid, {})
        if not all(i in parts for i in range(1, n_parts)):
            return
        data = b"".join(parts[i] for i in range(1, n_parts))[:thumb_len]
        t.thumb_done = True
        if thumb_len > 0:
            t.header.thumbnail = data
            events.append(ThumbnailReceived(tid, data))
