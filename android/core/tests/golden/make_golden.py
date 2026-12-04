"""Golden fixtures for the Rust core (crate hfcore), generated from the Python modem.

Run from the repo root:

    .venv\\Scripts\\python.exe android\\core\\tests\\golden\\make_golden.py [group ...]

With no argument every group runs; with names only those groups run
(params link control header mapping interleave ldpc frame resample plan rx rx_units tx). The
output goes to ``data/`` next to this file. Everything is deterministic (fixed
seeds); two runs produce byte-identical files. Python is the reference and is
never modified. See README.md for the file formats.

Further generators (stage tasks 7 and 10) are added as functions registered in
GROUPS.

Subcommand ``find50`` re-runs the empirical search for each profile's ~50 %
frame-success AWGN SNR (the result is hard-coded in AWGN_CENTER_DB below).
"""
from __future__ import annotations

import hashlib
import json
import sys
import tempfile
import zlib
from pathlib import Path

import numpy as np

REPO = Path(__file__).resolve().parents[4]
if str(REPO) not in sys.path:
    sys.path.insert(0, str(REPO))

from hf_dsstv.audio.resample import StreamingDecimator, from_modem_rate, to_modem_rate  # noqa: E402
from hf_dsstv.audio.wav import read_audio, write_audio  # noqa: E402
from hf_dsstv.link.callsign import normalize_callsign, pack_callsign, unpack_callsign  # noqa: E402
from hf_dsstv.link.control import (  # noqa: E402
    Accept, Ack, Connect, Disconnect, DisconnectReason, Over, from_packet, to_packet,
)
from hf_dsstv.link.crc import crc16  # noqa: E402
from hf_dsstv.link.frame_header import (  # noqa: E402
    HEADER_SCRAMBLE, THRESHOLD, FrameClass, _H, decode_header, encode_header,
)
from hf_dsstv.link.packets import Packet, PacketType, pack_packet, unpack_packet  # noqa: E402

from hf_dsstv.modem import params as P  # noqa: E402
from hf_dsstv.modem.frames import (  # noqa: E402
    WHITENING_PRBS, FrameReceiver, build_frame, frame_coded_bits,
)
from hf_dsstv.modem.interleave import deinterleave, interleave  # noqa: E402
from hf_dsstv.modem.ldpc import LdpcCode  # noqa: E402
from hf_dsstv.modem.mapping import demap_llr, map_bits  # noqa: E402
from hf_dsstv.modem import sync as SY  # noqa: E402
from hf_dsstv.modem.ofdm_rx import demodulate  # noqa: E402
from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image  # noqa: E402
from hf_dsstv.picture.strips import encode_strips, strip_header  # noqa: E402
from hf_dsstv.picture.transfer import (  # noqa: E402
    HeaderReceived, ImageComplete, ImageHeader, TransferReceiver, plan_broadcast,
)
from hf_dsstv.sim.channel import simulate  # noqa: E402
from hf_dsstv.tools.__main__ import PEAK, RX_CHUNK, _write_plans  # noqa: E402

HERE = Path(__file__).resolve().parent
DATA = HERE / "data"
PICTURE = REPO / "testing" / "sweep" / "test_160x128.png"
CENTER = 1500.0
REDUNDANCY = 0.25
QUALITY = 60
CALL = "ZL1ABC"
SWEEP_FRAMES = 20  # transmitted frames per AWGN sweep file (whole plan if shorter)
WAV_RATE = 8000

# Empirical ~50 % frame-success AWGN SNR (dB in 2500 Hz) per profile; the sweep
# is CENTER + (-1.0, -0.5, 0, +0.5, +1.0). Found with `find50` (see report).
AWGN_CENTER_DB = {"ROBUST": -8.5, "STANDARD": -5.5, "FAST": -3.0,
                  "HYPER": 3.5, "PSK8": -2.5, "QAM32": 6.5}
SWEEP_OFFSETS_DB = (-1.0, -0.5, 0.0, 0.5, 1.0)

# Whole-file cases on the STANDARD profile (full plan): (name, channel, snr, freq_hz, ppm, seed)
CHANNEL_CASES = [
    ("rx_good", "good", 12.0, 0.0, 0.0, 301),
    ("rx_moderate", "moderate", 15.0, 0.0, 0.0, 302),
    ("rx_poor", "poor", 18.0, 0.0, 0.0, 303),
    ("rx_offset20", "awgn", 15.0, 20.0, 0.0, 304),
    ("rx_ppm100", "awgn", 15.0, 0.0, 100.0, 305),
]


# --------------------------------------------------------------------- output
_DTYPES = {"f64": "<f8", "i16": "<i2", "u8": "u1", "c128": "<c16"}


class Fixture:
    """Named arrays in one .bin plus a .json index (see README.md)."""

    def __init__(self, name: str, **meta):
        self.name = name
        self.meta = dict(meta)
        self._items: list[tuple[str, str, np.ndarray]] = []

    def add(self, key: str, arr, dtype: str) -> "Fixture":
        if dtype not in _DTYPES:
            raise ValueError(dtype)
        a = np.ascontiguousarray(np.asarray(arr).astype(_DTYPES[dtype]))
        self._items.append((key, dtype, a))
        return self

    def save(self) -> None:
        DATA.mkdir(parents=True, exist_ok=True)
        blob = bytearray()
        arrays = {}
        for key, dtype, a in self._items:
            while len(blob) % 8:
                blob.append(0)
            arrays[key] = {"dtype": dtype, "shape": list(a.shape), "offset": len(blob),
                           "nbytes": a.nbytes}
            blob += a.tobytes()
        index = {"format": "hfgolden-1", "bin": f"{self.name}.bin", "endian": "little",
                 "meta": self.meta, "arrays": arrays}
        (DATA / f"{self.name}.bin").write_bytes(bytes(blob))
        write_json(f"{self.name}.json", index)


