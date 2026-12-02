"""Reduced channel-simulator SNR sweep, Python modem vs Rust modem (Task 10b step 4).

Same paired method as testing/thresholds.py (trial j: one fading realisation and one noise
sequence shared by every SNR; dense layout, default receiver settings): per (mode, channel,
SNR) the share of trials in which the single frame is received with all payloads right.
The channels are hf_dsstv.sim.channel's Watterson profiles as testing/matched_layouts.py
builds them. Results go to a JSON file; `--compare a.json b.json` applies the parity rule.

    python sweep_swap.py --out py.json                       # Python modem (reference)
    python sweep_swap.py --rust --out rust.json              # Rust modem swapped in
    python sweep_swap.py --compare py.json rust.json

Run with the repo root as the working directory and PYTHONPATH containing
build/android/core-py (README.md).
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT), str(ROOT / "testing"), str(Path(__file__).resolve().parent)]

import numpy as np  # noqa: E402

STEP = 1.0


def sweep(modes, channels, trials):
    import matched_layouts as ml
    from hf_dsstv.modem.frames import FrameReceiver
    from hf_dsstv.modem.params import DENSE_PILOT_SPACING, PROFILES, with_pilot_spacing

    out = {}
    for channel in channels:
        for name in modes:
            lo, hi = ml.GRID[name]
            if channel != "awgn":
                hi += ml.FADE_EXTRA
            snrs = [float(s) for s in np.arange(lo, hi + 1e-9, STEP)]
            prof = with_pilot_spacing(PROFILES[name], DENSE_PILOT_SPACING)
            ok = np.zeros((trials, len(snrs)), dtype=bool)
            for j in range(trials):
                ch = ml._channel(channel, j)
                pl, x, p_frame = ml._frame(prof, j)
                for i, snr in enumerate(snrs):
                    rx = FrameReceiver(ml.CENTER_HZ)
                    fr = rx.feed(ml._apply(x, p_frame, snr, ch)) + rx.flush()
                    ok[j, i] = len(fr) == 1 and fr[0].payloads == pl
            out[f"{name}/{channel}"] = {"snrs": snrs, "ok_frac": ok.mean(axis=0).tolist(), "trials": trials}
            print(f"{name:9s} {channel:9s} done", flush=True)
    return out


def compare(py_path, rust_path):
    """Parity rule (Task 8): at every point s that has a lower neighbour (s - STEP),
    rust(s) >= python(s - 0.5 dB), python(s - 0.5 dB) read off the straight line between
    python(s - STEP) and python(s)."""
    a, b = json.loads(Path(py_path).read_text()), json.loads(Path(rust_path).read_text())
    bad = 0
    print(f"{'mode/channel':22s} {'points':>6s} {'rust>py(s)':>10s} {'rust<py(s)':>10s} {'rule fails':>10s}")
    for key in a:
        py, ru = np.array(a[key]["ok_frac"]), np.array(b[key]["ok_frac"])
        snrs = a[key]["snrs"]
        py_half = 0.5 * (py[:-1] + py[1:])  # python at s - 0.5 dB, for s = snrs[1:]
        fails = [i + 1 for i in range(len(py_half)) if ru[i + 1] + 1e-12 < py_half[i]]
        bad += len(fails)
        print(f"{key:22s} {len(snrs) - 1:6d} {int((ru > py).sum()):10d} {int((ru < py).sum()):10d} {len(fails):10d}")
        for i in fails:
            print(f"    FAIL at {snrs[i]:+.1f} dB: rust {ru[i]:.2f} < python(s-0.5) {py_half[i - 1]:.2f}")
    print("PARITY RULE:", "PASS" if not bad else f"FAIL ({bad} points)")
    return 1 if bad else 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust", action="store_true", help="run with hfcore_swap installed")
    ap.add_argument("--modes", default="ROBUST,STANDARD,FAST,HYPER")
    ap.add_argument("--channels", default="awgn,moderate,poor")
    ap.add_argument("--trials", type=int, default=30)
    ap.add_argument("--out", default="sweep.json")
    ap.add_argument("--compare", nargs=2)
    a = ap.parse_args()
    if a.compare:
        sys.exit(compare(*a.compare))
    if a.rust:
        import hfcore_swap
        hfcore_swap._install()
        hfcore_swap._verify()
    t0 = time.time()
    res = sweep(a.modes.split(","), a.channels.split(","), a.trials)
    if a.rust:
        print("rust calls:", dict(hfcore_swap.RUST), "fallbacks:", dict(hfcore_swap.FALLBACK))
    Path(a.out).write_text(json.dumps(res))
    print(f"{time.time() - t0:.0f} s -> {a.out}")


if __name__ == "__main__":
    main()
