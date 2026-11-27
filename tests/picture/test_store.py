import json

from PIL import Image

from hf_dsstv.picture.compress import compress_webp
from hf_dsstv.picture.store import free_stem, picture_stem, save_png, save_received_picture
from hf_dsstv.picture.transfer import ImageHeader


def _webp():
    return compress_webp(Image.new("RGB", (32, 24), (10, 200, 30)), 60)


def _header(webp, call="ZL4DOG/P", tid=17):
    return ImageHeader(call, "CQ", tid, 1, 32, 24, len(webp))


def test_save_writes_webp_png_and_sidecar(tmp_path):
    webp = _webp()
    png, ok = save_received_picture(tmp_path / "rx", _header(webp), webp,
                                    mean_snr_db=12.5, freq_offset_hz=-3.0, freq_hz=14_100_000)
    assert ok
    assert png == tmp_path / "rx" / "ZL4DOG-P_17.png"
    assert png.exists()
    assert (tmp_path / "rx" / "ZL4DOG-P_17.webp").read_bytes() == webp
    meta = json.loads((tmp_path / "rx" / "ZL4DOG-P_17.json").read_text())
    assert meta["from_call"] == "ZL4DOG/P"
    assert meta["to_call"] == "CQ"
    assert meta["transfer_id"] == 17
    assert meta["profile"] == "STANDARD"
    assert (meta["width"], meta["height"], meta["bytes"]) == (32, 24, len(webp))
    assert meta["mean_snr_db"] == 12.5 and meta["freq_offset_hz"] == -3.0
    assert meta["freq_hz"] == 14_100_000.0
    assert meta["png"] == "ZL4DOG-P_17.png"
    assert "received_utc" in meta


def test_freq_hz_only_when_known(tmp_path):
    webp = _webp()
    save_received_picture(tmp_path, _header(webp), webp, mean_snr_db=None, freq_offset_hz=None)
    meta = json.loads((tmp_path / "ZL4DOG-P_17.json").read_text())
    assert "freq_hz" not in meta
    assert meta["mean_snr_db"] is None and meta["freq_offset_hz"] is None


def test_undecodable_picture_keeps_raw_bytes(tmp_path):
    junk = b"not a picture"
    png, ok = save_received_picture(tmp_path, _header(junk, "ZL2BBB", 3), junk,
                                    mean_snr_db=1.0, freq_offset_hz=0.0)
    assert not ok and not png.exists()
    assert (tmp_path / "ZL2BBB_3.webp").read_bytes() == junk
    assert json.loads((tmp_path / "ZL2BBB_3.json").read_text())["png"] is None


def test_helpers(tmp_path):
    assert picture_stem("A/B", 5) == "A-B_5"
    assert save_png(_webp(), tmp_path / "x.png")
    assert Image.open(tmp_path / "x.png").size == (32, 24)
    assert not save_png(b"\x00" * 10, tmp_path / "y.png")


def test_same_call_and_id_never_overwrites(tmp_path):
    a, b = _webp(), compress_webp(Image.new("RGB", (32, 24), (250, 0, 0)), 60)
    p1, ok1 = save_received_picture(tmp_path, _header(a), a, mean_snr_db=None, freq_offset_hz=None)
    p2, ok2 = save_received_picture(tmp_path, _header(b), b, mean_snr_db=None, freq_offset_hz=None)
    p3, _ = save_received_picture(tmp_path, _header(b), b, mean_snr_db=None, freq_offset_hz=None)
    assert ok1 and ok2
    assert [p.name for p in (p1, p2, p3)] == ["ZL4DOG-P_17.png", "ZL4DOG-P_17_2.png",
                                               "ZL4DOG-P_17_3.png"]
    assert (tmp_path / "ZL4DOG-P_17.webp").read_bytes() == a
    assert (tmp_path / "ZL4DOG-P_17_2.webp").read_bytes() == b
    assert json.loads((tmp_path / "ZL4DOG-P_17_2.json").read_text())["png"] == "ZL4DOG-P_17_2.png"


def test_free_stem_counts_any_existing_part(tmp_path):
    (tmp_path / "X_1.json").write_text("{}")
    assert free_stem(tmp_path, "X_1") == "X_1_2"
    assert free_stem(tmp_path, "Y_1") == "Y_1"