def _jsonable(o):
    if isinstance(o, dict):
        return {str(k): _jsonable(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [_jsonable(v) for v in o]
    if isinstance(o, np.ndarray):
        return _jsonable(o.tolist())
    if isinstance(o, np.integer):
        return int(o)
    if isinstance(o, np.floating):
        return float(o)
    if isinstance(o, (bytes, bytearray)):
        return bytes(o).hex()
    return o


def write_json(filename: str, obj) -> None:
    DATA.mkdir(parents=True, exist_ok=True)
    (DATA / filename).write_text(json.dumps(_jsonable(obj), indent=1, allow_nan=False) + "\n",
                                 encoding="utf-8")


def bits_u8(rng, n: int) -> np.ndarray:
    return rng.integers(0, 2, n).astype(np.uint8)


# --------------------------------------------------------------------- params
def gen_params() -> None:
    profiles = [{"name": p.name, "id": p.id, "bits_per_cell": p.bits_per_cell,
                 "ldpc_rate": p.ldpc_rate, "codewords_per_frame": p.codewords_per_frame,
                 "info_bytes_per_codeword": p.info_bytes_per_codeword,
                 "info_bits_per_codeword": p.info_bits_per_codeword,
                 "pilot_spacing": p.pilot_spacing} for p in P.PROFILES.values()]
    write_json("params.json", {
        "FS": P.FS, "NFFT": P.NFFT, "NCP": P.NCP, "NSYM": P.NSYM, "RAMP": P.RAMP,
        "NCARRIERS": P.NCARRIERS, "CARRIER_SPACING_HZ": P.CARRIER_SPACING_HZ,
        "DEFAULT_CENTER_HZ": P.DEFAULT_CENTER_HZ, "DATA_SYMBOLS": P.DATA_SYMBOLS,
        "LDPC_N": P.LDPC_N, "HEADER_CELLS": P.HEADER_CELLS, "PILOT_SPACING": P.PILOT_SPACING,
        "FRAME_SYMBOLS": P.FRAME_SYMBOLS, "FRAME_SAMPLES": P.FRAME_SAMPLES,
        "FRAME_SECONDS": P.FRAME_SECONDS, "header_threshold": THRESHOLD,
        "profiles": profiles,
        "symbol_layout": P.symbol_layout(),
        "carrier_bins_1500": P.carrier_bins(1500.0),
        "CARRIER_GAINS": P.CARRIER_GAINS,
        "PILOT_SEQ": P.PILOT_SEQ, "REF_SEQ": P.REF_SEQ, "SC_SEQ": P.SC_SEQ,
        "HEADER_SCRAMBLE": HEADER_SCRAMBLE,
        "WHITENING_PRBS": WHITENING_PRBS[: 5 * 672],
    })


# ----------------------------------------------------------------------- link
def gen_link() -> None:
    calls = ["CQ", "ZL4DOG", "VK2/ZL1ABC", "ZL1ABC", "W1AW", "JA1YKX", "9A1CBL", "  zl2bbb ",
             "N0CALL", "DL/G4XYZ"]
    callsigns = []
    for c in calls:
        packed = pack_callsign(c)
        callsigns.append({"input": c, "normalized": normalize_callsign(c), "packed_hex": packed,
                          "unpacked": unpack_callsign(packed)})
    rng = np.random.default_rng(1001)
    crc_inputs = [b"", b"123456789", b"\x00", b"HF_DSSTV", bytes(rng.integers(0, 256, 40, dtype=np.uint8))]
    crcs = [{"data_hex": d, "crc16": crc16(d)} for d in crc_inputs]
    packets = []
    for pt in PacketType:
        for size in (6, 42, 63):
            cap = size - 6
            plen = {6: 0, 42: 30, 63: 57}[size]  # empty, partial (zero padded), full
            assert plen <= cap
            payload = bytes(rng.integers(0, 256, plen, dtype=np.uint8))
            pkt = Packet(pt, int(rng.integers(0, 256)), int(rng.integers(0, 65536)), payload)
            raw = pack_packet(pkt, size)
            back = unpack_packet(raw)
            bad = bytearray(raw)
            bad[len(bad) // 2] ^= 0x10
            packets.append({
                "ptype": int(pt), "size": size, "transfer_id": pkt.transfer_id, "index": pkt.index,
                "payload_hex": payload, "packed_hex": raw,
                "unpack_ptype": int(back.ptype), "unpack_payload_hex": back.payload,
                "corrupt_hex": bytes(bad), "corrupt_unpacks": unpack_packet(bytes(bad)) is not None,
            })
    write_json("link.json", {"callsigns": callsigns,
                             "invalid_callsigns": ["", "ZL1-ABC", "ABCDEFGHIJK", "zl 1"],
                             "crc16": crcs, "packets": packets})


def gen_control() -> None:
    """Connected-mode control messages: wire bytes at ROBUST (42) and FAST (63) slot sizes, plus
    corrupted/rejected packets that both sides must reject (Task 1)."""
    msgs = [
        Connect("ZL1ABC", "ZL2XYZ", 7, attempt=2, max_profile_id=2),
        Connect("VK2/ZL1ABC", "W1AW", 255, attempt=255, max_profile_id=200),
        Accept("ZL2XYZ", "ZL1ABC", 7, profile_id=1, snr_db=-5),
        Accept("A1A", "B1B", 0, profile_id=5, snr_db=127),
        Accept("A1A", "B1B", 1, profile_id=0, snr_db=-128),
        Ack("ZL2XYZ", "ZL1ABC", 7, received=300, needed=1000, decoded=True, snr_db=12),
        Ack("ZL2XYZ", "ZL1ABC", 255, received=65535, needed=65535, decoded=False, snr_db=-128),
        Ack("ZL2XYZ", "ZL1ABC", 1, received=0, needed=0, decoded=False, snr_db=127),
        Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.DONE),
        Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.ABORT),
        Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.TIMEOUT),
        Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.DECLINED),
        Disconnect("ZL1ABC", "ZL2XYZ", 7, reason=DisconnectReason.BLOCKED),
        Over("ZL1ABC", "ZL2XYZ", 3, frames_in_burst=48),
        Over("ZL1ABC", "ZL2XYZ", 3, frames_in_burst=0),
    ]
    kinds = {Connect: "connect", Accept: "accept", Ack: "ack", Disconnect: "disconnect", Over: "over"}
    cases = []
    for m in msgs:
        pkt = to_packet(m)
        entry = {"kind": kinds[type(m)], "from_call": m.from_call, "to_call": m.to_call,
                 "session_id": m.session_id,
                 "ptype": int(pkt.ptype), "payload_hex": pkt.payload, "packed": {}}
        for name, size in (("robust", 42), ("fast", 63)):
            entry["packed"][name] = pack_packet(pkt, size)
        for fld in ("attempt", "max_profile_id", "profile_id", "snr_db", "received", "needed",
                    "decoded", "frames_in_burst"):
            if hasattr(m, fld):
                v = getattr(m, fld)
                entry[fld] = int(v) if not isinstance(v, bool) else v
        if isinstance(m, Disconnect):
            entry["reason"] = int(m.reason)
        cases.append(entry)
    # Corrupted or invalid packets that from_packet must reject (None).
    bad_cases = [
        ("disconnect_reason_5", PacketType.DISCONNECT, 1, _payload("A1A", "B1B") + bytes([5])),
        ("ack_decoded_2", PacketType.ACK, 1, _payload("A1A", "B1B") + bytes([0, 1, 0, 2, 2, 0])),
        ("short_connect", PacketType.CONNECT, 1, _payload("A1A", "B1B") + bytes([0])),
        ("empty_from_call", PacketType.CONNECT, 1, b"\x00" * 8 + _payload("A1A", "B1B")[8:] + bytes([0, 2])),
        ("bad_callsign_code", PacketType.CONNECT, 1, b"\xff" * 8 + _payload("A1A", "B1B")[8:] + bytes([0, 2])),
        ("data_type_not_control", PacketType.DATA, 1, _payload("A1A", "B1B") + bytes([0, 2])),
    ]
    rejected = []
    for name, ptype, tid, payload in bad_cases:
        pkt = Packet(ptype, tid, 0, payload)
        rejected.append({"name": name, "ptype": int(ptype), "transfer_id": tid,
                         "payload_hex": payload, "from_packet_is_none": from_packet(pkt) is None})
    write_json("control.json", {"messages": cases, "rejected": rejected})


