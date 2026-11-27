import json
from fractions import Fraction

import numpy as np
import pytest
import soundfile as sf
from PIL import Image
from scipy.signal import resample_poly

from hf_dsstv.audio.wav import read_audio, write_audio
from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image
from hf_dsstv.tools.__main__ import main


def make_test_picture(path, size=(320, 240)):
    w, h = size
    xx, yy = np.meshgrid(np.linspace(0, 255, w), np.linspace(0, 255, h))
    arr = np.stack([xx, yy, 255 - (xx + yy) / 2], axis=-1).astype(np.uint8)
    Image.fromarray(arr, "RGB").save(path)


def run(args, check=True):
    rc = main([str(a) for a in args])
    if check:
        assert rc == 0, f"{args} exited {rc}"
    return rc


def expected_webp_bytes(src, preset, quality):
    return compress_webp(prepare_image(load_image(src), SizePreset[preset]), quality)


def resampled(x, src_rate, dst_rate):
    r = Fraction(dst_rate, src_rate)
    return resample_poly(x, r.numerator, r.denominator)


def tx_small(tmp_path, redundancy=40):
    src = tmp_path / "in.png"
    make_test_picture(src)
    run(["tx", src, tmp_path / "tx.wav", "--call", "ZL4DOG", "--preset", "SMALL",
         "--redundancy", redundancy])
    return src


def assert_decoded(tmp_path, src, audio_path):
    out = tmp_path / "out"
    run(["rx", audio_path, out])
    got = list(out.glob("ZL4DOG_*.webp"))
    assert len(got) == 1
    assert got[0].read_bytes() == expected_webp_bytes(src, "SMALL", 60)
    assert got[0].with_suffix(".png").exists()


def test_e2e_moderate_channel(tmp_path):
    src = tx_small(tmp_path)
    run(["sim", tmp_path / "tx.wav", tmp_path / "ch.wav", "--snr", "15", "--channel", "moderate",
         "--offset", "20", "--ppm", "50"])
    run(["rx", tmp_path / "ch.wav", tmp_path / "out"])
    got = list((tmp_path / "out").glob("ZL4DOG_*.webp"))
    assert len(got) == 1 and got[0].read_bytes() == expected_webp_bytes(src, "SMALL", 60)
    meta = json.loads(got[0].with_suffix(".json").read_text())
    assert meta["from_call"] == "ZL4DOG" and meta["to_call"] == "CQ" and meta["profile"] == "STANDARD"
    assert meta["width"] == 160 and meta["height"] == 120
    assert meta["bytes"] == len(got[0].read_bytes())
    assert meta["transfer_id"] == int(got[0].stem.split("_")[1])
    assert isinstance(meta["mean_snr_db"], float) and isinstance(meta["freq_offset_hz"], float)
    assert meta["received_utc"]
    # the PNG is the decoded picture
    assert Image.open(got[0].with_suffix(".png")).size == (160, 120)


def test_tx_audio_format_and_silence(tmp_path, capsys):
    tx_small(tmp_path)
    x, rate = read_audio(tmp_path / "tx.wav")
    assert rate == 48000 and x.ndim == 1
    n = int(0.5 * 48000)
    assert np.max(np.abs(x[: n - 200])) < 1e-3 and np.max(np.abs(x[-(n - 200):])) < 1e-3
    assert np.max(np.abs(x)) > 0.5
    printed = capsys.readouterr().out
    assert "airtime" in printed and "k=" in printed and "frames" in printed


def test_rx_accepts_44k1_stereo(tmp_path):
    src = tx_small(tmp_path)
    x, rate = read_audio(tmp_path / "tx.wav")
    y = resampled(x, rate, 44100)
    stereo = np.stack([y, 0.8 * y], axis=1)
    sf.write(str(tmp_path / "st.wav"), stereo, 44100, subtype="PCM_16")
    x2, r2 = read_audio(tmp_path / "st.wav")
    assert r2 == 44100 and x2.shape[1] == 2
    assert_decoded(tmp_path, src, tmp_path / "st.wav")


@pytest.mark.parametrize("ext,rate", [(".flac", 48000), (".wav", 8000), (".wav", 11025), (".wav", 22050)])
def test_export_import_formats_and_rates(tmp_path, ext, rate):
    src = tx_small(tmp_path)
    x, r = read_audio(tmp_path / "tx.wav")
    rec = tmp_path / f"rec{ext}"
    write_audio(rec, resampled(x, r, rate) if rate != r else x, rate)
    got, got_rate = read_audio(rec)
    assert got_rate == rate and got.ndim == 1
    assert_decoded(tmp_path, src, rec)


def test_thumbnail_written(tmp_path):
    tx_small(tmp_path)
    run(["rx", tmp_path / "tx.wav", tmp_path / "out"])
    thumbs = list((tmp_path / "out").glob("ZL4DOG_*_thumb.png"))
    assert len(thumbs) == 1 and Image.open(thumbs[0]).size[0] <= 40


def test_import_rejects_unsupported(tmp_path, capsys):
    (tmp_path / "x.mp3").write_bytes(b"ID3fake")
    assert run(["rx", tmp_path / "x.mp3", tmp_path / "o"], check=False) == 1
    err = capsys.readouterr().err
    assert err.startswith("error:") and "Traceback" not in err and len(err.strip().splitlines()) == 1


def test_import_rejects_bad_rate_and_corrupt_and_missing(tmp_path):
    sf.write(str(tmp_path / "hi.wav"), np.zeros(1000), 96000)
    assert run(["rx", tmp_path / "hi.wav", tmp_path / "o"], check=False) == 1
    (tmp_path / "bad.wav").write_bytes(b"not a wav file at all")
    assert run(["rx", tmp_path / "bad.wav", tmp_path / "o"], check=False) == 1
    assert run(["rx", tmp_path / "missing.wav", tmp_path / "o"], check=False) == 1
    with pytest.raises(ValueError, match="channel"):
        sf.write(str(tmp_path / "six.wav"), np.zeros((100, 6)), 8000)
        read_audio(tmp_path / "six.wav")


def test_bad_arguments_exit_1(tmp_path, capsys):
    assert run(["tx", tmp_path / "nope.png", tmp_path / "o.wav", "--call", "ZL4DOG"], check=False) == 1
    assert run(["tx", tmp_path / "nope.png", tmp_path / "o.wav"], check=False) == 1  # missing --call
    assert run(["frobnicate"], check=False) == 1
    src = tmp_path / "in.png"
    make_test_picture(src)
    assert run(["tx", src, tmp_path / "o.wav", "--call", "ZL4DOG", "--redundancy", "150"], check=False) == 1
    assert run(["tx", src, tmp_path / "o.xyz", "--call", "ZL4DOG"], check=False) == 1
    assert "Traceback" not in capsys.readouterr().err


def test_rx_exit_code_when_nothing_decoded(tmp_path):
    write_audio(tmp_path / "noise.wav", np.random.default_rng(0).normal(0, 0.1, 48000 * 5))
    assert run(["rx", tmp_path / "noise.wav", tmp_path / "o"], check=False) == 2
