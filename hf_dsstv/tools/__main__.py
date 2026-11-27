"""CLI: tx (image -> audio), rx (audio -> pictures), sim (channel simulator),
loopback (two stations offline over the simulator), and the live station:
devices (sound cards), config (edit config.json), listen, send (broadcast)
and connect (connected transfer).

Exit codes: 0 success; 1 bad input, arguments, config, rig or sound-card error
(one-line message, no traceback); 2 from ``rx`` when no picture completed, and
from ``loopback``/``send``/``connect`` when the transfer failed; 3 from
``send``/``connect`` when a guard (band segment) blocked the transmission; 130
when ``send``/``connect`` was stopped with Ctrl+C. In ``rx`` an undecodable
received thumbnail or picture prints a warning and decoding continues.
"""
from __future__ import annotations

import argparse
import json
import sys
import zlib
from dataclasses import replace
from pathlib import Path

import numpy as np

from hf_dsstv.audio.resample import from_modem_rate, to_modem_rate
from hf_dsstv.audio.wav import read_audio, write_audio
from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.modem.frames import FrameReceiver, build_frame
from hf_dsstv.modem.params import DEFAULT_CENTER_HZ, FRAME_SECONDS, FS, PROFILES
from hf_dsstv.picture.compress import (
    SizePreset, compress_webp, load_image, make_thumbnail, prepare_image,
)
from hf_dsstv.picture.fountain import symbol_size
from hf_dsstv.picture.store import free_stem, picture_stem, save_png, save_received_picture
from hf_dsstv.picture.strips import StripAssembler, encode_strips, strip_header
from hf_dsstv.picture.transfer import (
    HeaderReceived, ImageComplete, ImageHeader, Progress, ThumbnailReceived, TransferReceiver,
    plan_broadcast,
)
from hf_dsstv.sim.channel import PROFILES as CHANNEL_PROFILES, simulate

OUT_RATE = 48000
SILENCE_S = 0.5
PEAK = 0.9
RX_CHUNK = FS  # one second of 8 kHz audio per feed


class _Parser(argparse.ArgumentParser):
    def error(self, message):  # argparse exits 2 by default; 2 is reserved for rx "nothing decoded"
        raise ValueError(message)


def _build_parser() -> argparse.ArgumentParser:
    p = _Parser(prog="python -m hf_dsstv.tools", description="HF DSSTV command-line tools")
    sub = p.add_subparsers(dest="cmd", required=True, parser_class=_Parser)

    tx = sub.add_parser("tx", help="encode a picture to an audio file")
    tx.add_argument("image")
    tx.add_argument("out")
    tx.add_argument("--call", required=True)
    tx.add_argument("--profile", default="STANDARD", type=str.upper, choices=list(PROFILES))
    tx.add_argument("--preset", default="QVGA", type=str.upper, choices=[s.name for s in SizePreset])
    tx.add_argument("--quality", type=int, default=60)
    tx.add_argument("--strips", type=int, default=0, metavar="ROWS",
                    help="send as horizontal bands of ROWS rows, each its own transfer, so "
                         "received bands show even if the rest fail (0 = whole picture; 16 suggested)")
    tx.add_argument("--redundancy", type=float, default=25.0, help="percent, 0-100")
    tx.add_argument("--center", type=float, default=DEFAULT_CENTER_HZ)

    rx = sub.add_parser("rx", help="decode pictures from an audio file")
    rx.add_argument("input")
    rx.add_argument("outdir")
    rx.add_argument("--center", type=float, default=DEFAULT_CENTER_HZ)

    sim = sub.add_parser("sim", help="pass an audio file through the HF channel simulator")
    sim.add_argument("input")
    sim.add_argument("out")
    sim.add_argument("--snr", type=float, required=True, help="dB in 2500 Hz")
    sim.add_argument("--channel", default="awgn", choices=["awgn", *CHANNEL_PROFILES])
    sim.add_argument("--offset", type=float, default=0.0, help="frequency offset, Hz")
    sim.add_argument("--ppm", type=float, default=0.0, help="clock offset, ppm")
    sim.add_argument("--seed", type=int, default=0)

    lb = sub.add_parser("loopback", help="run two stations offline over the channel simulator")
    lb.add_argument("image")
    lb.add_argument("--mode", default="connect", choices=["connect", "broadcast"])
    lb.add_argument("--snr", type=float, default=15.0, help="dB in 2500 Hz")
    lb.add_argument("--channel", default="good", choices=["awgn", *CHANNEL_PROFILES])
    lb.add_argument("--offset", type=float, default=0.0, help="frequency offset, Hz")
    lb.add_argument("--ppm", type=float, default=0.0, help="clock offset, ppm")
    lb.add_argument("--seed", type=int, default=0)
    lb.add_argument("--preset", default="QVGA", type=str.upper, choices=[s.name for s in SizePreset])
    lb.add_argument("--quality", type=int, default=60)
    lb.add_argument("--caller", default="ZL1AAA")
    lb.add_argument("--callee", default="ZL2BBB")
    lb.add_argument("--save-dir", default=None, help="write each over as over_<NN>_<CALL>.wav")
    lb.add_argument("--ask", action="store_true", help="the callee's operator accepts (ask mode)")
    lb.add_argument("--deaf-callee", action="store_true",
                    help="drop every over the callee sends (no-answer test)")
    lb.add_argument("--max-s", type=float, default=900.0, help="virtual time limit, s")

    sub.add_parser("devices", help="list sound cards (for audio_in / audio_out)")

    cf = sub.add_parser("config", help="show or edit the station config file")
    cf.add_argument("--set", action="append", default=[], metavar="KEY=VALUE",
                    help="e.g. callsign=ZL1ABC, audio_in=USB, rig.backend=flrig (repeatable)")
    cf.add_argument("--show", action="store_true", help="print the settings (the default)")

    ls = sub.add_parser("listen", help="receive with the live station")
    ls.add_argument("--seconds", type=float, default=None, help="stop after N s (default: Ctrl+C)")

    sd = sub.add_parser("send", help="broadcast a picture with the live station")
    sd.add_argument("image")
    cn = sub.add_parser("connect", help="send a picture to one station (connected mode)")
    cn.add_argument("call")
    cn.add_argument("image")
    for sp in (sd, cn):
        sp.add_argument("--preset", default="QVGA", type=str.upper,
                        choices=[s.name for s in SizePreset])
        sp.add_argument("--quality", type=int, default=60)
    return p