def gen_session() -> None:
    """ARQ config timings, transfer timeouts, profile choice, family offers and rate selector
    sequences (Task 3). Expected values come from the Python reference."""
    from dataclasses import replace

    from hf_dsstv.picture.transfer import ImageHeader
    from hf_dsstv.session.arq_config import ArqConfig
    from hf_dsstv.session.profile_select import (
        DEFAULT_THRESHOLDS, FAMILY_LADDERS, allowed_profiles, choose_profile, family_name_of,
        offer_max_profile_id, offered_family,
    )
    from hf_dsstv.session.rate import LADDER, LADDER_A, LADDER_B, RateSelector

    timing_cases = {
        "default": {},
        "explicit_connect": {"connect_wait_s": 3.0},
        "slow_rx": {"rx_latency_s": 5.0, "rx_latency_single_s": 4.0, "turnaround_s": 2.0},
        "explicit_all": {"connect_wait_s": 9.0, "silence_s": 12.0, "ack_wait_s": 20.0,
                         "linger_s": 40.0, "idle_s": 90.0},
        "misses_5": {"max_missed_acks": 5},
        "one_miss": {"max_missed_acks": 1},
    }
    timings = []
    for name, kw in timing_cases.items():
        t = ArqConfig(**kw).resolved()
        timings.append({"name": name, "config": kw, "resolved": {
            "frame_s": t.frame_s, "connect_wait_s": t.connect_wait_s, "silence_s": t.silence_s,
            "ack_wait_s": t.ack_wait_s, "linger_s": t.linger_s, "idle_s": t.idle_s,
            "pending_s": t.pending_s}})

    invalid = []
    for kw in ({"connect_attempts": 0}, {"burst_frames": 0}, {"max_missed_acks": 0},
               {"max_burst_frames": 0}, {"margin_packets": -1}, {"transfer_timeout_s": 0.0},
               {"pending_s": float("inf")}, {"timeout_redundancy": 1.5},
               {"timeout_airtime_factor": -1.0}, {"rx_latency_s": -0.1},
               {"connect_wait_s": 0.0}, {"idle_s": -3.0}):
        try:
            ArqConfig(**kw)
            raise AssertionError(f"accepted {kw}")
        except ValueError:
            invalid.append(repr(kw))

    timeouts = []
    for n in (1500, 7000, 50000):
        for pid in (0, 1, 2, 3, 4, 5, 9):
            hdr = replace(ImageHeader("NOCALL", "CQ", 0, 0, 320, 240, n), profile_id=pid)
            for cfg_name, cfg in (("default", ArqConfig()),
                                  ("high_base", ArqConfig(transfer_timeout_s=5000.0))):
                timeouts.append({"config": cfg_name, "n_bytes": n, "profile_id": pid,
                                 "timeout_s": cfg.transfer_timeout_for(n, hdr)})

    snrs = [x / 2 for x in range(-60, 91)]  # -30.0 .. 45.0 in 0.5 dB steps
    choose = []
    for mx in (-1, 0, 1, 2, 3, 4, 5, 6, 200):
        for s in snrs:
            choose.append({"snr": s, "max_profile_id": mx,
                           "profile": choose_profile(s, DEFAULT_THRESHOLDS, mx).name})

    offers = {}
    for mx in (-1, 0, 1, 2, 3, 4, 5, 6, 200):
        offers[str(mx)] = {
            "family": offered_family(mx),
            "allowed": {fam: [p.name for p in ps] for fam, ps in allowed_profiles(mx).items()},
        }
    families = {fam: list(ladder) for fam, ladder in FAMILY_LADDERS.items()}
    offer_ids = {fam: offer_max_profile_id(fam) for fam in FAMILY_LADDERS}
    family_of_names = {n: family_name_of(n) for n in
                       [p for lad in FAMILY_LADDERS.values() for p in lad]}

    rng = np.random.default_rng(77)
    rate = []
    for start, ladder_name, ladder in (("STANDARD", "LADDER", LADDER), ("ROBUST", "A", LADDER_A),
                                       ("PSK8", "A", LADDER_A), ("FAST", "B", LADDER_B),
                                       ("QAM32", "B", LADDER_B), ("HYPER", "B", LADDER_B)):
        feed = [round(float(x) * 2) / 2 for x in rng.uniform(-20, 45, 300)]
        feed = [40.0] * 6 + [-50.0] * 4 + feed
        sel = RateSelector(start=start, ladder=ladder)
        names = [sel.on_feedback(s).name for s in feed]
        rate.append({"start": start, "ladder": ladder_name, "snrs": feed, "names": names})

    write_json("session.json", {
        "timings": timings, "invalid_configs": invalid, "timeouts": timeouts,
        "choose": choose, "offers": offers, "families": families, "offer_ids": offer_ids,
        "family_of": family_of_names, "rate": rate,
    })


def _payload(frm: str, to: str) -> bytes:
    return pack_callsign(frm) + pack_callsign(to)


