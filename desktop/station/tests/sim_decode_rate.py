"""Python-side decode rates for tests/sim.rs::rust_sim_decode_rates_match_python.

Usage (repo root):  python desktop/station/tests/sim_decode_rate.py FRAMES CHANNEL:SNR [CHANNEL:SNR ...]
Prints one JSON object {"channel:snr": rate}. Per frame j: one STANDARD DATA frame
(payload bytes (i*31 + k*7 + j) & 255, 4000 zero samples either side), hf_dsstv.sim.channel.simulate
with seed j, hf_dsstv.modem.frames.FrameReceiver; success = exactly one frame, all payloads right.
tests/sim.rs builds the identical frames.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))

import numpy as np  # noqa: E402

from hf_dsstv.link.frame_header import FrameClass  # noqa: E402
from hf_dsstv.modem.frames import FrameReceiver, build_frame  # noqa: E402
from hf_dsstv.modem.params import PROFILES  # noqa: E402
from hf_dsstv.sim.channel import simulate  # noqa: E402

PAD = 4000


def payloads(prof, j):
    return [bytes((i * 31 + k * 7 + j) & 255 for i in range(prof.info_bytes_per_codeword))
            for k in range(prof.codewords_per_frame)]


def main() -> None:
    frames = int(sys.argv[1])
    prof = PROFILES["STANDARD"]
    out = {}
    for spec in sys.argv[2:]:
        channel, snr = spec.split(":")
        ok = 0
        for j in range(frames):
            pl = payloads(prof, j)
            f = build_frame(prof, FrameClass.DATA, pl, 1500.0)
            x = np.concatenate([np.zeros(PAD), f, np.zeros(PAD)])
            y = simulate(x, float(snr), channel, seed=j)
            rx = FrameReceiver(1500.0)
            fr = rx.feed(y) + rx.flush()
            ok += len(fr) == 1 and fr[0].payloads == pl
        out[spec] = ok / frames
    print(json.dumps(out))


if __name__ == "__main__":
    main()
