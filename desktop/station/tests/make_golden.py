"""Generate golden fixtures for the Rust desktop app from the Python reference.

Run from the repo root:  .venv\\Scripts\\python.exe desktop/station/tests/make_golden.py config
Each task adds a section; with no argument every section is generated.
"""
from __future__ import annotations

import json
import sys
import warnings
from dataclasses import asdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))

GOLDEN = Path(__file__).resolve().parent / "golden"


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.encode("utf-8"))


# ---------------------------------------------------------------- config
CONFIG_CASES: dict[str, str] = {
    "defaults_empty_object": "{}",
    "full_valid": json.dumps({
        "callsign": "ZL4DOG", "audio_in": "USB Audio", "audio_out": "3", "tx_level": 0.7,
        "center_hz": 1600.0,
        "rig": {"backend": "flrig", "host": "10.0.0.2", "port": 12345,
                "serial_port": "COM3", "serial_line": "DTR", "serial_invert": True,
                "serial_baud": 9600},
        "ptt_lead_ms": 150, "ptt_tail_ms": 250, "default_profile": "FAST",
        "redundancy": 0.5, "auto_accept": False, "cw_id": True, "cw_wpm": 25,
        "segments_file": "x.json", "rx_dir": "C:/rx", "mmsstv_dir": "C:/m",
        "busy_warn_s": 120.0, "country": "NZ", "not_listed_ack": False}),
    "callsign_lowercase": '{"callsign": "zl4dog"}',
    "callsign_padded": '{"callsign": "  zl4dog/p "}',
    "callsign_empty": '{"callsign": ""}',
    "callsign_invalid": '{"callsign": "bad call!"}',
    "callsign_invalid_quote": '{"callsign": "it\'s"}',
    "callsign_too_long": '{"callsign": "ABCDEFGHIJK"}',
    "callsign_whitespace_only": '{"callsign": "   "}',
    "callsign_wrong_type": '{"callsign": 5}',
    "bad_tx_level_string": '{"tx_level": "loud"}',
    "bad_rig_port_string": '{"rig": {"port": "abc"}}',
    "int_for_float": '{"center_hz": 1500, "tx_level": 1, "busy_warn_s": 60, "redundancy": 0}',
    "bool_for_float": '{"tx_level": true}',
    "bool_for_int": '{"cw_wpm": true}',
    "float_for_int": '{"cw_wpm": 20.5}',
    "float_whole_for_int": '{"ptt_lead_ms": 200.0}',
    "bool_for_str": '{"default_profile": false}',
    "null_for_str": '{"callsign": null}',
    "int_for_str":'{"host": 1}',
    "rig_null_port": '{"rig": {"port": null}}',
    "rig_port_bool": '{"rig": {"port": true}}',
    "rig_port_float": '{"rig": {"port": 80.0}}',
    "rig_not_object": '{"rig": []}',
    "rig_null": '{"rig": null}',
    "rig_bad_backend": '{"rig": {"backend": "carrier-pigeon"}}',
    "rig_each_backend_pmr171": '{"rig": {"backend": "pmr171", "serial_baud": 115200}}',
    "rig_serial_line_lower": '{"rig": {"serial_line": "rts"}}',
    "rig_bad_serial_invert": '{"rig": {"serial_invert": 1}}',
    "rig_bad_baud": '{"rig": {"serial_baud": "fast"}}',
    "unknown_key": '{"bogus": 1, "cw_wpm": 25}',
    "unknown_rig_key": '{"rig": {"nope": 1}}',
    "unknown_keys_order": '{"zeta": 1, "alpha": 2, "rig": {"zz": 1, "aa": 2}}',
    "first_error_wins": '{"tx_level": "x", "cw_wpm": "y"}',
    "first_error_wins_reverse": '{"cw_wpm": "y", "tx_level": "x"}',
    "station_error_before_rig_error": '{"rig": {"port": "p"}, "cw_wpm": "y"}',
    "audio_in_null": '{"audio_in": null, "audio_out": null}',
    "audio_in_int": '{"audio_in": 3}',
    "optional_strings_set": '{"segments_file": "a", "mmsstv_dir": "b"}',
    "optional_string_wrong": '{"segments_file": 1}',
    "country_xx": '{"country": "XX"}',
    "country_null": '{"country": null}',
    "country_lowercase": '{"country": "nz"}',
    "not_listed_without_ack": '{"country": "NOT_LISTED"}',
    "not_listed_ack_false": '{"country": "NOT_LISTED", "not_listed_ack": false}',
    "not_listed_ack_true": '{"country": "NOT_LISTED", "not_listed_ack": true}',
    "ack_without_country": '{"not_listed_ack": true}',
    "bad_backend_before_country": '{"country": "XX", "rig": {"backend": "q"}}',
    "bad_country_before_callsign": '{"country": "XX", "callsign": "bad call!"}',
    "cw_id_true": '{"cw_id": true}',
    "non_object_list": "[1, 2]",
    "non_object_number": "5",
    "non_object_string": '"hello"',
    "non_object_null": "null",
}