# --------------------------------------------------------------------- header
def gen_header() -> None:
    for pid in range(6):
        for fc in FrameClass:
            Fixture(f"header_{pid}_{int(fc)}", profile_id=pid, frame_class=int(fc)) \
                .add("chips", encode_header(pid, fc), "f64").save()
    rng = np.random.default_rng(1002)
    vecs, kinds = [], []
    sigmas = [0.3, 0.6, 0.9, 1.2, 1.5, 2.0, 0.5, 0.8, 1.0, 1.4, 1.8, 2.5]
    for i, s in enumerate(sigmas):
        pid, fc = divmod(i * 5 % 18, 3)
        vecs.append(encode_header(pid, FrameClass(fc)) + s * rng.standard_normal(32))
        kinds.append(f"true pid={pid} class={fc} sigma={s}")
    for s in (1.0, 1.0, 2.0):
        vecs.append(s * rng.standard_normal(32))
        kinds.append(f"pure noise sigma={s}")
    v = encode_header(2, FrameClass.DATA) + 0.3 * rng.standard_normal(32)
    v[7] = np.nan
    vecs.append(v); kinds.append("contains NaN")
    v = encode_header(2, FrameClass.DATA).copy()
    v[9] = np.inf
    vecs.append(v); kinds.append("contains inf")
    vecs.append(_H[3] * HEADER_SCRAMBLE * 1.0); kinds.append("reserved class 3 (row 3)")
    vecs.append(_H[24] * HEADER_SCRAMBLE * 1.0); kinds.append("profile id 6 (row 24)")
    vecs.append(np.zeros(32)); kinds.append("all zeros")
    assert len(vecs) == 20
    valid, pid, cls, conf = [], [], [], []
    for v in vecs:
        r = decode_header(v)
        valid.append(r is not None)
        pid.append(r[0] if r else -1)
        cls.append(int(r[1]) if r else -1)
        conf.append(r[2] if r else 0.0)
    Fixture("header_decode", threshold=THRESHOLD, kinds=kinds) \
        .add("soft", np.array(vecs), "f64").add("valid", valid, "u8") \
        .add("profile_id", pid, "i16").add("frame_class", cls, "i16") \
        .add("confidence", conf, "f64").save()


# -------------------------------------------------------------------- mapping
def gen_mapping() -> None:
    for bpc in (1, 2, 3, 4, 5):
        rng = np.random.default_rng(1100 + bpc)
        bits = bits_u8(rng, 600)
        cells = map_bits(bits, bpc)
        nbits = 100 * bpc
        tx_bits = bits_u8(rng, nbits)
        noise_var = 0.1
        noisy = map_bits(tx_bits, bpc) + np.sqrt(noise_var / 2) * (
            rng.standard_normal(100) + 1j * rng.standard_normal(100))
        var_cells = rng.uniform(0.05, 0.4, 100)
        Fixture(f"mapping_{bpc}", bits_per_cell=bpc, noise_var=noise_var) \
            .add("bits", bits, "u8").add("cells", cells, "c128") \
            .add("tx_bits", tx_bits, "u8").add("noisy_cells", noisy, "c128") \
            .add("llr", demap_llr(noisy, noise_var, bpc), "f64") \
            .add("var_cells", var_cells, "f64") \
            .add("llr_per_cell_var", demap_llr(noisy, var_cells, bpc), "f64").save()


def gen_interleave() -> None:
    rng = np.random.default_rng(1200)
    bits = bits_u8(rng, 672)
    llr = rng.standard_normal(672)
    Fixture("interleave", n=672, stride=241) \
        .add("input", bits, "u8").add("interleaved", interleave(bits), "u8") \
        .add("deinterleaved", deinterleave(bits), "u8") \
        .add("llr_input", llr, "f64").add("llr_deinterleaved", deinterleave(llr), "f64").save()


# ----------------------------------------------------------------------- ldpc
# BPSK noise sigma per rate: (easy level, hard level near the decoding threshold)
LDPC_SIGMAS = {"1/2": (0.6, 0.88), "3/4": (0.5, 0.62)}


def gen_ldpc() -> None:
    for rate, (s_easy, s_hard) in LDPC_SIGMAS.items():
        code = LdpcCode(rate)
        rng = np.random.default_rng(1300 + code.k)
        infos = np.array([bits_u8(rng, code.k) for _ in range(5)])
        words = np.array([code.encode(i) for i in infos])
        llrs, sigmas, dec_bits, oks = [], [], [], []
        for sigma in (s_easy, s_hard):
            for _ in range(5):
                cw = code.encode(bits_u8(rng, code.k))
                y = (1.0 - 2.0 * cw) + sigma * rng.standard_normal(code.n)
                llr = 2.0 * y / sigma ** 2
                bits, ok = code.decode(llr)
                llrs.append(llr); sigmas.append(sigma); dec_bits.append(bits); oks.append(ok)
        name = "ldpc_" + rate.replace("/", "_")
        Fixture(name, rate=rate, k=code.k, n=code.n, max_iter=50, alpha=0.75) \
            .add("info", infos, "u8").add("codewords", words, "u8") \
            .add("llr", np.array(llrs), "f64").add("sigma", sigmas, "f64") \
            .add("decoded", np.array(dec_bits), "u8").add("ok", oks, "u8").save()


# ---------------------------------------------------------------------- frame
def gen_frame() -> None:
    for p in P.PROFILES.values():
        rng = np.random.default_rng(1400 + p.id)
        payloads = [bytes(rng.integers(0, 256, p.info_bytes_per_codeword, dtype=np.uint8))
                    for _ in range(p.codewords_per_frame)]
        wave = build_frame(p, FrameClass.DATA, payloads, CENTER)
        Fixture(f"frame_{p.name}", profile=p.name, profile_id=p.id, frame_class=0,
                center_hz=CENTER, samples=len(wave)) \
            .add("payloads", np.array([list(b) for b in payloads]), "u8") \
            .add("coded_bits", frame_coded_bits(p, payloads), "u8") \
            .add("waveform", wave.astype(np.float64), "f64").save()


# -------------------------------------------------------------------- resample
def gen_resample() -> None:
    rng = np.random.default_rng(1500)
    x48 = 0.3 * rng.standard_normal(48000)
    x8 = 0.3 * rng.standard_normal(4000)
    stream_in = 0.3 * rng.standard_normal(48000)
    fx = Fixture("resample", stream_rate=48000, decimator_delay_samples=StreamingDecimator(48000).delay_samples)
    fx.add("to_modem_in", x48, "f64").add("to_modem_out", to_modem_rate(x48, 48000), "f64")
    fx.add("from_modem_in", x8, "f64").add("from_modem_out", from_modem_rate(x8, 48000), "f64")
    fx.add("stream_in", stream_in, "f64")
    fx.add("stream_whole_out", StreamingDecimator(48000).process(stream_in), "f64")
    for blk in (4800, 1000, 7):
        dec = StreamingDecimator(48000)
        out = [dec.process(stream_in[i:i + blk]) for i in range(0, len(stream_in), blk)]
        fx.add(f"stream_out_{blk}", np.concatenate(out), "f64")
    fx.save()


