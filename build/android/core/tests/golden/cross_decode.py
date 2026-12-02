"""Cross decode: Python tools <-> Rust hfcore_tool, plus existing recordings.

Run from anywhere (cargo and the venv python must be usable):

    .venv\\Scripts\\python.exe build\\android\\core\\tests\\golden\\cross_decode.py [options]

    --skip-big     skip recordings over 100 MB (tiny_*.wav; Python needs minutes per file)
    --only SUBSTR  only recordings whose path contains SUBSTR (the tx/rx round trips still run)
    --no-recordings  only the Python <-> Rust round trips

Checks:
 1. Rust `hfcore_tool tx` (whole, and --rows 16 strips) -> Python `tools rx` decodes it.
 2. Python `tools tx` (whole, and --strips 16) -> Rust `hfcore_tool rx` decodes it, and the
    decoded pictures equal Python's own decode of the same file (pixel for pixel).
 3. Existing recordings (testing/rec_audio, testing/sweep tiny_*/smoke/grad_*,
    tests/fixtures *_8k): Rust must decode at least every frame Python decodes, and at
    least as many pictures. Python results are cached in
    build/android/core/target/cross_decode_cache.json (keyed by file size and mtime).
Exit status 0 only if every check passed.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
CORE = HERE.parents[1]
REPO = HERE.parents[4]
sys.path.insert(0, str(REPO))

from hf_dsstv.audio.resample import StreamingDecimator, to_modem_rate  # noqa: E402
from hf_dsstv.audio.wav import read_audio  # noqa: E402
from hf_dsstv.modem.frames import FrameReceiver  # noqa: E402
from hf_dsstv.picture.transfer import ImageComplete, TransferReceiver  # noqa: E402

PY = sys.executable
TOOL = CORE / "target" / "release" / ("hfcore_tool.exe" if sys.platform == "win32" else "hfcore_tool")
CACHE = CORE / "target" / "cross_decode_cache.json"
DATA = HERE / "data"
BIG = 100 * 1024 * 1024
START_TOL = 64  # samples: the streaming decimator lags the whole-file resampler by ~20
CALL = "ZL1ABC"


def sh(cmd, **kw):
    return subprocess.run([str(c) for c in cmd], capture_output=True, text=True, cwd=kw.pop("cwd", REPO), **kw)


def build_tool() -> None:
    r = sh(["cargo", "build", "--release", "--bin", "hfcore_tool"], cwd=CORE)
    if r.returncode != 0:
        raise SystemExit(f"cargo build failed:\n{r.stderr}")


def fixture_array(name: str, key: str) -> bytes:
    idx = json.loads((DATA / f"{name}.json").read_text())
    a = idx["arrays"][key]
    return (DATA / idx["bin"]).read_bytes()[a["offset"]:a["offset"] + a["nbytes"]]


def py_tools(*args):
    return sh([PY, "-m", "hf_dsstv.tools", *args])


def rust_rx(wav, out=None):
    cmd = [TOOL, "rx", wav] + (["--out", out] if out else [])
    t = time.time()
    r = sh(cmd)
    return r, time.time() - t


def parse_rust(stdout: str) -> dict:
    frames, pics = [], []
    for line in stdout.splitlines():
        p = line.split()
        if p and p[0] == "FRAME":
            frames.append((int(p[1]), int(p[2]), int(p[3])))
        elif p and p[0] == "PICTURE":
            pics.append({"tid": int(p[1]), "base": int(p[2]), "idx": int(p[3]), "n": int(p[4]),
                         "bytes": int(p[5]), "file": p[6]})
    return {"frames": frames, "pictures": pics}


# ------------------------------------------------------------------ round trips
def synth_image(path: Path) -> None:
    from PIL import Image
    y, x = np.mgrid[0:120, 0:160]
    rng = np.random.default_rng(5)
    img = np.stack([(x * 255 / 159), (y * 255 / 119), ((x + y) * 255 / 278)], -1)
    img[30:70, 40:100] = [230, 40, 40]
    img[80:110, 10:60, :] = 255 * (((x[80:110, 10:60] // 6 + y[80:110, 10:60] // 6) % 2)[..., None])
    img += rng.normal(0, 6, img.shape)
    Image.fromarray(np.clip(img, 0, 255).astype(np.uint8)).save(path)


def pixels(path: Path) -> np.ndarray:
    from PIL import Image
    return np.asarray(Image.open(path).convert("RGB"))


def round_trips(results: list) -> None:
    def check(name, ok, detail=""):
        results.append((name, bool(ok), detail))
        print(f"  [{'PASS' if ok else 'FAIL'}] {name} {detail}", flush=True)

    with tempfile.TemporaryDirectory() as td:
        td = Path(td)
        whole = fixture_array("plan_STANDARD", "webp")
        (td / "whole.webp").write_bytes(whole)
        bands = [fixture_array("plan_strips_STANDARD", f"band{i}_webp") for i in range(3)]
        for i, b in enumerate(bands):
            (td / f"band{i}.webp").write_bytes(b)

        # 1. Rust tx -> Python rx
        for label, args, expect in [
            ("rust tx whole -> python rx", ["whole.webp"], "1 picture(s) complete"),
            ("rust tx strips(16) -> python rx", ["band0.webp", "band1.webp", "band2.webp", "--rows", "16"],
             "all 3 strips"),
        ]:
            wav = td / (label.split()[2].replace("(16)", "") + ".wav")
            r = sh([TOOL, "tx", *[td / a if a.endswith(".webp") else a for a in args],
                    "--call", CALL, "--out", wav])
            if r.returncode != 0:
                check(label, False, f"tx failed: {r.stderr.strip()}")
                continue
            out = td / ("py_" + wav.stem)
            p = py_tools("rx", wav, out)
            ok = p.returncode == 0 and expect in p.stdout
            check(label, ok, p.stdout.strip().splitlines()[-1] if p.stdout.strip() else p.stderr.strip())

        # 2. Python tx -> Rust rx (and compare the pictures with Python's own decode)
        img = td / "synth.png"
        synth_image(img)
        for label, extra, n_expect in [("python tx whole -> rust rx", [], 1),
                                       ("python tx --strips 16 -> rust rx", ["--strips", "16"], 8)]:
            wav = td / (re.sub(r"\W+", "_", label) + ".wav")
            t = py_tools("tx", img, wav, "--call", CALL, "--preset", "SMALL", *extra)
            if t.returncode != 0:
                check(label, False, f"python tx failed: {t.stderr.strip()}")
                continue
            r, secs = rust_rx(wav, td / ("rs_" + wav.stem))
            res = parse_rust(r.stdout)
            p = py_tools("rx", wav, td / ("pyrx_" + wav.stem))
            detail = f"rust pictures {len(res['pictures'])}/{n_expect}, python rx exit {p.returncode}"
            ok = r.returncode == 0 and len(res["pictures"]) == n_expect and p.returncode == 0
            if ok and not extra:
                # same picture bytes: Rust's WebP decodes to Python's saved PNG
                rs = pixels(td / ("rs_" + wav.stem) / res["pictures"][0]["file"])
                pngs = sorted((td / ("pyrx_" + wav.stem)).glob("*.png"))
                same = len(pngs) == 1 and np.array_equal(rs, pixels(pngs[0]))
                ok = same
                detail += f", pixels identical to python rx: {same}"
            check(label, ok, detail)


# ------------------------------------------------------------------ recordings
def py_decode(path: Path) -> dict:
    """Python's frames and pictures for a file (cmd_rx loop; streaming decimator for big files)."""
    import soundfile as sf
    frx, trx = FrameReceiver(1500.0), TransferReceiver()
    frames, pics = [], [0]

    def handle(fs) -> None:
        for fr in fs:
            frames.append((int(fr.start_sample), sum(b is not None for b in fr.payloads), len(fr.payloads)))
            for ev in trx.add_frame(fr):
                if isinstance(ev, ImageComplete):
                    pics[0] += 1

    t0 = time.time()
    if path.stat().st_size <= BIG:
        x, rate = read_audio(path)
        audio = to_modem_rate(x, rate)
        for i in range(0, len(audio), 8000):
            handle(frx.feed(audio[i:i + 8000]))
        handle(frx.flush())
        mode = "whole-file resample (tools rx)"
    else:
        with sf.SoundFile(str(path)) as f:
            rate = f.samplerate
            dec = StreamingDecimator(rate)
            for blk in f.blocks(blocksize=rate // 10, dtype="float32"):
                handle(frx.feed(dec.process(blk if blk.ndim == 1 else blk[:, 0])))
        handle(frx.feed(dec.process(np.zeros((dec.delay_samples + 1) * dec.factor, dtype=np.float32))))
        handle(frx.flush())
        mode = "streaming decimator"
    return {"frames": frames, "pictures": pics[0], "mode": mode, "secs": time.time() - t0}


def py_cached(path: Path, cache: dict) -> dict:
    st = path.stat()
    key = f"{path.resolve()}|{st.st_size}|{int(st.st_mtime)}"
    if key not in cache:
        print(f"    python decode of {path.name} ({st.st_size / 1e6:.0f} MB) ...", flush=True)
        cache[key] = py_decode(path)
        CACHE.parent.mkdir(parents=True, exist_ok=True)
        CACHE.write_text(json.dumps(cache))
    return cache[key]


def compare(pyr: dict, rs: dict) -> tuple[int, int, int]:
    """(python frames with a codeword ok, matched by a Rust frame with >= as many ok, extra Rust frames)"""
    rframes = sorted(rs["frames"])
    starts = np.array([f[0] for f in rframes]) if rframes else np.array([], dtype=int)
    matched = 0
    used = set()
    pframes = [f for f in pyr["frames"] if f[1] > 0]
    for s, ok, _ in pframes:
        cands = np.nonzero(np.abs(starts - s) <= START_TOL)[0] if len(starts) else []
        hit = next((int(i) for i in cands if rframes[int(i)][1] >= ok), None)
        if hit is not None:
            matched += 1
            used.add(hit)
    return len(pframes), matched, len(rframes) - len(used)


# Real off-air KiwiSDR captures (owner, 2026-12-03), tracked in tests/golden/offair/.
# Minimums pinned from the first run (Python and Rust agreed exactly, strips byte-identical):
# a regression in either decoder that loses frames or pictures fails here, and these files
# also stop the recordings check going vacuous (0 vs 0) when the git-ignored testing/ is absent.
OFFAIR_MIN = {  # file name: (frames with a codeword ok, completed pictures/strips in Rust)
    "offair_PSK8_7081kHz_20261128.wav": (49, 6),
    "offair_ROBUST_zl2bkw_kiwisdr.wav": (146, 8),
}


def recordings(args, results: list) -> list:
    files = sorted((HERE / "offair").glob("*.wav"))
    for pat in ("testing/rec_audio/*.wav", "testing/sweep/tiny_*.wav", "testing/sweep/smoke.wav",
                "testing/sweep/grad_*.wav", "tests/fixtures/*_8k.wav"):
        files += sorted(REPO.glob(pat))
    files = [f for f in files if not (args.skip_big and f.stat().st_size > BIG)]
    if args.only:
        files = [f for f in files if args.only in str(f)]
    cache = json.loads(CACHE.read_text()) if CACHE.exists() else {}
    rows = []
    for f in files:
        pyr = py_cached(f, cache)
        r, secs = rust_rx(f)
        rs = parse_rust(r.stdout)
        if r.returncode == 1:
            ok, detail = False, r.stderr.strip()
            rows.append((f.name, pyr, rs, secs, (0, 0, 0), ok))
            results.append((f"recording {f.name}", ok, detail))
            continue
        pn, matched, extra = compare(pyr, rs)
        rows.append((f.name, pyr, rs, secs, (pn, matched, extra), None))
        ok = matched == pn and len(rs["pictures"]) >= pyr["pictures"]
        if f.name in OFFAIR_MIN:
            min_frames, min_pics = OFFAIR_MIN[f.name]
            ok = ok and pn >= min_frames and matched >= min_frames and len(rs["pictures"]) >= min_pics
        results.append((f"recording {f.name}", ok,
                        f"python frames {pn}, matched {matched}, rust extra {extra}, "
                        f"pictures py {pyr['pictures']} rust {len(rs['pictures'])}"))
        print(f"  [{'PASS' if ok else 'FAIL'}] {f.name}: python frames {pn}, matched {matched}, "
              f"rust frames {len(rs['frames'])}, pictures py {pyr['pictures']} / rust {len(rs['pictures'])}",
              flush=True)
    return rows


def print_table(rows) -> None:
    print("\nper-file table (frames = frames with at least one codeword decoded)")
    hdr = f"{'file':<62} {'py fr':>6} {'rs fr':>6} {'matched':>8} {'rs extra':>8} {'py pic':>6} {'rs pic':>6} {'py s':>7} {'rs s':>6}"
    print(hdr)
    for name, pyr, rs, secs, (pn, matched, extra), _ in rows:
        print(f"{name[:62]:<62} {pn:>6} {len(rs['frames']):>6} {matched:>8} {extra:>8} "
              f"{pyr['pictures']:>6} {len(rs['pictures']):>6} {pyr['secs']:>7.1f} {secs:>6.1f}")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--skip-big", action="store_true")
    ap.add_argument("--only", default=None)
    ap.add_argument("--no-recordings", action="store_true")
    args = ap.parse_args()
    build_tool()
    results: list = []
    print("round trips")
    round_trips(results)
    if not args.no_recordings:
        print("recordings")
        rows = recordings(args, results)
        print_table(rows)
    bad = [r for r in results if not r[1]]
    print(f"\n{len(results) - len(bad)}/{len(results)} checks passed")
    for name, _, detail in bad:
        print(f"FAILED: {name}: {detail}")
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