def _config_outcome(text: str) -> dict:
    from hf_dsstv.station.config import config_from_dict

    data = json.loads(text)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            cfg = config_from_dict(data)
        except ValueError as e:
            return {"err": str(e)}
    return {"ok": asdict(cfg), "warnings": [str(w.message) for w in caught]}


def make_config() -> None:
    out = GOLDEN / "config"
    expected = {}
    for name, text in CONFIG_CASES.items():
        _write(out / f"{name}.json", text)
        expected[name] = _config_outcome(text)
    _write(out / "expected.json", json.dumps(expected, indent=2) + "\n")
    print(f"config: {len(CONFIG_CASES)} cases -> {out}")


# ---------------------------------------------------------------- busy
BUSY_FS = 8000
BUSY_CHUNK = BUSY_FS // 4  # 0.25 s


def _tones(rng, f_lo, f_hi, seconds, amp):
    """Sum of tones spaced 25 Hz over [f_lo, f_hi] with random phases (a band-limited signal)."""
    import numpy as np

    t = np.arange(int(seconds * BUSY_FS)) / BUSY_FS
    out = np.zeros(t.size)
    for f in np.arange(f_lo, f_hi + 1e-9, 25.0):
        out += amp * np.sin(2 * np.pi * f * t + rng.uniform(0, 2 * np.pi))
    return out


def _busy_traces() -> dict:
    import numpy as np

    sd = 0.1
    traces = {}
    rng = np.random.default_rng(101)
    traces["noise_only"] = rng.normal(0, sd, 14 * BUSY_FS)
    rng = np.random.default_rng(102)
    noise = rng.normal(0, sd, 20 * BUSY_FS)
    sig = np.zeros(noise.size)
    sig[12 * BUSY_FS:16 * BUSY_FS] = _tones(rng, 1325.0, 1675.0, 4.0, 0.05)
    traces["inband_signal"] = noise + sig
    rng = np.random.default_rng(103)
    noise = rng.normal(0, sd, 20 * BUSY_FS)
    sig = np.zeros(noise.size)
    sig[12 * BUSY_FS:16 * BUSY_FS] = _tones(rng, 2300.0, 2650.0, 4.0, 0.05)
    traces["outofband_signal"] = noise + sig
    rng = np.random.default_rng(104)
    # idle, then noise rises 2 dB (< abs threshold): floor re-tracks upward, never busy
    traces["floor_rise"] = np.concatenate([
        rng.normal(0, sd, 12 * BUSY_FS),
        rng.normal(0, sd * 10 ** (2 / 20), 50 * BUSY_FS)])
    return {k: v.astype(np.float32) for k, v in traces.items()}


def _num(v: float):
    """JSON-safe float: non-finite values become null."""
    return float(v) if v == v and abs(v) != float("inf") else None


def make_busy() -> None:
    from hf_dsstv.station.busy import BusyDetector

    out = GOLDEN / "busy"
    out.mkdir(parents=True, exist_ok=True)
    expected = {}
    for name, x in _busy_traces().items():
        (out / f"{name}.f32").write_bytes(x.astype("<f4").tobytes())
        d = BusyDetector()
        rows = []
        for i in range(0, x.size, BUSY_CHUNK):
            d.feed(x[i:i + BUSY_CHUNK])
            rows.append({"ready": bool(d.ready()), "is_busy": bool(d.is_busy()),
                         "level_db": _num(d.level_db()), "abs_level_db": _num(d.abs_level_db()),
                         "floor_db": _num(d.floor_db()), "busy_for_s": float(d.busy_for_s())})
        expected[name] = rows
    _write(out / "expected.json", json.dumps(expected) + "\n")
    print(f"busy: {len(expected)} traces -> {out}")