# ------------------------------------------------------------------------ plan
def picture_webp() -> tuple[bytes, int, int, object]:
    img = prepare_image(load_image(PICTURE), SizePreset.SMALL)
    webp = compress_webp(img, QUALITY)
    return webp, img.width, img.height, img


def make_plan(profile: P.Profile, webp: bytes, width: int, height: int):
    header = ImageHeader(CALL, "CQ", zlib.crc32(webp) & 0xFF, profile.id, width, height, len(webp))
    return header, plan_broadcast(webp, header, REDUNDANCY)


def _plan_fixture(name: str, profile: P.Profile, header: ImageHeader, plan, extra: dict | None = None) -> Fixture:
    size = profile.info_bytes_per_codeword
    fx = Fixture(name, profile=profile.name, profile_id=profile.id, redundancy=REDUNDANCY,
                 frames=len(plan), packet_size=size, codewords_per_frame=profile.codewords_per_frame,
                 header={"from": header.from_call, "to": header.to_call, "transfer_id": header.transfer_id,
                         "profile_id": header.profile_id, "width": header.width, "height": header.height,
                         "length": header.length, "strip_index": header.strip_index,
                         "strip_count": header.strip_count}, **(extra or {}))
    fx.add("frame_classes", [int(fc) for fc, _ in plan], "u8")
    fx.add("packets", np.array([[list(p) for p in pkts] for _, pkts in plan]), "u8")
    return fx


def gen_plan() -> None:
    webp, w, h, img = picture_webp()
    print(f"  picture: {w}x{h}, webp {len(webp)} bytes")
    for p in P.PROFILES.values():
        header, plan = make_plan(p, webp, w, h)
        _plan_fixture(f"plan_{p.name}", p, header, plan).add("webp", list(webp), "u8").save()
    # 3-band striped plan on STANDARD: top 48 rows of the picture, rows 16
    p = P.PROFILES["STANDARD"]
    crop = img.crop((0, 0, img.width, 48))
    bands = encode_strips(crop, QUALITY, 16)
    base = zlib.crc32(b"".join(bands)) & 0xFF
    fx = Fixture("plan_strips_STANDARD", profile=p.name, profile_id=p.id, rows=16, bands=len(bands),
                 base_tid=base, redundancy=REDUNDANCY, packet_size=p.info_bytes_per_codeword)
    for i, band in enumerate(bands):
        hd = strip_header(CALL, base, i, len(bands), p.id, img.width, band, rows=16)
        plan = plan_broadcast(band, hd, REDUNDANCY)
        sub = _plan_fixture(f"b{i}", p, hd, plan)
        fx.meta[f"band{i}"] = sub.meta
        fx.add(f"band{i}_webp", list(band), "u8")
        for key, dtype, a in sub._items:
            fx.add(f"band{i}_{key}", a, dtype)
    fx.save()


# -------------------------------------------------------------------------- rx
_TX_CACHE: dict = {}


def tx_audio(profile_name: str, max_frames: int | None):
    """8 kHz float32 audio as ``tools tx`` + ``rx`` would see it (48 kHz WAV round trip)."""
    key = (profile_name, max_frames)
    if key not in _TX_CACHE:
        webp, w, h, _ = picture_webp()
        p = P.PROFILES[profile_name]
        header, plan = make_plan(p, webp, w, h)
        total = len(plan)
        if max_frames is not None:
            plan = plan[:max_frames]
        with tempfile.TemporaryDirectory() as td:
            out = str(Path(td) / "tx.wav")
            _write_plans(out, p, [plan], CENTER)
            x, rate = read_audio(out)
        _TX_CACHE[key] = (to_modem_rate(x, rate), len(plan), total, len(webp), hashlib.sha256(webp).hexdigest())
    return _TX_CACHE[key]


def decode_wav(path: Path) -> dict:
    """What Python's FrameReceiver + TransferReceiver decode from an audio file (cmd_rx loop)."""
    x, rate = read_audio(path)
    audio = to_modem_rate(x, rate)
    frx, trx = FrameReceiver(CENTER), TransferReceiver()
    frames, headers, pictures = [], [], []

    def handle(decoded) -> None:
        for fr in decoded:
            frames.append({
                "profile": fr.profile.name, "frame_class": int(fr.frame_class),
                "snr_db": float(fr.snr_db), "freq_offset_hz": float(fr.freq_offset_hz),
                "start_sample": int(fr.start_sample),
                "payloads_ok": [b is not None for b in fr.payloads],
                "payloads_hex": [None if b is None else bytes(b).hex() for b in fr.payloads],
            })
            for ev in trx.add_frame(fr):
                if isinstance(ev, HeaderReceived):
                    hd = ev.header
                    headers.append({"from": hd.from_call, "to": hd.to_call, "transfer_id": hd.transfer_id,
                                    "width": hd.width, "height": hd.height, "length": hd.length,
                                    "strip_index": hd.strip_index, "strip_count": hd.strip_count})
                elif isinstance(ev, ImageComplete):
                    pictures.append({"transfer_id": ev.transfer_id, "webp_hex": ev.webp.hex()})

    for i in range(0, len(audio), RX_CHUNK):
        handle(frx.feed(audio[i:i + RX_CHUNK]))
    handle(frx.flush())
    return {"samples": len(audio), "frame_count": len(frames),
            "frames_all_payloads_ok": sum(all(f["payloads_ok"]) for f in frames),
            "frames": frames, "headers": headers, "pictures": pictures,
            "picture_hex": pictures[0]["webp_hex"] if pictures else None}


