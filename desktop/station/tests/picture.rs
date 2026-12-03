use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hfcore::picture::strips::{strip_header, StripAssembler};
use hfcore::picture::transfer::ImageHeader;
use hfstation::picture::{
    compress_webp, decode_webp, encode_strips, load_image, pad_to_strips, prepare_image,
    SizePreset, MAX_ORIGINAL,
};
use hfstation::store::{
    free_stem, picture_stem, render_strips, save_received_picture, save_strip_picture,
};
use image::{Rgb, RgbImage};
use serde_json::Value;

const PRESETS: [(&str, SizePreset); 4] = [
    ("SMALL", SizePreset::Small),
    ("QVGA", SizePreset::Qvga),
    ("VGA", SizePreset::Vga),
    ("ORIGINAL", SizePreset::Original),
];

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/picture")
}

fn expected() -> Value {
    serde_json::from_slice(&fs::read(golden().join("expected.json")).unwrap()).unwrap()
}

fn mean_rgb(img: &RgbImage) -> [f64; 3] {
    let mut sum = [0f64; 3];
    for p in img.pixels() {
        for c in 0..3 {
            sum[c] += p.0[c] as f64;
        }
    }
    let n = (img.width() * img.height()) as f64;
    [sum[0] / n, sum[1] / n, sum[2] / n]
}

fn vec3(v: &Value) -> [f64; 3] {
    let a = v.as_array().unwrap();
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap()]
}

fn assert_mean_close(got: [f64; 3], want: [f64; 3], tol: f64, what: &str) {
    for c in 0..3 {
        assert!((got[c] - want[c]).abs() <= tol, "{what}: channel {c} got {} want {}", got[c], want[c]);
    }
}

fn size_of(v: &Value) -> (u32, u32) {
    let a = v.as_array().unwrap();
    (a[0].as_u64().unwrap() as u32, a[1].as_u64().unwrap() as u32)
}

fn solid(w: u32, h: u32, c: [u8; 3]) -> RgbImage {
    RgbImage::from_pixel(w, h, Rgb(c))
}

fn pattern(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| Rgb([(x * 4 % 256) as u8, (y * 5 % 256) as u8, ((x + y) % 256) as u8]))
}

// ------------------------------------------------------------ load + prepare vs Python

#[test]
fn load_and_prepare_match_python() {
    let exp = expected();
    for (name, entry) in exp["images"].as_object().unwrap() {
        let path = golden().join(entry["file"].as_str().unwrap());
        let loaded = load_image(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((loaded.width(), loaded.height()), size_of(&entry["load_size"]), "{name} load size");
        assert_mean_close(mean_rgb(&loaded), vec3(&entry["load_mean"]), 2.0, &format!("{name} load"));
        for (pname, preset) in PRESETS {
            let want = &entry["presets"][pname];
            let out = prepare_image(&loaded, preset);
            assert_eq!((out.width(), out.height()), size_of(&want["size"]), "{name} {pname} size");
            assert_mean_close(mean_rgb(&out), vec3(&want["mean"]), 2.0, &format!("{name} {pname}"));
        }
    }
}

#[test]
fn webp_length_within_15_percent_of_python() {
    let exp = expected();
    for (name, entry) in exp["images"].as_object().unwrap() {
        let loaded = load_image(&golden().join(entry["file"].as_str().unwrap())).unwrap();
        for (pname, preset) in PRESETS {
            let prepared = prepare_image(&loaded, preset);
            for q in [30u8, 60, 90] {
                let want = entry["presets"][pname]["webp_len"][q.to_string()].as_f64().unwrap();
                let got = compress_webp(&prepared, q).len() as f64;
                assert!(
                    (got - want).abs() <= 0.15 * want,
                    "{name} {pname} q{q}: rust {got} bytes, python {want} bytes"
                );
            }
        }
    }
}

fn python() -> Option<String> {
    match std::env::var("HF_DSSTV_PY") {
        Ok(p) if !p.is_empty() => Some(p),
        _ => {
            println!("SKIP: HF_DSSTV_PY not set (Python comparison)");
            None
        }
    }
}

#[test]
fn every_rust_webp_decodes_in_python() {
    let Some(py) = python() else { return };
    let dir = tempfile::tempdir().unwrap();
    let exp = expected();
    let mut want = Vec::new();
    for (name, entry) in exp["images"].as_object().unwrap() {
        let loaded = load_image(&golden().join(entry["file"].as_str().unwrap())).unwrap();
        for (pname, preset) in PRESETS {
            let prepared = prepare_image(&loaded, preset);
            for q in [30u8, 90] {
                let file = format!("{name}_{pname}_{q}.webp");
                fs::write(dir.path().join(&file), compress_webp(&prepared, q)).unwrap();
                want.push(format!("{file} {} {}", prepared.width(), prepared.height()));
            }
        }
    }
    for (i, band) in encode_strips(&pattern(64, 50), 70, 16).iter().enumerate() {
        fs::write(dir.path().join(format!("band{i}.webp")), band).unwrap();
        want.push(format!("band{i}.webp 64 16"));
    }
    want.sort();
    let script = "import sys,glob,os\nfrom PIL import Image\nfor f in sorted(glob.glob(os.path.join(sys.argv[1],'*.webp'))):\n    im=Image.open(f); im.load()\n    print(os.path.basename(f), im.size[0], im.size[1])\n";
    let out = Command::new(py).args(["-I", "-c", script]).arg(dir.path()).output().unwrap();
    assert!(out.status.success(), "python failed: {}", String::from_utf8_lossy(&out.stderr));
    let mut got: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).collect();
    got.sort();
    assert_eq!(got, want);
}

