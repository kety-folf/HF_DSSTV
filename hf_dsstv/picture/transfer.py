"""Broadcast transfer planning (TX) and reassembly (RX), headless.

Wire formats (all big-endian)
    Compact header payload (27 B, COMPACT_HEADER packet, index 0):
        pack_callsign(from)(8) | pack_callsign(to)(8) | codec(1) | width(2) |
        height(2) | length(4) | strip_index(1) | strip_count(1)
    Full header (one IMAGE_HEADER packet, index 0): the same 27 compact fields.
    No thumbnail is sent (stage 3 Task 1b): the receiving PC makes one from
    the decoded file. IMAGE_HEADER packets with an index other than 0 are
    ignored.
    DATA packets carry one fountain packet each; ``index`` is the packet order
    number handed to ``FountainEncoder.packet``.

The profile id is not in the header payloads: it comes from the frame header
(``DecodedFrame.profile``).

Limitation: DATA packets carry only the 1-byte transfer_id, not the sender,
so the receiver cannot tell apart simultaneous active transfers from
different calls that share an id. It routes to the most recently seen header
and emits ``TransferConflict``; see ``TransferReceiver``.

Plan layout (see ``plan_broadcast``): one full-header frame, data frames with
a compact-header frame after every 8 data frames, and one more full-header
frame after half of the data frames. Frames always hold exactly
``profile.codewords_per_frame`` packets. Spare slots are filled with extra
repair packets (data) or a compact header packet (full-header frames).
"""
from __future__ import annotations

import math
from dataclasses import KW_ONLY, dataclass, replace

from hf_dsstv.link.callsign import normalize_callsign, pack_callsign, unpack_callsign
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import Packet, PacketType, pack_packet, unpack_packet
from hf_dsstv.modem import params
from hf_dsstv.modem.frames import DecodedFrame
from hf_dsstv.modem.params import PROFILE_BY_ID, Profile
from hf_dsstv.picture.fountain import FountainDecoder, FountainEncoder, pool_size, symbol_size

CODEC_WEBP = 1
COMPACT_LEN = 27  # 25 fields + strip_index(1) + strip_count(1); strip_count 0 = whole picture
FULL_HEADER_LEN = COMPACT_LEN  # the IMAGE_HEADER payload (no thumbnail fields since Task 1b)
FULL_HEADER_PACKETS = 1  # IMAGE_HEADER packets per full header
DATA_FRAMES_PER_COMPACT = 8
MAX_BUFFERED_PACKETS = 2000
MAX_IMAGE_BYTES = 256 * 1024  # sanity bound on header length (k stays well inside the pool)


@dataclass
class ImageHeader:
    from_call: str
    to_call: str  # "CQ" for broadcast
    transfer_id: int
    profile_id: int
    width: int
    height: int
    length: int
    # keyword-only, so a stale positional thumbnail argument fails loudly instead of
    # landing in strip_index (the thumbnail field was removed in stage 3 Task 1b)
    _: KW_ONLY
    strip_index: int = 0  # 0-based row band of a striped picture
    strip_count: int = 0  # 0 = whole picture (not striped)


# ---------------------------------------------------------------- events
@dataclass
class HeaderReceived:
    header: ImageHeader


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


@dataclass
class TransferConflict:
    """Two active transfers from different calls share a transfer_id."""
    transfer_id: int
    calls: tuple[str, ...]


TransferEvent = HeaderReceived | Progress | ImageComplete | TransferConflict


# ---------------------------------------------------------------- header coding
def _compact_bytes(h: ImageHeader) -> bytes:
    return (
        pack_callsign(h.from_call)
        + pack_callsign(h.to_call)
        + bytes([CODEC_WEBP])
        + h.width.to_bytes(2, "big")
        + h.height.to_bytes(2, "big")
        + h.length.to_bytes(4, "big")
        + bytes([h.strip_index, h.strip_count])
    )