def write_rx_case(name: str, profile: str, max_frames: int | None, channel: str | None,
                  snr_db: float | None, freq_hz: float = 0.0, ppm: float = 0.0, seed: int = 0) -> dict:
    audio, n_sent, n_total, webp_len, webp_sha = tx_audio(profile, max_frames)
    y = audio.astype(np.float32)
    if channel is not None:  # same steps as `tools sim`, but written at 8 kHz
        y = simulate(audio, snr_db, channel, freq_hz, ppm, seed)
        peak = float(np.max(np.abs(y))) if len(y) else 0.0
        if peak > PEAK:
            y = y * (PEAK / peak)
    DATA.mkdir(parents=True, exist_ok=True)
    wav = DATA / f"{name}.wav"
    write_audio(wav, y, WAV_RATE)
    rx = decode_wav(wav)
    write_json(f"{name}.json", {
        "case": name, "wav": wav.name, "wav_rate": WAV_RATE, "center_hz": CENTER, "profile": profile,
        "channel": channel, "snr_db": snr_db, "freq_hz": freq_hz, "ppm": ppm, "seed": seed,
        "frames_transmitted": n_sent, "plan_frames_total": n_total, "webp_len": webp_len,
        "webp_sha256": webp_sha, "rx": rx})
    return rx


def _tag(v: float) -> str:
    s = f"{abs(v):.1f}".replace(".", "p")
    return ("m" if v < 0 else "p") + s


def gen_rx() -> None:
    r = write_rx_case("rx_clean", "STANDARD", None, None, None)
    print(f"  rx_clean: {r['frame_count']} frames, picture={'yes' if r['picture_hex'] else 'no'}")
    for name, ch, snr, f, ppm, seed in CHANNEL_CASES:
        r = write_rx_case(name, "STANDARD", None, ch, snr, f, ppm, seed)
        print(f"  {name}: {r['frame_count']} frames, picture={'yes' if r['picture_hex'] else 'no'}")
    for pname, center in AWGN_CENTER_DB.items():  # same seed for all 5 SNRs: only the noise scale changes
        for k, off in enumerate(SWEEP_OFFSETS_DB):
            snr = center + off
            name = f"rx_awgn_{pname}_{_tag(snr)}"
            r = write_rx_case(name, pname, SWEEP_FRAMES, "awgn", snr, 0.0, 0.0, 400 + P.PROFILES[pname].id)
            print(f"  {name}: {r['frame_count']} frames ({r['frames_all_payloads_ok']} clean)")


# -------------------------------------------------------------- rx_units (sync + demod)
LEAD, TAIL = 1000, 4000
SEARCH_I0, SEARCH_N = 768, 800  # d range around the expected block-0 window (r index 1168)
# (name, profile, channel, snr_db, freq_hz, ppm, seed, store_metrics)
RX_UNIT_CASES = [
    ("clean_STANDARD", "STANDARD", None, None, 0.0, 0.0, 0, True),
    ("awgn_STANDARD", "STANDARD", "awgn", 0.0, 17.5, 50.0, 510, True),
    ("moderate_HYPER", "HYPER", "moderate", 22.0, 0.0, 0.0, 511, True),
    ("clean_ROBUST", "ROBUST", None, None, 0.0, 0.0, 0, False),
    ("clean_FAST", "FAST", None, None, 0.0, 0.0, 0, False),
    ("clean_HYPER", "HYPER", None, None, 0.0, 0.0, 0, False),
    ("clean_PSK8", "PSK8", None, None, 0.0, 0.0, 0, False),
    ("clean_QAM32", "QAM32", None, None, 0.0, 0.0, 0, False),
    ("awgn_ROBUST", "ROBUST", "awgn", -6.0, -40.0, -80.0, 512, False),
    ("awgn_PSK8", "PSK8", "awgn", 6.0, 60.5, 0.0, 513, False),
    # odd mixer bin (1525 Hz -> bin 61)
    ("clean_STANDARD_c1525", "STANDARD", None, None, 0.0, 0.0, 0, True, 1525.0),
    ("awgn_STANDARD_c1525", "STANDARD", "awgn", 0.0, 17.5, 50.0, 514, True, 1525.0),
    ("awgn_QAM32_c1525", "QAM32", "awgn", 12.0, -33.0, 0.0, 515, False, 1525.0),
]


def _rx_unit_case(name, pname, channel, snr, freq, ppm, seed, store, center=CENTER) -> None:
    p = P.PROFILES[pname]
    rng = np.random.default_rng(1600 + p.id)
    payloads = [bytes(rng.integers(0, 256, p.info_bytes_per_codeword, dtype=np.uint8))
                for _ in range(p.codewords_per_frame)]
    wave = build_frame(p, FrameClass.DATA, payloads, center).astype(np.float64)
    x = np.concatenate([np.zeros(LEAD), wave, np.zeros(TAIL)])
    audio = (x.astype(np.float32) if channel is None
             else simulate(x, snr, channel, freq, ppm, seed)).astype(np.float64)
    y = SY.Baseband(center).process(np.concatenate([audio, np.zeros(SY.LP_DELAY)]))
    r0 = -SY.LP_DELAY
    pm, pq = SY.pilot_metric(y, SEARCH_I0, SEARCH_N)
    sm, sc = SY.smoothed(SY.pilot_metric, y, SEARCH_I0, SEARCH_N)
    top, lo, hi = SY.flat_top_centre(sm)
    centre = SEARCH_I0 + top
    qa = SY.q_at(y, centre)
    sca, pp = SY.sc_at(y, centre)
    res = demodulate(y, centre, pp, center, r0)
    fx = Fixture(f"rx_{name}", profile=pname, channel=channel, snr_db=snr, freq_hz=freq, ppm=ppm,
                 center_hz=center, r0=r0, search_i0=SEARCH_I0, search_n=SEARCH_N,
                 top_centre=top, top_lo=lo, top_hi=hi, centre=centre, q_at=qa, sc_at=sca,
                 sc_p=[pp.real, pp.imag], ok=res is not None)
    fx.add("audio", audio, "f64")
    if store:
        smp, scp = SY.smoothed(SY.pilot_metric, y, 5, 200)  # starts before r[0]: zero padded
        ssm, ssp = SY.smoothed(SY.sc_metric, y, SEARCH_I0, SEARCH_N)
        scm, scpp = SY.sc_metric(y, SEARCH_I0, SEARCH_N)
        pv = np.array([1 + 0j, -1 + 0j, 1j, -1j, 0.3 - 0.7j, -2 + 0.1j, 0.0 + 0j])
        fx.add("baseband", y, "c128")
        fx.add("sc_m", scm, "f64").add("sc_p", scpp, "c128")
        fx.add("pilot_m", pm, "f64").add("pilot_q", pq, "c128")
        fx.add("pilot_sm", sm, "f64").add("pilot_sq", sc, "c128")
        fx.add("sc_sm", ssm, "f64").add("sc_sp", ssp, "c128")
        fx.add("pad_sm", smp, "f64").add("pad_sq", scp, "c128")
        fx.add("smooth_abs_q", SY.smooth_abs(sc), "f64")
        fx.add("cfo_p", pv, "c128")
        fx.add("cfo_even", [SY.frac_cfo_hz(complex(v), 60) for v in pv], "f64")
        fx.add("cfo_odd", [SY.frac_cfo_hz(complex(v), 61) for v in pv], "f64")
    if res is not None:
        fx.meta.update(res_profile_id=res.profile.id, res_class=int(res.frame_class),
                       snr=res.snr_db, cfo=res.freq_offset_hz, start=res.start,
                       coherence=res.coherence, drift=res.drift_ppm)
        fx.add("llr", res.llr, "f64").add("cells", res.cells, "c128")
    fx.save()
    print(f"  rx_{name}: ok={res is not None}"
          + (f" snr={res.snr_db:.2f} cfo={res.freq_offset_hz:.2f} drift={res.drift_ppm:.1f}" if res else ""))