# ---------------------------------------------------------------- cwid
CWID_CASES = [
    {"name": "ZL4DOG_20", "call": "ZL4DOG", "wpm": 20, "tone_hz": 1500.0, "level": 0.25},
    {"name": "ZL1ABC_P_12", "call": "ZL1ABC/P", "wpm": 12, "tone_hz": 1000.0, "level": 0.25},
    {"name": "VK3XYZ_30", "call": "VK3XYZ", "wpm": 30, "tone_hz": 1500.0, "level": 0.5},
]


def make_cwid() -> None:
    from hf_dsstv.station.cwid import cw_id_audio, cw_id_seconds

    out = GOLDEN / "cwid"
    out.mkdir(parents=True, exist_ok=True)
    index = []
    for c in CWID_CASES:
        x = cw_id_audio(c["call"], c["wpm"], tone_hz=c["tone_hz"], level=c["level"])
        (out / f"{c['name']}.f32").write_bytes(x.astype("<f4").tobytes())
        index.append({**c, "samples": int(x.size),
                      "seconds": float(cw_id_seconds(c["call"], c["wpm"]))})
    _write(out / "index.json", json.dumps(index, indent=2) + "\n")
    print(f"cwid: {len(index)} fixtures -> {out}")


# ---------------------------------------------------------------- picture
PRESET_NAMES = ["SMALL", "QVGA", "VGA", "ORIGINAL"]
QUALITIES = (30, 60, 90)


def _smooth(w: int, h: int, seed: int, noise: float):
    """Deterministic photo-like RGB array: gradients + waves + light noise."""
    import numpy as np

    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:h, 0:w].astype(np.float64)
    r = 255 * x / max(w - 1, 1)
    g = 255 * y / max(h - 1, 1)
    b = 127 + 100 * np.sin(x / 23.0) * np.cos(y / 31.0)
    arr = np.stack([r, g, b], axis=-1) + rng.normal(0, noise, (h, w, 3))
    return np.clip(arr, 0, 255).astype(np.uint8)


