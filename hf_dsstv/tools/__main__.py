"""CLI: tx (image -> audio), rx (audio -> pictures), sim (channel simulator),
loopback (two stations offline over the simulator).

Exit codes: 0 success; 1 bad input or arguments (one-line message, no
traceback); 2 from ``rx`` when no picture completed, and from ``loopback``
when the transfer failed. In ``rx`` an undecodable
received thumbnail or picture prints a warning and decoding continues.
"""
from __future__ import annotations

import argparse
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
from hf_dsstv.picture.store import picture_stem, save_png, save_received_picture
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
    return p


# ---------------------------------------------------------------- tx
def cmd_tx(a) -> int:
    call = normalize_callsign(a.call)
    if not 0 <= a.redundancy <= 100:
        raise ValueError("--redundancy must be 0-100 (percent)")
    profile = PROFILES[a.profile]
    img = prepare_image(load_image(a.image), SizePreset[a.preset])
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
    state = {"snrs": [], "offs": [], "frames": 0, "pictures": 0, "calls": {}, "last_k": {}}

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
            save_picture(ev)

    def save_picture(ev: ImageComplete) -> None:
        h = replace(ev.header, transfer_id=ev.transfer_id)
        stem = picture_stem(h.from_call, ev.transfer_id)
        snrs = state["snrs"]
        mean_snr = float(np.mean(snrs)) if snrs else None
        _, ok = save_received_picture(
            outdir, h, ev.webp, mean_snr_db=mean_snr,
            freq_offset_hz=float(np.mean(state["offs"])) if state["offs"] else None)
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
    print(f"{state['frames']} frames decoded, {state['pictures']} picture(s) complete"
          + (f", final mean SNR {np.mean(snrs):.1f} dB" if snrs else ""))
    return 0 if state["pictures"] else 2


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
    from hf_dsstv.station.loopback import HarnessNote
    if isinstance(ev, E.SessionUpdate):
        return f"{ev.role} {ev.state}: {ev.detail}"
    if isinstance(ev, E.TxStarted):
        return f"TX {ev.kind}"
    if isinstance(ev, E.TxProgress):
        return f"{ev.to_call} has {ev.received}/{ev.needed} packets"
    if isinstance(ev, E.IncomingConnect):
        return f"incoming call from {ev.from_call}"
    if isinstance(ev, E.RxThumbnail):
        return f"thumbnail from {ev.from_call}"
    if isinstance(ev, E.RxImage):
        return f"picture from {ev.from_call} ({len(ev.webp)} bytes) saved as {ev.path}"
    if isinstance(ev, (E.Blocked, E.RigProblem)):
        return f"{type(ev).__name__}: {getattr(ev, 'reason', None) or getattr(ev, 'message', '')}"
    if isinstance(ev, (E.Log, HarnessNote)):
        return ev.msg
    return None  # TxFinished, RxProgress, BusyWarning: too chatty or not relevant offline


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


def main(argv=None) -> int:
    try:
        args = _build_parser().parse_args(argv)
        return {"tx": cmd_tx, "rx": cmd_rx, "sim": cmd_sim,
                "loopback": cmd_loopback}[args.cmd](args)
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