def gen_rx_units() -> None:
    for case in RX_UNIT_CASES:
        _rx_unit_case(*case)
    # white noise: no frame (demodulate must return None, not crash)
    rng = np.random.default_rng(1700)
    audio = (0.1 * rng.standard_normal(40000)).astype(np.float32).astype(np.float64)
    y = SY.Baseband(CENTER).process(np.concatenate([audio, np.zeros(SY.LP_DELAY)]))
    centre = 5000.0
    _, pp = SY.sc_at(y, centre)
    res = demodulate(y, centre, pp, CENTER, -SY.LP_DELAY)
    assert res is None
    Fixture("rx_noise", centre=centre, sc_p=[pp.real, pp.imag], ok=False, center_hz=CENTER,
            r0=-SY.LP_DELAY).add("audio", audio, "f64").save()


# ---------------------------------------------------------------------- search
def find50(profile_name: str, lo: float = -14.0, hi: float = 12.0, frames: int = 16, seeds=(1, 2, 3)) -> float:
    """Bisect the AWGN SNR where the fraction of transmitted frames decoded with all
    codewords intact is ~50 % (mean over `seeds` noise realisations)."""
    audio, n_sent, *_ = tx_audio(profile_name, frames)

    def rate(snr: float) -> float:
        ok = 0
        for s in seeds:
            y = simulate(audio, snr, "awgn", 0.0, 0.0, s)
            frx = FrameReceiver(CENTER)
            got = []
            for i in range(0, len(y), RX_CHUNK):
                got += frx.feed(y[i:i + RX_CHUNK])
            got += frx.flush()
            ok += sum(all(b is not None for b in f.payloads) for f in got)
        return ok / (n_sent * len(seeds))

    for _ in range(6):
        mid = (lo + hi) / 2
        if rate(mid) >= 0.5:
            hi = mid
        else:
            lo = mid
    return round((lo + hi) / 2 * 2) / 2  # nearest 0.5 dB


def cmd_find50(args: list[str]) -> None:
    for pname in (args or list(P.PROFILES)):
        print(pname, find50(pname), flush=True)


def gen_tx() -> None:
    """``tools tx`` output at 48 kHz (whole picture and 3 strips), STANDARD, 25 %.

    Inputs are the ``plan_STANDARD`` fixture's ``webp`` and the ``plan_strips_STANDARD``
    fixture's ``band<i>_webp`` (same bytes as made here), so the Rust test can call
    ``api::build_broadcast`` on them and compare with these WAVs (within 1 LSB).
    """
    p = P.PROFILES["STANDARD"]
    webp, w, h, img = picture_webp()
    header, plan = make_plan(p, webp, w, h)
    DATA.mkdir(parents=True, exist_ok=True)
    _write_plans(str(DATA / "tx_whole_48k.wav"), p, [plan], CENTER)
    crop = img.crop((0, 0, img.width, 48))
    bands = encode_strips(crop, QUALITY, 16)
    base = zlib.crc32(b"".join(bands)) & 0xFF
    plans = []
    for i, band in enumerate(bands):
        hd = strip_header(CALL, base, i, len(bands), p.id, img.width, band, rows=16)
        plans.append(plan_broadcast(band, hd, REDUNDANCY))
    _write_plans(str(DATA / "tx_strips_48k.wav"), p, plans, CENTER)
    write_json("tx_meta.json", {
        "call": CALL, "profile_id": p.id, "center_hz": CENTER, "redundancy_pct": int(REDUNDANCY * 100),
        "out_rate": 48000, "whole": {"width": w, "height": h, "webp_len": len(webp),
                                     "frames": len(plan), "transfer_id": header.transfer_id},
        "strips": {"width": img.width, "height": 48, "rows": 16, "count": len(bands),
                   "base_tid": base, "band_lens": [len(b) for b in bands],
                   "frames": [len(pl) for pl in plans]}})
    print(f"  whole {len(plan)} frames, strips {[len(pl) for pl in plans]} frames")