def _parse_compact(b: bytes, transfer_id: int, profile_id: int) -> ImageHeader:
    if len(b) < COMPACT_LEN:
        raise ValueError("short compact header")
    strip_count = b[26]
    strip_index = b[25]
    if strip_count and strip_index >= strip_count:
        raise ValueError("strip index out of range")
    return ImageHeader(
        from_call=unpack_callsign(b[0:8]),
        to_call=unpack_callsign(b[8:16]),
        transfer_id=transfer_id,
        profile_id=profile_id,
        width=int.from_bytes(b[17:19], "big"),
        height=int.from_bytes(b[19:21], "big"),
        length=int.from_bytes(b[21:25], "big"),
        strip_index=strip_index,
        strip_count=strip_count,
    )


def _validate(header: ImageHeader) -> Profile:
    prof = PROFILE_BY_ID.get(header.profile_id)
    if prof is None:
        raise ValueError(f"unknown profile id {header.profile_id}")
    if not 0 < header.length <= MAX_IMAGE_BYTES:
        raise ValueError(f"image length must be in 1..{MAX_IMAGE_BYTES}")
    return prof


def _check_redundancy(redundancy: float) -> None:
    if not 0 <= redundancy <= 1:
        raise ValueError("redundancy must be in [0, 1]")


def _data_slots(layout) -> int:
    return sum(slot[0] == "data" for _, slots in layout for slot in slots)


# ---------------------------------------------------------------- plan layout
# Slot kinds: ("full",) the full header packet, ("compact",), ("data",).
def _layout(n_data: int, cw: int) -> list[tuple[FrameClass, list[tuple]]]:
    """Frame layout shared by plan_broadcast and estimate_airtime_s."""

    def full_header_frames() -> list[tuple[FrameClass, list[tuple]]]:
        # FULL_HEADER_PACKETS (1) always fits one frame; spare slots carry the compact header
        return [(FrameClass.HEADER, [("full",)] + [("compact",)] * (cw - FULL_HEADER_PACKETS))]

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
    return full_header_frames() + body[:cut] + full_header_frames() + body[cut:]


def _n_data_packets(k: int, redundancy: float) -> int:
    return math.ceil(k * (1 + redundancy))


# ---------------------------------------------------------------- packet builders
def compact_header_packet(header: ImageHeader, packet_size: int) -> bytes:
    """One COMPACT_HEADER packet (index 0) of ``packet_size`` bytes."""
    return pack_packet(
        Packet(PacketType.COMPACT_HEADER, header.transfer_id, 0, _compact_bytes(header)), packet_size
    )


def full_header_packet(header: ImageHeader, packet_size: int) -> bytes:
    """The full header: one IMAGE_HEADER packet (index 0) of ``packet_size`` bytes
    carrying the compact fields (no thumbnail)."""
    return pack_packet(
        Packet(PacketType.IMAGE_HEADER, header.transfer_id, 0, _compact_bytes(header)), packet_size
    )


def data_packet(transfer_id: int, order: int, fountain_packet: bytes, packet_size: int) -> bytes:
    """One DATA packet; ``order`` is the index handed to ``FountainEncoder.packet``."""
    return pack_packet(Packet(PacketType.DATA, transfer_id, order, fountain_packet), packet_size)