def _picture_inputs(out: Path) -> dict[str, str]:
    """Write the 8 input images; returns {name: file name}."""
    import numpy as np
    from PIL import Image

    files = {}

    img = Image.fromarray(_smooth(640, 480, 6, 6.0))
    exif = img.getexif()
    exif[0x0112] = 6  # rotate 90 degrees clockwise when displayed
    img.save(out / "photo_exif6.jpg", quality=80, exif=exif)
    files["photo_exif6"] = "photo_exif6.jpg"

    arr = np.zeros((150, 200, 4), np.uint8)
    arr[..., :3] = _smooth(200, 150, 2, 0.0)
    alpha = np.tile(np.linspace(0, 255, 200).astype(np.uint8), (150, 1))
    alpha[:40, :60] = 0  # a fully transparent corner
    arr[..., 3] = alpha
    Image.fromarray(arr, "RGBA").save(out / "rgba.png")
    files["rgba"] = "rgba.png"

    pal = Image.new("P", (120, 90), 0)
    palette = []
    for i in range(8):
        palette += [(i * 36) % 256, (255 - i * 30) % 256, (i * 90) % 256]
    pal.putpalette(palette + [0] * (768 - len(palette)))
    px = pal.load()
    for yy in range(90):
        for xx in range(120):
            px[xx, yy] = (xx // 15 + yy // 30) % 8
    pal.save(out / "palette_trans.png", transparency=bytes([255, 128, 0, 255, 255, 255, 255, 255]))
    files["palette_trans"] = "palette_trans.png"

    Image.new("RGB", (1, 1), (200, 100, 50)).save(out / "one_px.png")
    files["one_px"] = "one_px.png"

    yy, xx = np.mgrid[0:3000, 0:4000]
    big = np.stack([xx * 255 // 3999, yy * 255 // 2999, (xx + yy) * 255 // 6999], axis=-1)
    Image.fromarray(big.astype(np.uint8)).save(out / "big_gradient.jpg", quality=75)
    files["big_gradient"] = "big_gradient.jpg"

    Image.fromarray(_smooth(300, 17, 17, 5.0)).save(out / "rows17.png")
    files["rows17"] = "rows17.png"

    gray = (_smooth(256, 192, 8, 3.0)[..., 0] // 2 + _smooth(256, 192, 9, 0.0)[..., 2] // 2)
    Image.fromarray(gray.astype(np.uint8), "L").save(out / "gray.png")
    files["gray"] = "gray.png"

    Image.fromarray(_smooth(300, 200, 10, 4.0)).save(out / "bmp24.bmp")
    files["bmp24"] = "bmp24.bmp"

    # lossless WebP 48x32 (red block top-left, blue block bottom-right) with EXIF orientation 6
    mark = np.full((32, 48, 3), 128, np.uint8)
    mark[:8, :8] = (255, 0, 0)
    mark[-8:, -8:] = (0, 0, 255)
    wimg = Image.fromarray(mark)
    wexif = wimg.getexif()
    wexif[0x0112] = 6
    wimg.save(out / "webp_exif6.webp", lossless=True, exif=wexif.tobytes())
    files["webp_exif6"] = "webp_exif6.webp"

    # animated WebP: frame 0 green, frame 1 red (PIL loads frame 0)
    f0, f1 = Image.new("RGB", (40, 30), (0, 200, 0)), Image.new("RGB", (40, 30), (200, 0, 0))
    f0.save(out / "anim.webp", save_all=True, append_images=[f1], duration=100, lossless=True)
    files["anim"] = "anim.webp"
    return files


def _mean_rgb(img) -> list[float]:
    import numpy as np

    return [float(v) for v in np.asarray(img.convert("RGB")).reshape(-1, 3).mean(axis=0)]


def _sidecar_cases(out: Path) -> dict:
    import tempfile

    from PIL import Image

    from hf_dsstv.picture.compress import compress_webp
    from hf_dsstv.picture.store import save_received_picture
    from hf_dsstv.picture.transfer import ImageHeader

    webp = compress_webp(Image.new("RGB", (32, 24), (10, 200, 30)), 60)
    (out / "sample.webp").write_bytes(webp)
    cases = [
        ("full", ImageHeader("ZL4DOG/P", "CQ", 17, 1, 32, 24, len(webp)), webp, 12.5, -3.0, 14_100_000),
        ("no_freq", ImageHeader("ZL4DOG/P", "CQ", 17, 1, 32, 24, len(webp)), webp, None, None, None),
        ("unknown_profile", ImageHeader("A/B", "ZL1XYZ", 3, 99, 32, 24, len(webp)), webp, 1.0, 0.0, None),
        ("undecodable", ImageHeader("ZL2BBB", "CQ", 3, 0, 8, 8, 13), b"not a picture", 1.0, 0.0, None),
    ]
    expected = {}
    for name, hdr, data, snr, off, fq in cases:
        with tempfile.TemporaryDirectory() as td:
            _, ok = save_received_picture(Path(td), hdr, data, mean_snr_db=snr,
                                          freq_offset_hz=off, freq_hz=fq)
            js = next(Path(td).glob("*.json"))
            meta = json.loads(js.read_text(encoding="utf-8"))
            meta.pop("received_utc")
            expected[name] = {"decoded": ok, "stem": js.stem, "meta": meta}
    return expected


def _strip_case(out: Path) -> dict:
    import tempfile

    from PIL import Image

    from hf_dsstv.picture.strips import (
        StripAssembler, encode_strips, save_strip_picture, strip_header)

    img = Image.fromarray(_smooth(64, 48, 3, 4.0))
    bands = encode_strips(img, 80)
    for i, b in enumerate(bands):
        (out / f"strip_band{i}.webp").write_bytes(b)
    asm = StripAssembler()
    pic = None
    for i in (0, 2):
        pic = asm.add(strip_header("ZL1ABC", 40, i, 3, 1, 64, bands[i]), bands[i])
    with tempfile.TemporaryDirectory() as td:
        save_strip_picture(Path(td), pic, "ZL1ABC_40", 2, bands[2], mean_snr_db=9.5,
                           freq_offset_hz=1.5, freq_hz=7_100_000)
        meta = json.loads((Path(td) / "ZL1ABC_40.json").read_text(encoding="utf-8"))
        meta.pop("received_utc")
        rendered = Image.open(Path(td) / "ZL1ABC_40.png").convert("RGB")
        means = [_mean_rgb(rendered.crop((0, y, 64, y + 16))) for y in (0, 16, 32)]
    return {"meta": meta, "band_means": means, "base_tid": 40, "rendered_size": list(rendered.size)}


def make_picture() -> None:
    from PIL import Image

    from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image

    out = GOLDEN / "picture"
    out.mkdir(parents=True, exist_ok=True)
    files = _picture_inputs(out)
    images = {}
    for name, fname in files.items():
        loaded = load_image(out / fname)
        entry = {"file": fname, "load_size": list(loaded.size), "load_mean": _mean_rgb(loaded),
                 "presets": {}}
        for pname in PRESET_NAMES:
            prepared = prepare_image(loaded, SizePreset[pname])
            entry["presets"][pname] = {
                "size": list(prepared.size), "mean": _mean_rgb(prepared),
                "webp_len": {str(q): len(compress_webp(prepared, q)) for q in QUALITIES}}
        images[name] = entry
    expected = {"images": images, "sidecar": _sidecar_cases(out), "strips": _strip_case(out)}
    _write(out / "expected.json", json.dumps(expected, indent=2) + "\n")
    print(f"picture: {len(images)} inputs -> {out}")


# ---------------------------------------------------------------- broadcast
def _hdr_json(h) -> dict:
    return {"from_call": h.from_call, "to_call": h.to_call, "transfer_id": h.transfer_id,
            "profile_id": h.profile_id, "width": h.width, "height": h.height,
            "length": h.length, "strip_index": h.strip_index, "strip_count": h.strip_count}


def make_broadcast() -> None:
    """Python BroadcastSender.start() frames for a whole picture at two profiles and a striped one."""
    from PIL import Image

    from hf_dsstv.modem.params import PROFILES
    from hf_dsstv.picture.compress import compress_webp
    from hf_dsstv.picture.strips import encode_strips, strip_header
    from hf_dsstv.picture.transfer import ImageHeader
    from hf_dsstv.session.broadcast import BroadcastSender

    out = GOLDEN / "broadcast"
    cases = []

    def record(name, sender, call, tid, redundancy, cw_id, bands, headers):
        acts = sender.start()
        assert len(acts) == 1
        tx = acts[0]
        cases.append({
            "name": name, "kind": "striped" if len(bands) > 1 or headers[0].strip_count else "whole",
            "call": call, "transfer_id": tid, "redundancy": redundancy, "cw_id": cw_id,
            "bands_webp": [b.hex() for b in bands],
            "headers": [_hdr_json(h) for h in headers],
            "sender_header": _hdr_json(sender.header), "n_frames": sender.n_frames,
            "tx_id": tx.tx_id, "needs_busy_check": tx.needs_busy_check,
            "frames": [{"profile_id": p.id, "class": int(fc), "packets": [pk.hex() for pk in pkts]}
                       for p, fc, pkts in tx.frames],
        })

    # whole pictures at two profiles / redundancies
    for name, prof, (w, h), q, red, tid, call in (
            ("whole_standard", "STANDARD", (64, 48), 60, 0.25, 7, "zl4dog"),
            ("whole_fast", "FAST", (96, 72), 50, 0.5, 200, "VK3XYZ/P")):
        webp = compress_webp(Image.fromarray(_smooth(w, h, 11, 5.0)), q)
        hdr = ImageHeader("ZL4DOG", "CQ", tid, PROFILES[prof].id, w, h, len(webp))
        record(name, BroadcastSender(call, tid, webp, hdr, red, True), call, tid, red, True, [webp], [hdr])

    # one striped picture (3 bands of 16 rows)
    img = Image.fromarray(_smooth(64, 48, 3, 4.0))
    bands = encode_strips(img, 80)
    pid = PROFILES["STANDARD"].id
    headers = [strip_header("ZL1ABC", 40, i, len(bands), pid, 64, b) for i, b in enumerate(bands)]
    record("striped_standard", BroadcastSender.striped("ZL1ABC", bands, headers, 0.25, False),
           "ZL1ABC", 40, 0.25, False, bands, headers)

    _write(out / "expected.json", json.dumps(cases) + "\n")
    print(f"broadcast: {len(cases)} cases -> {out}")


SECTIONS = {"config": make_config, "busy": make_busy, "cwid": make_cwid, "picture": make_picture,
            "broadcast": make_broadcast}


def main(argv: list[str]) -> int:
    names = argv or list(SECTIONS)
    for n in names:
        if n not in SECTIONS:
            print(f"unknown section {n!r}; known: {', '.join(SECTIONS)}", file=sys.stderr)
            return 2
        SECTIONS[n]()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