// ------------------------------------------------------------ load_image details

fn write_rgba_png(path: &Path, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) {
    image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(f(x, y))).save(path).unwrap();
}

#[test]
fn rgba_all_zero_alpha_is_ignored_like_mmsstv_bmp() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("stock.png");
    write_rgba_png(&p, 8, 8, |_, _| [200, 0, 0, 0]);
    let img = load_image(&p).unwrap();
    assert_eq!(img.get_pixel(3, 3).0, [200, 0, 0]);
}

#[test]
fn rgba_with_real_alpha_is_composited_on_black() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.png");
    write_rgba_png(&p, 8, 8, |x, _| [200, 200, 200, if x < 4 { 255 } else { 0 }]);
    let img = load_image(&p).unwrap();
    assert_eq!(img.get_pixel(1, 1).0, [200, 200, 200]);
    assert_eq!(img.get_pixel(6, 1).0, [0, 0, 0]);
}

/// Top-down 32-bit BMP; `v4` writes a BITMAPV4HEADER with an explicit alpha mask (as MMSSTV).
fn bmp32(w: u32, h: u32, bgra: [u8; 4], v4: bool) -> Vec<u8> {
    let pix: Vec<u8> = (0..w * h).flat_map(|_| bgra).collect();
    let hdr_len: u32 = if v4 { 108 } else { 40 };
    let mut v = b"BM".to_vec();
    v.extend((14 + hdr_len + pix.len() as u32).to_le_bytes());
    v.extend([0u8; 4]);
    v.extend((14 + hdr_len).to_le_bytes());
    v.extend(hdr_len.to_le_bytes());
    v.extend(w.to_le_bytes());
    v.extend((-(h as i32)).to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(32u16.to_le_bytes());
    v.extend((if v4 { 3u32 } else { 0 }).to_le_bytes());
    v.extend((pix.len() as u32).to_le_bytes());
    v.extend([0x13, 0x0b, 0, 0, 0x13, 0x0b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    if v4 {
        for m in [0x00FF0000u32, 0x0000FF00, 0x000000FF, 0xFF000000, 0x73524742] {
            v.extend(m.to_le_bytes());
        }
        v.extend([0u8; 48]);
    }
    assert_eq!(v.len() as u32, 14 + hdr_len);
    v.extend(pix);
    v
}

#[test]
fn mmsstv_32bit_bmp_with_zero_alpha_is_opaque() {
    let d = tempfile::tempdir().unwrap();
    for (name, v4) in [("plain.bmp", false), ("v4.bmp", true)] {
        let p = d.path().join(name);
        fs::write(&p, bmp32(8, 6, [0, 0, 200, 0], v4)).unwrap(); // BGRA: red 200, alpha 0
        let img = load_image(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(img.dimensions(), (8, 6), "{name}");
        assert_eq!(img.get_pixel(3, 3).0, [200, 0, 0], "{name}");
    }
    // real alpha in a 32-bit BMP is composited on black
    let p = d.path().join("half.bmp");
    fs::write(&p, bmp32(4, 4, [0, 0, 200, 255], true)).unwrap();
    assert_eq!(load_image(&p).unwrap().get_pixel(1, 1).0, [200, 0, 0]);
}

#[test]
fn webp_files_load_like_python() {
    let d = tempfile::tempdir().unwrap();
    let rgb = d.path().join("a.webp");
    fs::write(&rgb, compress_webp(&solid(40, 30, [10, 200, 30]), 90)).unwrap();
    let img = load_image(&rgb).unwrap();
    assert_eq!(img.dimensions(), (40, 30));
    assert_mean_close(mean_rgb(&img), [10.0, 200.0, 30.0], 6.0, "webp rgb");
    // lossless RGBA with a transparent left half: composited on black
    let mut rgba = Vec::new();
    for _ in 0..30 {
        for x in 0..40 {
            rgba.extend([200u8, 100, 50, if x < 20 { 0 } else { 255 }]);
        }
    }
    let mem = webp::Encoder::from_rgba(&rgba, 40, 30).encode_lossless();
    let p = d.path().join("alpha.webp");
    fs::write(&p, &*mem).unwrap();
    let img = load_image(&p).unwrap();
    assert_eq!(img.get_pixel(30, 10).0, [200, 100, 50]);
    assert_eq!(img.get_pixel(5, 10).0, [0, 0, 0]);
    // not a decodable webp
    let bad = d.path().join("bad.webp");
    fs::write(&bad, b"RIFF\x04\x00\x00\x00WEBPjunk").unwrap();
    assert!(load_image(&bad).is_err());
}

#[test]
fn webp_exif_orientation_is_applied() {
    // fixture: 48x32, red 8x8 top-left, blue 8x8 bottom-right, EXIF orientation 6 (rotate 90 CW)
    let img = load_image(&golden().join("webp_exif6.webp")).unwrap();
    assert_eq!(img.dimensions(), (32, 48));
    assert_mean_close(img.get_pixel(30, 2).0.map(f64::from), [255.0, 0.0, 0.0], 3.0, "red now top-right");
    assert_mean_close(img.get_pixel(1, 45).0.map(f64::from), [0.0, 0.0, 255.0], 3.0, "blue now bottom-left");
    assert_mean_close(img.get_pixel(1, 2).0.map(f64::from), [128.0, 128.0, 128.0], 3.0, "gray top-left");
}

#[test]
fn animated_webp_gives_first_frame() {
    let img = load_image(&golden().join("anim.webp")).unwrap();
    assert_eq!(img.dimensions(), (40, 30));
    assert_mean_close(mean_rgb(&img), [0.0, 200.0, 0.0], 4.0, "frame 0 is green");
}

#[test]
fn animated_webp_with_corrupt_later_frame_terminates() {
    let good = fs::read(golden().join("anim.webp")).unwrap();
    let mut chunks = Vec::new(); // payload start of each lossless frame chunk
    let mut i = 0;
    while i + 8 <= good.len() {
        if &good[i..i + 4] == b"VP8L" {
            chunks.push(i + 8);
        }
        i += 1;
    }
    assert_eq!(chunks.len(), 2, "fixture has two lossless frames");
    let d = tempfile::tempdir().unwrap();
    let mut variants = Vec::new();
    let mut overwritten = good.clone();
    overwritten[chunks[1]..].fill(0xAA);
    variants.push(overwritten);
    let mut flipped = good.clone();
    for b in &mut flipped[chunks[1] + 1..chunks[1] + 12] {
        *b ^= 0xFF;
    }
    variants.push(flipped);
    variants.push(good[..chunks[1] + 6].to_vec());
    variants.push(good[..chunks[1] - 20].to_vec());
    let mut corrupt_first = good.clone();
    corrupt_first[chunks[0] + 1..chunks[0] + 12].fill(0xEE);
    variants.push(corrupt_first);
    for (n, v) in variants.iter().enumerate() {
        let p = d.path().join(format!("v{n}.webp"));
        fs::write(&p, v).unwrap();
        // Ok(frame 0) or Err, but it must return (no hang, no panic)
        if let Ok(img) = load_image(&p) {
            assert_eq!(img.dimensions(), (40, 30), "variant {n}");
        }
    }
}

#[test]
fn every_picker_format_loads() {
    // the Python picker offers *.bmp *.png *.jpg *.jpeg *.webp
    let d = tempfile::tempdir().unwrap();
    let jpg = fs::read(golden().join("photo_exif6.jpg")).unwrap();
    fs::write(d.path().join("x.jpeg"), &jpg).unwrap();
    assert_eq!(load_image(&d.path().join("x.jpeg")).unwrap().dimensions(), (480, 640));
    for f in ["bmp24.bmp", "gray.png", "big_gradient.jpg"] {
        assert!(load_image(&golden().join(f)).is_ok(), "{f}");
    }
}

#[test]
fn load_image_errors_not_panics() {
    let d = tempfile::tempdir().unwrap();
    assert!(load_image(&d.path().join("missing.png")).is_err());
    let junk = d.path().join("junk.jpg");
    fs::write(&junk, b"definitely not an image").unwrap();
    assert!(load_image(&junk).is_err());
    let trunc = d.path().join("trunc.jpg");
    let full = fs::read(golden().join("photo_exif6.jpg")).unwrap();
    fs::write(&trunc, &full[..full.len() / 3]).unwrap();
    let _ = load_image(&trunc); // Ok or Err, never a panic
}

// ------------------------------------------------------------ prepare_image rules

#[test]
fn original_keeps_mmsstv_size_and_limits_big() {
    assert_eq!(prepare_image(&solid(320, 256, [0, 0, 255]), SizePreset::Original).dimensions(), (320, 256));
    assert_eq!(MAX_ORIGINAL, (640, 496));
    let out = prepare_image(&solid(3000, 4000, [0, 255, 0]), SizePreset::Original);
    assert!(out.width() <= 640 && out.height() <= 496 && out.height() > out.width());
}

#[test]
fn preset_pads_not_crops() {
    let out = prepare_image(&solid(320, 256, [255, 0, 0]), SizePreset::Qvga);
    assert_eq!(out.dimensions(), (320, 240));
    assert_eq!(out.get_pixel(0, 120).0, [0, 0, 0]);
    assert_eq!(out.get_pixel(160, 120).0, [255, 0, 0]);
}

#[test]
fn presets_exact_size() {
    for (preset, size) in [(SizePreset::Small, (160, 120)), (SizePreset::Qvga, (320, 240)), (SizePreset::Vga, (640, 480))] {
        assert_eq!(prepare_image(&solid(100, 300, [255, 0, 0]), preset).dimensions(), size);
        assert_eq!(prepare_image(&solid(1, 1, [255, 0, 0]), preset).dimensions(), size);
    }
}

#[test]
fn compress_webp_quality_clamped_and_deterministic() {
    let img = pattern(64, 48);
    assert_eq!(compress_webp(&img, 60), compress_webp(&img, 60));
    assert_ne!(compress_webp(&img, 30), compress_webp(&img, 90));
    for q in [0u8, 101, 255] {
        let w = compress_webp(&img, q);
        assert_eq!(decode_webp(&w).unwrap().dimensions(), (64, 48));
    }
}

// ------------------------------------------------------------ strips (encode side)

#[test]
fn padding_and_band_count() {
    assert_eq!(pad_to_strips(&pattern(64, 250), 16).dimensions(), (64, 256));
    assert_eq!(pad_to_strips(&pattern(64, 240), 16).dimensions(), (64, 240));
    let padded = pad_to_strips(&pattern(64, 250), 16);
    assert_eq!(padded.get_pixel(5, 255).0, [0, 0, 0]);
    assert_eq!(padded.get_pixel(5, 10), pattern(64, 250).get_pixel(5, 10));
    assert_eq!(encode_strips(&pattern(320, 240), 60, 16).len(), 15);
    assert_eq!(encode_strips(&pattern(64, 250), 60, 16).len(), 16);
    assert_eq!(encode_strips(&pattern(64, 16), 60, 16).len(), 1);
}

#[test]
fn encode_strips_gives_one_band_per_16_rows() {
    for b in encode_strips(&pattern(320, 240), 60, 16) {
        assert_eq!(decode_webp(&b).unwrap().dimensions(), (320, 16));
    }
}

#[test]
fn strip_degenerate_inputs_do_not_panic() {
    assert!(encode_strips(&pattern(64, 48), 60, 0).is_empty());
    assert!(encode_strips(&RgbImage::new(0, 0), 60, 16).is_empty());
    assert_eq!(pad_to_strips(&pattern(8, 8), 0).dimensions(), (8, 8));
}

#[test]
fn encoded_bands_reassemble_close_to_original() {
    let img = pattern(64, 48);
    let bands = encode_strips(&img, 95, 16);
    let mut asm = StripAssembler::new();
    let mut status = None;
    for (i, b) in bands.iter().enumerate() {
        let h = strip_header("ZL1ABC", 40, i as u8, bands.len() as u8, 1, 64, b.len(), 16);
        status = asm.add(&h, b);
    }
    let status = status.unwrap();
    assert!(status.complete);
    let out = render_strips(&status, |i| asm.band("ZL1ABC", 40, i));
    assert_eq!(out.dimensions(), (64, 48));
    assert_mean_close(mean_rgb(&out), mean_rgb(&img), 3.0, "reassembled");
}

// ------------------------------------------------------------ store

fn sample_webp() -> Vec<u8> {
    fs::read(golden().join("sample.webp")).unwrap()
}

fn hdr(call: &str, to: &str, tid: u8, profile: u8, len: usize) -> ImageHeader {
    ImageHeader {
        from_call: call.into(),
        to_call: to.into(),
        transfer_id: tid,
        profile_id: profile,
        width: 32,
        height: 24,
        length: len as u32,
        strip_index: 0,
        strip_count: 0,
    }
}

fn read_json(p: &Path) -> serde_json::Map<String, Value> {
    serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap().as_object().unwrap().clone()
}

fn check_utc(meta: &mut serde_json::Map<String, Value>) {
    let s = meta.shift_remove("received_utc").expect("received_utc").as_str().unwrap().to_string();
    // 2026-12-03T01:02:03+00:00
    let b = s.as_bytes();
    assert_eq!(s.len(), 25, "{s}");
    assert!(s.ends_with("+00:00") && b[10] == b'T' && b[4] == b'-' && b[13] == b':', "{s}");
    assert!(s[..4].parse::<u32>().unwrap() >= 2025);
}

#[test]
fn sidecars_match_python() {
    let exp = expected();
    let webp = sample_webp();
    let junk = b"not a picture".to_vec();
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, ImageHeader, &[u8], Option<f64>, Option<f64>, Option<f64>)> = vec![
        ("full", hdr("ZL4DOG/P", "CQ", 17, 1, webp.len()), &webp, Some(12.5), Some(-3.0), Some(14_100_000.0)),
        ("no_freq", hdr("ZL4DOG/P", "CQ", 17, 1, webp.len()), &webp, None, None, None),
        ("unknown_profile", hdr("A/B", "ZL1XYZ", 3, 99, webp.len()), &webp, Some(1.0), Some(0.0), None),
        ("undecodable", ImageHeader { width: 8, height: 8, ..hdr("ZL2BBB", "CQ", 3, 0, 13) }, &junk, Some(1.0), Some(0.0), None),
    ];
    for (name, header, data, snr, off, fq) in cases {
        let dir = tempfile::tempdir().unwrap();
        let rx = dir.path().join("rx");
        let (png, ok) = save_received_picture(&rx, &header, data, snr, off, fq).unwrap();
        let want = &exp["sidecar"][name];
        assert_eq!(ok, want["decoded"].as_bool().unwrap(), "{name} decoded");
        let stem = want["stem"].as_str().unwrap();
        assert_eq!(png, rx.join(format!("{stem}.png")), "{name}");
        assert_eq!(png.exists(), ok, "{name} png exists");
        assert_eq!(fs::read(rx.join(format!("{stem}.webp"))).unwrap(), data, "{name} raw bytes");
        let mut meta = read_json(&rx.join(format!("{stem}.json")));
        check_utc(&mut meta);
        let want_meta = want["meta"].as_object().unwrap();
        assert_eq!(meta.keys().collect::<Vec<_>>(), want_meta.keys().collect::<Vec<_>>(), "{name} key order");
        assert_eq!(&meta, want_meta, "{name}");
    }
}

#[test]
fn saved_png_has_picture_size() {
    let dir = tempfile::tempdir().unwrap();
    let webp = sample_webp();
    let (png, ok) = save_received_picture(dir.path(), &hdr("ZL4DOG", "CQ", 1, 1, webp.len()), &webp, None, None, None).unwrap();
    assert!(ok);
    assert_eq!(image::open(&png).unwrap().to_rgb8().dimensions(), (32, 24));
}

#[test]
fn same_call_and_id_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let a = sample_webp();
    let b = compress_webp(&solid(32, 24, [250, 0, 0]), 60);
    let h = |w: &[u8]| hdr("ZL4DOG/P", "CQ", 17, 1, w.len());
    let (p1, ok1) = save_received_picture(dir.path(), &h(&a), &a, None, None, None).unwrap();
    let (p2, ok2) = save_received_picture(dir.path(), &h(&b), &b, None, None, None).unwrap();
    let (p3, _) = save_received_picture(dir.path(), &h(&b), &b, None, None, None).unwrap();
    assert!(ok1 && ok2);
    let names: Vec<_> = [&p1, &p2, &p3].iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["ZL4DOG-P_17.png", "ZL4DOG-P_17_2.png", "ZL4DOG-P_17_3.png"]);
    assert_eq!(fs::read(dir.path().join("ZL4DOG-P_17.webp")).unwrap(), a);
    assert_eq!(fs::read(dir.path().join("ZL4DOG-P_17_2.webp")).unwrap(), b);
    assert_eq!(read_json(&dir.path().join("ZL4DOG-P_17_2.json"))["png"], "ZL4DOG-P_17_2.png");
}

#[test]
fn stem_helpers() {
    assert_eq!(picture_stem("A/B", 5), "A-B_5");
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("X_1.json"), "{}").unwrap();
    assert_eq!(free_stem(dir.path(), "X_1"), "X_1_2");
    assert_eq!(free_stem(dir.path(), "Y_1"), "Y_1");
    fs::write(dir.path().join("Y_1.png"), "").unwrap();
    fs::write(dir.path().join("Y_1_2.webp"), "").unwrap();
    assert_eq!(free_stem(dir.path(), "Y_1"), "Y_1_3");
}