def plan_broadcast(
    image_bytes: bytes, header: ImageHeader, redundancy: float = 0.25
) -> list[tuple[FrameClass, list[bytes]]]:
    """Frame-by-frame packet bytes for ``frames.build_frame``."""
    prof = _validate(header)
    if len(image_bytes) != header.length:
        raise ValueError("header.length does not match the image size")
    _check_redundancy(redundancy)
    size = prof.info_bytes_per_codeword
    full = full_header_packet(header, size)
    tid = header.transfer_id

    enc = FountainEncoder(bytes(image_bytes), symbol_size(prof))
    n_data = _n_data_packets(enc.k, redundancy)
    layout = _layout(n_data, prof.codewords_per_frame)
    if _data_slots(layout) > pool_size(enc.k):
        raise ValueError("plan needs more fountain packets than the encoder can supply")

    compact = compact_header_packet(header, size)

    order = 0
    plan: list[tuple[FrameClass, list[bytes]]] = []
    for fc, slots in layout:
        pkts: list[bytes] = []
        for slot in slots:
            if slot[0] == "full":
                pkts.append(full)
            elif slot[0] == "compact":
                pkts.append(compact)
            else:
                pkts.append(data_packet(tid, order, enc.packet(order), size))
                order += 1
        plan.append((fc, pkts))
    return plan


def estimate_airtime_s(n_bytes: int, header: ImageHeader, redundancy: float) -> float:
    """Airtime of ``plan_broadcast`` without fountain-encoding anything."""
    prof = _validate(header)
    _check_redundancy(redundancy)
    if n_bytes <= 0:
        raise ValueError("n_bytes must be positive")
    k = math.ceil(n_bytes / symbol_size(prof))
    layout = _layout(_n_data_packets(k, redundancy), prof.codewords_per_frame)
    if _data_slots(layout) > pool_size(k):
        raise ValueError("plan needs more fountain packets than the encoder can supply")
    frames = len(layout)
    return frames * params.FRAME_SECONDS


# ---------------------------------------------------------------- receiver
class _Transfer:
    def __init__(self, key: tuple[str, int], header: ImageHeader, profile: Profile, now: int):
        self.key = key
        self.header = header
        self.profile = profile
        self.sym = symbol_size(profile)
        self.k = math.ceil(header.length / self.sym)
        self.decoder: FountainDecoder | None = FountainDecoder(header.length, self.sym)
        self.seen: set[int] = set()
        self.complete = False
        self.last_frame = now

    def same_as(self, h: ImageHeader, profile: Profile) -> bool:
        o = self.header
        return (
            o.length == h.length and o.width == h.width and o.height == h.height
            and o.to_call == h.to_call and self.profile.id == profile.id
        )