# ---------------------------------------------------------------- tx
def _write_plans(out: str, profile, plans: list, center: float) -> float:
    """Build the frames of every plan into one audio file; returns airtime in s."""
    pieces = [np.zeros(int(SILENCE_S * FS), dtype=np.float32)]
    frames = 0
    for plan in plans:
        pieces += [build_frame(profile, fc, pkts, center) for fc, pkts in plan]
        frames += len(plan)
    pieces.append(np.zeros(int(SILENCE_S * FS), dtype=np.float32))
    audio = np.concatenate(pieces).astype(np.float64)
    peak = float(np.max(np.abs(audio)))
    if peak > 0:
        audio *= PEAK / peak
    write_audio(out, from_modem_rate(audio, OUT_RATE), OUT_RATE)
    return frames * FRAME_SECONDS


def _tx_strips(a, call: str, profile, img) -> int:
    bands = encode_strips(img, a.quality, a.strips)
    count = len(bands)
    base = zlib.crc32(b"".join(bands)) & 0xFF
    thumb = make_thumbnail(img)
    plans = []
    for i, band in enumerate(bands):
        h = strip_header(call, base, i, count, profile.id, img.width, band, thumb, rows=a.strips)
        plans.append(plan_broadcast(band, h, a.redundancy / 100.0))
    airtime = _write_plans(a.out, profile, plans, a.center)
    print(f"picture {img.width}x{count * a.strips} as {count} strips of {a.strips} rows, "
          f"{sum(len(b) for b in bands)} bytes, profile {profile.name}, "
          f"airtime {airtime:.1f} s ({airtime / 60:.2f} min)")
    return 0