#[test]
fn hostile_received_data_never_panics() {
    let dir = tempfile::tempdir().unwrap();
    let rx = dir.path().join("rx");
    let webp = sample_webp();
    // callsigns that would escape the directory or are not valid names: an error, no file outside
    for call in ["..\\evil", "C:\\x", "a\\b", "x\0y"] {
        let r = save_received_picture(&rx, &hdr(call, "CQ", 1, 1, 0), &webp, None, None, None);
        assert!(r.is_err(), "{call:?}");
    }
    assert!(fs::read_dir(dir.path()).unwrap().all(|e| e.unwrap().file_name() == "rx"));
    // empty and odd but harmless callsigns work
    for (i, call) in ["", "..", "A B", "\u{e9}"].iter().enumerate() {
        let (_, ok) = save_received_picture(&rx, &hdr(call, "CQ", i as u8, 1, 0), &webp, None, None, None)
            .unwrap_or_else(|e| panic!("{call:?} should save: {e}"));
        assert!(ok, "{call:?}");
    }
    // junk and truncated / corrupted WebP bytes
    let mut cases: Vec<Vec<u8>> = vec![vec![], vec![0; 3], b"RIFF".to_vec(), b"RIFF\xff\xff\xff\xffWEBPVP8 ".to_vec()];
    for n in 1..webp.len() {
        cases.push(webp[..n].to_vec());
    }
    for i in 0..webp.len() {
        let mut c = webp.clone();
        c[i] ^= 0xFF;
        cases.push(c);
    }
    for c in &cases {
        let _ = decode_webp(c);
    }
    for (i, c) in cases.iter().take(40).enumerate() {
        let (_, _) = save_received_picture(&rx, &hdr("ZL1ABC", "CQ", i as u8, 1, c.len()), c, None, None, None).unwrap();
    }
    // a 16383 x 16383 lossless header claim must be refused, not allocated
    let mut huge = b"RIFF\x1a\x00\x00\x00WEBPVP8L\x0d\x00\x00\x00\x2f".to_vec();
    huge.extend_from_slice(&[0xff, 0xff, 0xff, 0x0f, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert!(decode_webp(&huge).is_none());
}

// ------------------------------------------------------------ strip store

fn strip_bands() -> Vec<Vec<u8>> {
    (0..3).map(|i| fs::read(golden().join(format!("strip_band{i}.webp"))).unwrap()).collect()
}

fn two_band_status(bands: &[Vec<u8>]) -> (StripAssembler, hfcore::picture::strips::StripStatus) {
    let mut asm = StripAssembler::new();
    let mut st = None;
    for i in [0usize, 2] {
        let h = strip_header("ZL1ABC", 40, i as u8, 3, 1, 64, bands[i].len(), 16);
        st = asm.add(&h, &bands[i]);
    }
    (asm, st.unwrap())
}

#[test]
fn render_partial_strips_leaves_missing_black() {
    let exp = expected();
    let bands = strip_bands();
    let (asm, st) = two_band_status(&bands);
    let out = render_strips(&st, |i| asm.band("ZL1ABC", 40, i));
    assert_eq!(out.dimensions(), (64, 48));
    let want = &exp["strips"]["band_means"];
    for (n, y) in [0u32, 16, 32].iter().enumerate() {
        let band = image::imageops::crop_imm(&out, 0, *y, 64, 16).to_image();
        assert_mean_close(mean_rgb(&band), vec3(&want[n]), 1.5, &format!("band {n}"));
    }
    assert!(image::imageops::crop_imm(&out, 0, 16, 64, 16).to_image().pixels().all(|p| p.0 == [0, 0, 0]));
}

#[test]
fn render_skips_undecodable_and_oversized_bands() {
    let bands = strip_bands();
    let (_, st) = two_band_status(&bands);
    let out = render_strips(&st, |i| if i == 0 { Some(&b"garbage"[..]) } else { Some(&bands[2][..]) });
    assert_eq!(out.dimensions(), (64, 48));
    assert!(image::imageops::crop_imm(&out, 0, 0, 64, 16).to_image().pixels().all(|p| p.0 == [0, 0, 0]));
    // a band wider/taller than the picture is clipped, not a panic
    let big = compress_webp(&solid(200, 100, [255, 255, 255]), 80);
    let out = render_strips(&st, |_| Some(&big[..]));
    assert_eq!(out.dimensions(), (64, 48));
}

#[test]
fn save_strip_picture_matches_python() {
    let exp = expected();
    let bands = strip_bands();
    let (asm, st) = two_band_status(&bands);
    let dir = tempfile::tempdir().unwrap();
    let rx = dir.path().join("rx");
    let png = save_strip_picture(&rx, &st, "ZL1ABC_40", 2, &bands[2], |i| asm.band("ZL1ABC", 40, i), Some(9.5), Some(1.5), Some(7_100_000.0)).unwrap();
    assert_eq!(png, rx.join("ZL1ABC_40.png"));
    assert_eq!(fs::read(rx.join("ZL1ABC_40_s02.webp")).unwrap(), bands[2]);
    assert_eq!(image::open(&png).unwrap().to_rgb8().dimensions(), (64, 48));
    let mut meta = read_json(&rx.join("ZL1ABC_40.json"));
    check_utc(&mut meta);
    let want = exp["strips"]["meta"].as_object().unwrap();
    assert_eq!(meta.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>());
    assert_eq!(&meta, want);
}

#[test]
fn save_strip_picture_rejects_bad_stem_and_size() {
    let bands = strip_bands();
    let (asm, st) = two_band_status(&bands);
    let dir = tempfile::tempdir().unwrap();
    let get = |i| asm.band("ZL1ABC", 40, i);
    for bad in ["..\\x", "../x", "a/b", "..", ".", "", "../..", "C:x"] {
        assert!(save_strip_picture(dir.path(), &st, bad, 0, &bands[0], get, None, None, None).is_err(), "{bad:?}");
    }
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    let mut huge = st.clone();
    huge.width = 65535;
    huge.rows = 65535;
    huge.count = 255;
    assert!(save_strip_picture(dir.path(), &huge, "ok", 0, &bands[0], get, None, None, None).is_err());
    let r = render_strips(&huge, |_| None);
    assert_eq!(r.dimensions(), (1, 1));
}