class TransferReceiver:
    """Reassembles pictures from decoded frames.

    Lifecycle: a header for (from_call, transfer_id) that differs from the
    stored transfer (length, size, destination, profile) replaces it; one that
    matches is the same broadcast still running (and is ignored once complete).
    Transfers and buffers that receive nothing for ``expire_frames`` frames are
    dropped (frame count, no wall clock). ``reset`` and ``forget`` clear state
    explicitly.

    Known limitation: DATA packets carry only the 1-byte transfer_id, not the sender. When two active transfers from different calls
    share a tid, packets are routed to the one whose header was seen most
    recently and a ``TransferConflict`` event is emitted (once per pair). Such
    interleaving can corrupt both pictures; it cannot be resolved by the
    receiver.
    """

    def __init__(self, expire_frames: int = 200) -> None:
        self.expire_frames = expire_frames
        self.reset()

    # -- public lifecycle
    def reset(self) -> None:
        self._frame_no = 0
        self._transfers: dict[tuple[str, int], _Transfer] = {}
        self._tid_key: dict[int, tuple[str, int]] = {}
        self._pending_data: dict[int, list[tuple[int, bytes]]] = {}
        self._pending_data_frame: dict[int, int] = {}
        self._conflicts: set[tuple[int, frozenset]] = set()

    def forget(self, from_call: str, transfer_id: int) -> None:
        try:
            call = normalize_callsign(from_call)
        except ValueError:
            call = from_call
        self._drop((call, transfer_id))

    def _drop(self, key: tuple[str, int]) -> None:
        self._transfers.pop(key, None)
        tid = key[1]
        if self._tid_key.get(tid) == key:
            del self._tid_key[tid]
            rest = [t for t in self._transfers.values() if t.key[1] == tid and not t.complete]
            if rest:
                self._tid_key[tid] = max(rest, key=lambda t: t.last_frame).key
        # a conflict pair lives only while both of its transfers do
        call = key[0]
        self._conflicts = {
            c for c in self._conflicts if not (c[0] == tid and call in c[1])
        }

    def _expire(self) -> None:
        limit = self.expire_frames
        for key, t in list(self._transfers.items()):
            if self._frame_no - t.last_frame > limit:
                self._drop(key)
        for tid, f in list(self._pending_data_frame.items()):
            if self._frame_no - f > limit:
                self._pending_data.pop(tid, None)
                del self._pending_data_frame[tid]

    # -- frames
    def add_frame(self, frame: DecodedFrame) -> list[TransferEvent]:
        self._frame_no += 1
        self._expire()
        events: list[TransferEvent] = []
        touched: dict[tuple[str, int], _Transfer] = {}
        for raw in frame.payloads:
            try:
                if raw is None:
                    continue
                pkt = unpack_packet(bytes(raw))
                if pkt is None:
                    continue
                self._handle(pkt, frame.profile, events, touched)
            except (KeyboardInterrupt, SystemExit):
                raise
            except BaseException:  # never raise on received data (incl. native panics)
                continue
        for t in touched.values():
            if self._transfers.get(t.key) is t and not t.complete and t.decoder is not None:
                events.append(Progress(t.header.transfer_id, t.decoder.received, t.k))
        return events

    def _active(self, tid: int) -> _Transfer | None:
        key = self._tid_key.get(tid)
        return self._transfers.get(key) if key else None

    def _handle(self, pkt: Packet, profile: Profile, events: list, touched: dict) -> None:
        tid = pkt.transfer_id
        if pkt.ptype == PacketType.COMPACT_HEADER or (
            pkt.ptype == PacketType.IMAGE_HEADER and pkt.index == 0
        ):
            # the full header carries the same fields as the compact one; IMAGE_HEADER
            # packets with index > 0 (no longer sent) are ignored
            h = _parse_compact(pkt.payload, tid, profile.id)
            self._on_header(h, profile, events, touched)
        elif pkt.ptype == PacketType.DATA:
            t = self._active(tid)
            if t is None:
                buf = self._pending_data.setdefault(tid, [])
                if len(buf) < MAX_BUFFERED_PACKETS:
                    buf.append((pkt.index, pkt.payload))
                self._pending_data_frame[tid] = self._frame_no
            else:
                t.last_frame = self._frame_no
                self._feed(t, pkt.index, pkt.payload, events, touched)

    def _on_header(
        self, h: ImageHeader, profile: Profile, events: list, touched: dict
    ) -> _Transfer | None:
        if not (0 < h.length <= MAX_IMAGE_BYTES and h.width > 0 and h.height > 0):
            return None
        key = (h.from_call, h.transfer_id)
        t = self._transfers.get(key)
        fresh = False
        if t is not None and not t.same_as(h, profile):
            self._drop(key)  # different picture under the same (call, tid)
            t = None
        if t is None:
            t = _Transfer(key, h, profile, self._frame_no)
            self._transfers[key] = t
            fresh = True
        t.last_frame = self._frame_no
        if not t.complete:
            cur = self._active(h.transfer_id)
            if cur is not None and cur.key != key and not cur.complete:
                pair = (h.transfer_id, frozenset((cur.key[0], key[0])))
                if pair not in self._conflicts:
                    self._conflicts.add(pair)
                    events.append(TransferConflict(h.transfer_id, (cur.key[0], key[0])))
            self._tid_key[h.transfer_id] = key
        elif h.transfer_id not in self._tid_key:
            self._tid_key[h.transfer_id] = key
        if fresh:
            events.append(HeaderReceived(replace(h)))
            self._pending_data_frame.pop(h.transfer_id, None)
            for index, payload in self._pending_data.pop(h.transfer_id, []):
                self._feed(t, index, payload, events, touched)
        return t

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