def cmd_tx(a) -> int:
    call = normalize_callsign(a.call)
    if not 0 <= a.redundancy <= 100:
        raise ValueError("--redundancy must be 0-100 (percent)")
    profile = PROFILES[a.profile]
    img = prepare_image(load_image(a.image), SizePreset[a.preset])
    if a.strips:
        if not 1 <= a.strips <= 255:
            raise ValueError("--strips must be 1-255 rows")
        return _tx_strips(a, call, profile, img)
    webp = compress_webp(img, a.quality)
    header = ImageHeader(call, "CQ", zlib.crc32(webp) & 0xFF, profile.id,
                         img.width, img.height, len(webp), make_thumbnail(img))
    plan = plan_broadcast(webp, header, a.redundancy / 100.0)
    pieces = [np.zeros(int(SILENCE_S * FS), dtype=np.float32)]
    pieces += [build_frame(profile, fc, pkts, a.center) for fc, pkts in plan]
    pieces.append(np.zeros(int(SILENCE_S * FS), dtype=np.float32))
    audio = np.concatenate(pieces).astype(np.float64)
    peak = float(np.max(np.abs(audio)))
    if peak > 0:
        audio *= PEAK / peak
    write_audio(a.out, from_modem_rate(audio, OUT_RATE), OUT_RATE)
    k =-(-len(webp) // symbol_size(profile))
    print(f"picture {img.width}x{img.height}, {len(webp)} bytes, k={k}, "
          f"{len(plan)} frames, airtime {len(plan) * FRAME_SECONDS:.1f} s "
          f"({len(plan) * FRAME_SECONDS / 60:.2f} min), profile {profile.name}")
    return 0


# ---------------------------------------------------------------- rx
def cmd_rx(a) -> int:
    x, rate = read_audio(a.input)
    audio = to_modem_rate(x, rate)
    outdir = Path(a.outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    frx = FrameReceiver(a.center)
    trx = TransferReceiver()
    strips = StripAssembler()
    state = {"snrs": [], "offs": [], "frames": 0, "pictures": 0, "calls": {}, "last_k": {},
             "strip_stems": {}, "strip_pictures": 0, "done": set()}

    def handle(frames) -> None:
        for fr in frames:
            state["frames"] += 1
            state["snrs"].append(fr.snr_db)
            state["offs"].append(fr.freq_offset_hz)
            for ev in trx.add_frame(fr):
                on_event(ev)

    def on_event(ev) -> None:
        if isinstance(ev, HeaderReceived):
            h = ev.header
            state["calls"][h.transfer_id] = h.from_call
            print(f"header: {h.from_call} -> {h.to_call}, id {h.transfer_id}, "
                  f"{h.width}x{h.height}, {h.length} bytes")
        elif isinstance(ev, ThumbnailReceived):
            call = state["calls"].get(ev.transfer_id)
            if call:
                stem = picture_stem(call, ev.transfer_id)
                if save_png(ev.webp, outdir / f"{stem}_thumb.png"):
                    print(f"thumbnail: {stem}_thumb.png")
                else:
                    print(f"warning: could not decode thumbnail from {call} id {ev.transfer_id}",
                          file=sys.stderr)
        elif isinstance(ev, Progress):
            if state["last_k"].get(ev.transfer_id) != ev.received:
                state["last_k"][ev.transfer_id] = ev.received
                print(f"progress: id {ev.transfer_id} {ev.received}/{ev.k} packets")
        elif isinstance(ev, ImageComplete):
            if ev.header.strip_count:
                save_strip(ev)
            else:
                save_picture(ev)

    def save_strip(ev: ImageComplete) -> None:
        """Save one band and rewrite the picture so far (missing bands stay black)."""
        h = ev.header
        pic = strips.add(h, ev.webp)
        if pic is None:
            print(f"warning: band {h.strip_index + 1}/{h.strip_count} from {h.from_call} "
                  f"id {h.transfer_id} rejected", file=sys.stderr)
            return
        key = (pic.from_call, pic.base_tid)
        if key not in state["strip_stems"]:
            state["strip_stems"][key] = free_stem(outdir, picture_stem(pic.from_call, pic.base_tid))
        stem = state["strip_stems"][key]
        snrs = state["snrs"]
        mean_snr = float(np.mean(snrs)) if snrs else None
        (outdir / f"{stem}_s{h.strip_index:02d}.webp").write_bytes(ev.webp)
        pic.render().save(outdir / f"{stem}.png")
        meta = {
            "from_call": pic.from_call, "base_transfer_id": pic.base_tid,
            "width": pic.width, "height": pic.height, "strip_rows": pic.rows,
            "strips": pic.count, "received": pic.received, "missing": pic.missing,
            "complete": pic.complete, "mean_snr_db": mean_snr,
        }
        (outdir / f"{stem}.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
        print(f"strip {h.strip_index + 1}/{pic.count}: {stem} has {len(pic.received)}/{pic.count} "
              f"bands, missing {pic.missing or 'none'}")
        if pic.complete and key not in state["done"]:
            state["done"].add(key)
            state["strip_pictures"] += 1
            print(f"picture complete: {stem}.png ({pic.width}x{pic.height}, all {pic.count} strips)")

    def save_picture(ev: ImageComplete) -> None:
        h = replace(ev.header, transfer_id=ev.transfer_id)
        snrs = state["snrs"]
        mean_snr = float(np.mean(snrs)) if snrs else None
        png, ok = save_received_picture(
            outdir, h, ev.webp, mean_snr_db=mean_snr,
            freq_offset_hz=float(np.mean(state["offs"])) if state["offs"] else None)
        stem = png.stem  # may carry a _2, _3 ... suffix if the name was taken
        if not ok:
            print(f"warning: could not decode picture from {h.from_call} id {ev.transfer_id} "
                  f"(raw data kept in {stem}.webp)", file=sys.stderr)
            return
        state["pictures"] += 1
        print(f"picture complete: {stem}.png ({h.width}x{h.height}, {len(ev.webp)} bytes, "
              f"mean SNR {mean_snr:.1f} dB)")

    for i in range(0, len(audio), RX_CHUNK):
        handle(frx.feed(audio[i:i + RX_CHUNK]))
    handle(frx.flush())
    snrs = state["snrs"]
    complete = state["pictures"] + state["strip_pictures"]
    print(f"{state['frames']} frames decoded, {complete} picture(s) complete"
          + (f", final mean SNR {np.mean(snrs):.1f} dB" if snrs else ""))
    return 0 if complete else 2


# ---------------------------------------------------------------- sim
def cmd_sim(a) -> int:
    x, rate = read_audio(a.input)
    y = simulate(to_modem_rate(x, rate), a.snr, a.channel, a.offset, a.ppm, a.seed)
    peak = float(np.max(np.abs(y))) if len(y) else 0.0
    if peak > PEAK:
        y = y * (PEAK / peak)
    write_audio(a.out, from_modem_rate(y, OUT_RATE), OUT_RATE)
    print(f"wrote {a.out} ({len(y) / FS:.1f} s, {a.channel}, {a.snr:g} dB)")
    return 0


# ---------------------------------------------------------------- loopback
def _describe(ev) -> str | None:
    from hf_dsstv.station import engine as E
    from hf_dsstv.station.live import describe_event
    from hf_dsstv.station.loopback import HarnessNote
    if isinstance(ev, HarnessNote):
        return ev.msg
    if isinstance(ev, (E.RxProgress, E.BusyWarning)):
        return None  # too chatty, or not relevant offline
    return describe_event(ev)


def cmd_loopback(a) -> int:
    from hf_dsstv.station.loopback import run_loopback
    callee = normalize_callsign(a.callee)

    def show(t, call, ev) -> None:
        text = _describe(ev)
        if text is not None:
            print(f"{t:7.1f} s  {call:<8} {text}")

    drop = (lambda i, call, msgs: call == callee) if a.deaf_callee else None
    r = run_loopback(a.image, mode=a.mode, caller=a.caller, callee=callee, snr_db=a.snr,
                     channel=a.channel, freq_hz=a.offset, ppm=a.ppm, seed=a.seed,
                     preset=SizePreset[a.preset], quality=a.quality, auto_accept=not a.ask,
                     save_dir=Path(a.save_dir) if a.save_dir else None, drop=drop,
                     max_s=a.max_s, on_event=show)
    extra = f", profile {r.profile}" if r.profile else ""
    extra += f", collisions {r.collisions}" if r.collisions else ""
    extra += f", failure: {r.failure}" if r.failure else ""
    print(f"success {r.success}, airtime {r.airtime_s:.1f} s, elapsed {r.elapsed_s:.1f} s, "
          f"overs saved {len(r.overs)}{extra}")
    return 0 if r.success else 2


# ---------------------------------------------------------------- live station
_TRUE = ("1", "true", "yes", "on")
_FALSE = ("0", "false", "no", "off")


def _load_cfg(path: Path):
    """load_config with the file named in every error and warning; on an error
    nothing is ever saved (the caller stops), so the user's file is untouched."""
    import warnings
    from hf_dsstv.station.config import load_config
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            cfg = load_config(path)
        except (ValueError, OSError, TypeError) as e:
            raise ValueError(f"cannot use the config file {path}: {e}") from None
    for w in caught:
        print(f"warning: config file {path}: {w.message} (removed if the file is saved)",
              file=sys.stderr)
    return cfg


def _parse_value(key: str, raw: str, allowed: tuple):
    if type(None) in allowed and raw.strip().lower() in ("", "none", "null"):
        return None
    if bool in allowed:
        if raw.strip().lower() in _TRUE:
            return True
        if raw.strip().lower() in _FALSE:
            return False
        raise ValueError(f"{key}: expected true or false, not {raw!r}")
    try:
        if int in allowed:
            return int(raw)
        if float in allowed:
            v = float(raw)
            if not np.isfinite(v):
                raise ValueError
            return v
    except ValueError:
        raise ValueError(f"{key}: expected a number, not {raw!r}") from None
    return raw


def _check_cfg(cfg) -> None:
    """Range checks on values that would otherwise only fail on air."""
    if not 0 < cfg.tx_level <= 1:
        raise ValueError("tx_level must be above 0 and at most 1")
    if not 0 <= cfg.redundancy <= 1:
        raise ValueError("redundancy must be 0-1 (0.25 = 25 %)")
    if cfg.default_profile.upper() not in PROFILES:
        raise ValueError(f"default_profile must be one of {', '.join(PROFILES)}")
    if cfg.rig.serial_line.upper() not in ("RTS", "DTR"):
        raise ValueError("rig.serial_line must be RTS or DTR")
    if cfg.ptt_lead_ms < 0 or cfg.ptt_tail_ms < 0:
        raise ValueError("ptt_lead_ms and ptt_tail_ms must be 0 or more")
    if not 5 <= cfg.cw_wpm <= 60:
        raise ValueError("cw_wpm must be 5-60")
    if not 300 <= cfg.center_hz <= 2700:
        raise ValueError("center_hz must be 300-2700")
    if cfg.busy_warn_s <= 0:
        raise ValueError("busy_warn_s must be above 0")


def cmd_config(a) -> int:
    from dataclasses import asdict
    from hf_dsstv.station.config import (
        config_from_dict, default_config_path, field_types, save_config,
    )
    from hf_dsstv.station.live import effective_rx_dir
    path = default_config_path()
    cfg = _load_cfg(path)
    if a.set:
        types = field_types()
        data = asdict(cfg)
        for item in a.set:
            key, sep, raw = item.partition("=")
            key = key.strip()
            if not sep:
                raise ValueError(f"--set needs KEY=VALUE, not {item!r}")
            if key not in types:
                raise ValueError(f"unknown config key {key!r} (known: {', '.join(types)})")
            value = _parse_value(key, raw.strip(), types[key])
            if key.startswith("rig."):
                data["rig"][key[4:]] = value
            else:
                data[key] = value
        new = config_from_dict(data)
        _check_cfg(new)
        new.default_profile = new.default_profile.upper()
        new.rig.serial_line = new.rig.serial_line.upper()
        save_config(new, path)
        print(f"saved {path}")
        cfg = new
        if not a.show:
            return 0
    print(f"config file: {path}{'' if path.exists() else ' (not created yet: defaults)'}")
    data = asdict(cfg)
    rig = data.pop("rig")
    for k, v in [*data.items(), *((f"rig.{k}", v) for k, v in rig.items())]:
        text = "none" if v is None else str(v)
        if k == "rx_dir" and not v:
            text = f"(default: {effective_rx_dir(cfg)})"
        print(f"{k} = {text}")
    return 0


def cmd_devices(a) -> int:
    from hf_dsstv.station import live
    try:
        devs = live.list_devices()
    except live.AudioError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    if not devs:
        print("no sound devices found")
        return 0
    print("index  in  out  rate   name (host API)")
    for d in devs:
        mark = " [default input]" if d.get("default_input") else ""
        mark += " [default output]" if d.get("default_output") else ""
        api = f" ({d['hostapi']})" if d.get("hostapi") else ""
        print(f"{d['index']:5d} {d['max_input_channels']:3d} {d['max_output_channels']:4d}  "
              f"{d['default_samplerate']:5.0f}  {d['name']}{api}{mark}")
    print("set with: config --set audio_in=<index or part of the name> "
          "--set audio_out=<index or part of the name>")
    return 0


def _cmd_live(command: str):
    def run(a) -> int:
        from hf_dsstv.station import live
        from hf_dsstv.station.config import default_config_path
        path = default_config_path()
        cfg = _load_cfg(path)
        try:
            _check_cfg(cfg)  # a hand-edited file gets the same range checks as config --set
        except ValueError as e:
            raise ValueError(f"config file {path}: {e}") from None
        kw = {}
        if command in ("send", "connect"):
            kw = dict(image=a.image, preset=SizePreset[a.preset], quality=a.quality)
        if command == "connect":
            kw["callsign"] = a.call
        if command == "listen":
            kw["seconds"] = a.seconds
        return live.run_station(cfg, command, **kw)
    return run


def main(argv=None) -> int:
    try:
        args = _build_parser().parse_args(argv)
        return {"tx": cmd_tx, "rx": cmd_rx, "sim": cmd_sim,
                "loopback": cmd_loopback, "devices": cmd_devices, "config": cmd_config,
                "listen": _cmd_live("listen"), "send": _cmd_live("send"),
                "connect": _cmd_live("connect")}[args.cmd](args)
    except SystemExit as e:  # --help
        return int(e.code or 0)
    except (ValueError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    except Exception as e:  # unexpected: still one line, no traceback
        print(f"error: {type(e).__name__}: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