# --------------------------------------------------------------- ARQ traces (Task 6)
def gen_arq() -> None:
    """Per-station session traces recorded from the Python interop harness (Task 6).

    Each trace holds the constructor arguments and every call the station received, each with
    the exact action list Python returned. The Rust replay (tests/arq_parity.rs) must reproduce
    every action list. Scenarios: five named harness runs and 20 seeded random-loss sessions.
    Outputs: data/arq_trace_sender_<name>.json and data/arq_trace_receiver_<name>.json.
    """
    import importlib.util
    import inspect
    import random
    from dataclasses import asdict, fields, is_dataclass

    from hf_dsstv.link.control import to_packet
    from hf_dsstv.link.packets import pack_packet
    from hf_dsstv.session import ArqConfig, ArqReceiver, ArqSender
    from hf_dsstv.session.actions import (CancelTimer, Completed, Failed, Notify, Progress,
                                          SetTimer, StateChanged, Transmit)
    from hf_dsstv.session.profile_select import DEFAULT_FAMILY, FAMILY_B

    assert DEFAULT_FAMILY == FAMILY_B, "Rust replay assumes the default family"
    assert asdict(ArqConfig()) == asdict(ArqConfig()), "config must be default"
    spec = importlib.util.spec_from_file_location(
        "arq_test_harness", REPO / "tests" / "session" / "test_arq_receiver.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)

    log: dict[int, dict] = {}
    SLOT = 42  # ROBUST slot size: control packets are padded to it, as on air

    def fields_of(obj):
        return asdict(obj) if is_dataclass(obj) else {f.name: getattr(obj, f.name) for f in fields(obj)}

    def enc_msg(msg):
        return pack_packet(to_packet(msg), SLOT).hex()

    def enc_action(a):
        if isinstance(a, Transmit):
            return {"t": "transmit", "tx_id": a.tx_id, "cw_id": a.cw_id, "busy": a.needs_busy_check,
                    "frames": [{"profile": p.id, "class": c.name.lower(),
                                "packets": [x.hex() for x in pk]} for p, c, pk in a.frames]}
        if isinstance(a, SetTimer):
            return {"t": "set_timer", "name": a.name, "delay": a.delay_s}
        if isinstance(a, CancelTimer):
            return {"t": "cancel_timer", "name": a.name}
        assert isinstance(a, Notify), a
        ev = a.event
        if isinstance(ev, StateChanged):
            return {"t": "notify", "kind": "state_changed", "state": ev.state, "detail": ev.detail}
        if isinstance(ev, Progress):
            return {"t": "notify", "kind": "progress", "received": ev.received, "needed": ev.needed}
        if isinstance(ev, Completed):
            return {"t": "notify", "kind": "completed", "header": fields_of(ev.header)}
        assert isinstance(ev, Failed), ev
        return {"t": "notify", "kind": "failed", "reason": ev.reason}

    def enc_in(name, args):
        if name == "on_tx_done":
            return {"op": "tx_done", "id": args[0]}
        if name == "on_timer":
            return {"op": "timer", "name": args[0]}
        if name == "on_control":
            return {"op": "control", "packet": enc_msg(args[0]), "snr": args[1]}
        if name == "on_data_frame":
            f = args[0]
            return {"op": "data", "profile": f.profile.id, "class": f.frame_class.name.lower(),
                    "payloads": [None if p is None else p.hex() for p in f.payloads],
                    "snr": f.snr_db}
        return {"op": {"start": "start", "accept": "accept", "decline": "decline",
                       "abort": "abort"}[name]}

    def wrap_method(cls, name):
        orig = getattr(cls, name)

        def wrapper(self, *a, **k):
            out = orig(self, *a, **k)
            log[id(self)]["steps"].append({"in": enc_in(name, a),
                                           "out": [enc_action(x) for x in out]})
            return out
        setattr(cls, name, wrapper)

    def wrap_init(cls, enc_ctor):
        orig = cls.__init__
        sig = inspect.signature(orig)

        def init(self, *a, **k):
            orig(self, *a, **k)
            bound = sig.bind(self, *a, **k)
            bound.apply_defaults()
            log[id(self)] = {"ctor": enc_ctor(bound.arguments), "steps": []}
        cls.__init__ = init

    def sender_ctor(args):
        assert args["cfg"] is None or asdict(args["cfg"]) == asdict(ArqConfig())
        img = args["image_webp"]
        return {"my_call": args["my_call"], "their_call": args["their_call"],
                "session_id": args["session_id"], "image": bytes(img).hex(),
                "header": fields_of(args["header"]), "cfg": "default"}

    def receiver_ctor(args):
        assert args["cfg"] is None or asdict(args["cfg"]) == asdict(ArqConfig())
        return {"my_call": args["my_call"], "connect": fields_of(args["connect"]),
                "snr": args["connect_snr_db"], "auto_accept": args["auto_accept"], "cfg": "default"}

    wrap_init(ArqSender, sender_ctor)
    wrap_init(ArqReceiver, receiver_ctor)
    for meth in ("start", "on_tx_done", "on_timer", "on_control", "abort"):
        wrap_method(ArqSender, meth)
    for meth in ("start", "accept", "decline", "abort", "on_tx_done", "on_timer", "on_control",
                 "on_data_frame"):
        wrap_method(ArqReceiver, meth)

    def dump(name, link):
        out_dir = DATA
        out_dir.mkdir(parents=True, exist_ok=True)
        stations = [("sender", link.snd)] + ([("receiver", link.rcv)] if link.rcv is not None else [])
        for station, obj in stations:
            rec = log[id(obj)]
            doc = {"scenario": name, "station": station, "ctor": rec["ctor"], "steps": rec["steps"]}
            (out_dir / f"arq_trace_{station}_{name}.json").write_text(
                json.dumps(doc, indent=1, sort_keys=True) + "\n", encoding="utf-8")
        print(f"  {name}: sender {len(log[id(link.snd)]['steps'])} calls"
              + (f", receiver {len(log[id(link.rcv)]['steps'])} calls" if link.rcv is not None else ""))

    named = {
        "clean_standard": lambda: mod.Link(mod.image(1500, 1), snr=5.0, seed=1),
        "clean_fast": lambda: mod.Link(mod.image(1500, 1), snr=12.0, seed=1),
        "first_ack_lost": lambda: mod.Link(mod.image(1500, 2), snr=10.0,
                                           drop=mod.first_matching(mod.is_ack), seed=2),
        "final_ack_lost": lambda: mod.Link(
            mod.image(1500, 3), snr=10.0,
            drop=mod.first_matching(lambda i: mod.is_ack(i, decoded=True)), seed=3),
        "ask_operator_late": lambda: mod.Link(mod.image(1500, 7), snr=10.0, auto_accept=False,
                                              operator_delay_s=25.0, seed=7),
    }
    for name, make in named.items():
        log.clear()
        dump(name, make().run())
    for seed in range(20):
        rng = random.Random(1000 + seed)
        loss = 0.15 + 0.1 * (seed % 3)
        snr = (0.0, 10.0, 20.0)[seed % 3]
        log.clear()
        link = mod.Link(mod.image(1200, seed), snr=snr,
                        drop=lambda i, rng=rng, loss=loss: rng.random() < loss, seed=seed).run()
        dump(f"random_loss_{seed:02d}", link)


GROUPS = {
    "params": gen_params, "link": gen_link, "control": gen_control, "session": gen_session,
    "arq": gen_arq,
    "header": gen_header,
    "mapping": gen_mapping,
    "interleave": gen_interleave, "ldpc": gen_ldpc, "frame": gen_frame, "resample": gen_resample,
    "plan": gen_plan, "rx": gen_rx, "rx_units": gen_rx_units, "tx": gen_tx,
}


def main(argv: list[str]) -> int:
    if argv and argv[0] == "find50":
        cmd_find50(argv[1:])
        return 0
    names = argv or list(GROUPS)
    for n in names:
        if n not in GROUPS:
            print(f"unknown group {n!r}; groups: {', '.join(GROUPS)}", file=sys.stderr)
            return 1
    for n in names:
        print(f"[{n}]", flush=True)
        GROUPS[n]()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
