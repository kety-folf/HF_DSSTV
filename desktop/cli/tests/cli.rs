//! `hf_dsstv_tool`: translation of `tests/tools/test_cli_e2e.py` and the non-hardware parts of
//! `tests/tools/test_live_cli.py`, plus the cross-decode checks against `python -m hf_dsstv.tools`.
//!
//! Nothing here opens a sound card or a rig: the binary is only run for the offline commands,
//! `config`, and the argument / config / device-spec error paths of `listen` and `send` (they stop
//! before anything is opened). The live loop itself runs in-process (`live_loop` below) on
//! `MemoryAudio`, a fake rig and a manual clock.
//!
//! Tests that need Python read the interpreter path from `HF_DSSTV_PY` and skip (with a printed
//! reason) when it is unset.
use std::path::{Path, PathBuf};
use std::process::Command;

use hfstation::picture::{compress_webp, load_image, prepare_image, SizePreset};
use image::{Rgb, RgbImage};

const BIN: &str = env!("CARGO_BIN_EXE_hf_dsstv_tool");

struct Out {
    code: i32,
    out: String,
    err: String,
}

/// Run the tool; `cfg` is the config file it sees (`HF_DSSTV_CONFIG`).
fn run_with(cfg: &Path, args: &[&dyn AsRef<std::ffi::OsStr>]) -> Out {
    let o = Command::new(BIN)
        .env("HF_DSSTV_CONFIG", cfg)
        .args(args.iter().map(|a| a.as_ref()))
        .output()
        .expect("cannot start hf_dsstv_tool");
    Out {
        code: o.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn no_cfg(dir: &Path) -> PathBuf {
    dir.join("none").join("config.json")
}

fn tool(dir: &Path, args: &[&dyn AsRef<std::ffi::OsStr>]) -> Out {
    run_with(&no_cfg(dir), args)
}

fn ok(o: Out) -> Out {
    assert_eq!(o.code, 0, "exit {}: {}{}", o.code, o.out, o.err);
    o
}

/// The 320x240 test picture of the Python tests.
fn make_test_picture(path: &Path) {
    let (w, h) = (320u32, 240u32);
    let mut img = RgbImage::new(w, h);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let (xx, yy) = (x as f64 * 255.0 / (w - 1) as f64, y as f64 * 255.0 / (h - 1) as f64);
        *p = Rgb([xx as u8, yy as u8, (255.0 - (xx + yy) / 2.0) as u8]);
    }
    img.save(path).unwrap();
}

fn expected_webp(src: &Path, quality: u8) -> Vec<u8> {
    compress_webp(&prepare_image(&load_image(src).unwrap(), SizePreset::Small), quality)
}

/// tx of the test picture (SMALL, 40 % redundancy) into `d/tx.wav`; returns the picture.
fn tx_small(d: &Path) -> PathBuf {
    let src = d.join("in.png");
    make_test_picture(&src);
    ok(tool(d, &[&"tx", &src, &d.join("tx.wav"), &"--call", &"ZL4DOG", &"--preset", &"SMALL", &"--redundancy", &"40"]));
    src
}

fn read_wav(path: &Path) -> (hound::WavSpec, Vec<f64>) {
    let mut r = hound::WavReader::open(path).unwrap();
    let spec = r.spec();
    let scale = 2f64.powi(spec.bits_per_sample as i32 - 1);
    (spec, r.samples::<i32>().map(|s| s.unwrap() as f64 / scale).collect())
}

fn write_wav(path: &Path, channels: &[Vec<f64>], rate: u32) {
    let spec = hound::WavSpec {
        channels: channels.len() as u16,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..channels[0].len() {
        for c in channels {
            w.write_sample((c[i].clamp(-1.0, 1.0) * 32767.0).round() as i16).unwrap();
        }
    }
    w.finalize().unwrap();
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn resampled(x: &[f64], src: u32, dst: u32) -> Vec<f64> {
    let g = gcd(src, dst);
    hfcore::audio::resample::resample_poly(x, dst / g, src / g)
}

/// The one `ZL4DOG_*.webp` in `out`, checked against the picture; and its PNG exists.
fn assert_decoded(d: &Path, src: &Path, audio: &Path) {
    let out = d.join("out");
    ok(tool(d, &[&"rx", &audio, &out]));
    let got = webps(&out, "ZL4DOG_");
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(std::fs::read(&got[0]).unwrap(), expected_webp(src, 60));
    assert!(got[0].with_extension("png").exists());
}

fn webps(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| x == "webp")
                        && p.file_name().unwrap().to_string_lossy().starts_with(prefix)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

// ---------------------------------------------------------------- test_cli_e2e.py
#[test]
fn e2e_moderate_channel() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = tx_small(d);
    ok(tool(d, &[&"sim", &d.join("tx.wav"), &d.join("ch.wav"), &"--snr", &"15", &"--channel", &"moderate", &"--offset", &"20", &"--ppm", &"50"]));
    ok(tool(d, &[&"rx", &d.join("ch.wav"), &d.join("out")]));
    let got = webps(&d.join("out"), "ZL4DOG_");
    assert_eq!(got.len(), 1);
    let bytes = std::fs::read(&got[0]).unwrap();
    assert_eq!(bytes, expected_webp(&src, 60));
    let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(got[0].with_extension("json")).unwrap()).unwrap();
    assert_eq!(meta["from_call"], "ZL4DOG");
    assert_eq!(meta["to_call"], "CQ");
    assert_eq!(meta["profile"], "STANDARD");
    assert_eq!((meta["width"].as_u64(), meta["height"].as_u64()), (Some(160), Some(120)));
    assert_eq!(meta["bytes"].as_u64(), Some(bytes.len() as u64));
    let stem = got[0].file_stem().unwrap().to_string_lossy().into_owned();
    assert_eq!(meta["transfer_id"].as_u64(), stem.split('_').nth(1).and_then(|n| n.parse().ok()));
    assert!(meta["mean_snr_db"].is_f64() && meta["freq_offset_hz"].is_f64());
    assert!(!meta["received_utc"].as_str().unwrap_or("").is_empty());
    // the PNG is the decoded picture
    assert_eq!(image::open(got[0].with_extension("png")).unwrap().to_rgb8().dimensions(), (160, 120));
}

#[test]
fn tx_audio_format_and_silence() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    tx_small(d);
    let (spec, x) = read_wav(&d.join("tx.wav"));
    assert_eq!((spec.sample_rate, spec.channels, spec.bits_per_sample), (48000, 1, 16));
    let n = (0.5 * 48000.0) as usize;
    let peak = |s: &[f64]| s.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    assert!(peak(&x[..n - 200]) < 1e-3 && peak(&x[x.len() - (n - 200)..]) < 1e-3);
    assert!(peak(&x) > 0.5);
    let o = ok(tool(d, &[&"tx", &d.join("in.png"), &d.join("tx2.wav"), &"--call", &"ZL4DOG", &"--preset", &"SMALL"]));
    assert!(o.out.contains("airtime") && o.out.contains("k=") && o.out.contains("frames"), "{}", o.out);
    assert!(o.out.starts_with("picture 160x120, "), "{}", o.out);
}

#[test]
fn rx_accepts_44k1_stereo() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = tx_small(d);
    let (spec, x) = read_wav(&d.join("tx.wav"));
    let y = resampled(&x, spec.sample_rate, 44100);
    let quiet: Vec<f64> = y.iter().map(|v| v * 0.8).collect();
    write_wav(&d.join("st.wav"), &[y, quiet], 44100);
    let s = hound::WavReader::open(d.join("st.wav")).unwrap().spec();
    assert_eq!((s.sample_rate, s.channels), (44100, 2));
    assert_decoded(d, &src, &d.join("st.wav"));
}

#[test]
fn export_import_formats_and_rates() {
    // (extension, rate): Python's matrix of test_export_import_formats_and_rates
    for (ext, rate) in [("flac", 48000u32), ("wav", 8000), ("wav", 11025), ("wav", 22050)] {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        let src = tx_small(d);
        let (spec, x) = read_wav(&d.join("tx.wav"));
        let rec = d.join(format!("rec.{ext}"));
        let y = if rate != spec.sample_rate { resampled(&x, spec.sample_rate, rate) } else { x };
        let y32: Vec<f32> = y.iter().map(|&v| v as f32).collect();
        hfstation::audiofile::write_audio(&rec, &y32, rate).unwrap();
        let (got, got_rate) = hfstation::audiofile::read_audio(&rec).unwrap();
        assert_eq!((got_rate, got.len()), (rate, y.len()));
        assert_decoded(d, &src, &rec);
    }
}

#[test]
fn tx_writes_flac_when_asked() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    ok(tool(d, &[&"tx", &src, &d.join("tx.flac"), &"--call", &"ZL4DOG", &"--preset", &"SMALL"]));
    assert_eq!(hfstation::audiofile::read_audio(&d.join("tx.flac")).unwrap().1, 48000);
    ok(tool(d, &[&"sim", &d.join("tx.flac"), &d.join("ch.flac"), &"--snr", &"30"]));
    assert_decoded(d, &src, &d.join("tx.flac"));
}
#[test]
fn no_thumbnail_sent_or_written() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = tx_small(d);
    let o = ok(tool(d, &[&"rx", &d.join("tx.wav"), &d.join("out")]));
    let thumbs: Vec<_> = std::fs::read_dir(d.join("out")).unwrap().filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with("_thumb.png")).collect();
    assert!(thumbs.is_empty());
    assert!(!o.out.contains("thumbnail"));
    let got = webps(&d.join("out"), "ZL4DOG_");
    assert_eq!(got.len(), 1);
    assert_eq!(std::fs::read(&got[0]).unwrap(), expected_webp(&src, 60));
}

fn one_error_line(o: &Out) {
    assert!(o.err.starts_with("error:"), "{}", o.err);
    assert!(!o.err.contains("panicked"), "{}", o.err);
    assert_eq!(o.err.trim().lines().count(), 1, "{}", o.err);
}

#[test]
fn import_rejects_unsupported() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    std::fs::write(d.join("x.mp3"), b"ID3fake").unwrap();
    let o = tool(d, &[&"rx", &d.join("x.mp3"), &d.join("o")]);
    assert_eq!(o.code, 1);
    one_error_line(&o);
}

#[test]
fn import_rejects_bad_rate_corrupt_missing_and_channels() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    write_wav(&d.join("hi.wav"), &[vec![0.0; 1000]], 96000);
    assert_eq!(tool(d, &[&"rx", &d.join("hi.wav"), &d.join("o")]).code, 1);
    std::fs::write(d.join("bad.wav"), b"not a wav file at all").unwrap();
    assert_eq!(tool(d, &[&"rx", &d.join("bad.wav"), &d.join("o")]).code, 1);
    let o = tool(d, &[&"rx", &d.join("missing.wav"), &d.join("o")]);
    assert_eq!(o.code, 1);
    one_error_line(&o);
    write_wav(&d.join("six.wav"), &vec![vec![0.0; 100]; 6], 8000);
    let o = tool(d, &[&"rx", &d.join("six.wav"), &d.join("o")]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("channel"), "{}", o.err);
}

#[test]
fn bad_arguments_exit_1() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let (nope, o_wav) = (d.join("nope.png"), d.join("o.wav"));
    assert_eq!(tool(d, &[&"tx", &nope, &o_wav, &"--call", &"ZL4DOG"]).code, 1);
    let o = tool(d, &[&"tx", &nope, &o_wav]); // missing --call
    assert_eq!(o.code, 1);
    one_error_line(&o);
    assert_eq!(tool(d, &[&"frobnicate"]).code, 1);
    assert_eq!(tool(d, &[]).code, 1); // no command
    let src = d.join("in.png");
    make_test_picture(&src);
    assert_eq!(tool(d, &[&"tx", &src, &o_wav, &"--call", &"ZL4DOG", &"--redundancy", &"150"]).code, 1);
    assert_eq!(tool(d, &[&"tx", &src, &d.join("o.xyz"), &"--call", &"ZL4DOG"]).code, 1);
    assert_eq!(tool(d, &[&"tx", &src, &o_wav, &"--call", &"not a call!"]).code, 1);
    assert_eq!(tool(d, &[&"tx", &src, &o_wav, &"--call", &"ZL4DOG", &"--strips", &"300"]).code, 1);
    assert_eq!(tool(d, &[&"tx", &src, &o_wav, &"--call", &"ZL4DOG", &"--profile", &"TURBO"]).code, 1);
    assert_eq!(tool(d, &[&"sim", &o_wav, &d.join("p.wav")]).code, 1); // missing --snr
    assert!(!tool(d, &[&"frobnicate"]).err.contains("panicked"));
    // help is not an error
    assert_eq!(tool(d, &[&"--help"]).code, 0);
    assert_eq!(tool(d, &[&"tx", &"--help"]).code, 0);
}

#[test]
fn rx_exit_code_when_nothing_decoded() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let mut s = 0x1234_5678u32;
    let mut u = move || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s as f64 / u32::MAX as f64
    };
    let noise: Vec<f64> = (0..48000 * 5).map(|_| ((0..12).map(|_| u()).sum::<f64>() - 6.0) * 0.1).collect();
    write_wav(&d.join("noise.wav"), &[noise], 48000);
    let o = tool(d, &[&"rx", &d.join("noise.wav"), &d.join("o")]);
    assert_eq!(o.code, 2, "{}{}", o.out, o.err);
    assert!(o.out.contains("0 picture(s) complete"), "{}", o.out);
}

/// Whole-picture broadcast audio (STANDARD, 40 % repair) for `webp` as 8 kHz frames.
fn broadcast_audio(webp: &[u8], call: &str, tid: u8) -> Vec<f64> {
    use hfcore::modem::frames::build_frame;
    use hfcore::modem::params::{profile_by_name, DEFAULT_CENTER_HZ};
    use hfcore::picture::transfer::{plan_broadcast, ImageHeader};
    let prof = profile_by_name("STANDARD").unwrap();
    let h = ImageHeader {
        from_call: call.into(),
        to_call: "CQ".into(),
        transfer_id: tid,
        profile_id: prof.id,
        width: 160,
        height: 120,
        length: webp.len() as u32,
        strip_index: 0,
        strip_count: 0,
    };
    plan_broadcast(webp, &h, 0.4)
        .unwrap()
        .iter()
        .flat_map(|(fc, pk)| build_frame(prof, *fc, pk, DEFAULT_CENTER_HZ).unwrap())
        .collect()
}

#[test]
fn rx_survives_undecodable_picture() {
    // a corrupt picture from one call must not stop decoding of the rest
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    let good = expected_webp(&src, 60);
    let mut s = 5u32;
    let junk: Vec<u8> = (0..400).map(|_| {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        (s >> 24) as u8
    }).collect();
    let mut audio = vec![0.0; 4000];
    audio.extend(broadcast_audio(&junk, "VK2ABC", 7));
    audio.extend(broadcast_audio(&good, "ZL4DOG", 9));
    audio.extend(vec![0.0; 4000]);
    let peak = audio.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    audio.iter_mut().for_each(|v| *v *= 0.9 / peak);
    write_wav(&d.join("mix.wav"), &[audio], 8000);
    let out = d.join("out");
    let o = tool(d, &[&"rx", &d.join("mix.wav"), &out]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert!(out.join("ZL4DOG_9.png").exists());
    assert_eq!(std::fs::read(out.join("ZL4DOG_9.webp")).unwrap(), good);
    assert_eq!(std::fs::read(out.join("VK2ABC_7.webp")).unwrap(), junk);
    let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("VK2ABC_7.json")).unwrap()).unwrap();
    assert!(meta["png"].is_null());
    assert!(!out.join("VK2ABC_7.png").exists());
    assert!(o.err.contains("warning:") && !o.err.contains("panicked"), "{}", o.err);
}

#[test]
fn unexpected_errors_are_one_line() {
    // Python monkeypatches cmd_sim to raise; here a real failing input stands in: an empty
    // recording makes the simulator refuse, and the tool reports one line (no panic, no usage).
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    write_wav(&d.join("empty.wav"), &[vec![]], 8000);
    let o = tool(d, &[&"sim", &d.join("empty.wav"), &d.join("b.wav"), &"--snr", &"10"]);
    assert_eq!(o.code, 1);
    one_error_line(&o);
}

#[test]
fn strips_tx_rx_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    let o = ok(tool(d, &[&"tx", &src, &d.join("s.wav"), &"--call", &"ZL4DOG", &"--preset", &"SMALL", &"--strips", &"16"]));
    assert!(o.out.starts_with("picture 160x128 as 8 strips of 16 rows, "), "{}", o.out);
    let o = ok(tool(d, &[&"rx", &d.join("s.wav"), &d.join("out")]));
    assert!(o.out.contains("picture complete: ") && o.out.contains("all 8 strips"), "{}", o.out);
    let bands: Vec<_> = std::fs::read_dir(d.join("out")).unwrap().filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".webp") && n.contains("_s")
        })
        .collect();
    assert_eq!(bands.len(), 8);
}

#[test]
fn sim_and_loopback_output_lines() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    tx_small(d);
    let o = ok(tool(d, &[&"sim", &d.join("tx.wav"), &d.join("ch.wav"), &"--snr", &"20"]));
    assert!(o.out.starts_with(&format!("wrote {} (", d.join("ch.wav").display())), "{}", o.out);
    assert!(o.out.trim_end().ends_with("s, awgn, 20 dB)"), "{}", o.out);
    let o = ok(tool(d, &[&"loopback", &d.join("in.png"), &"--mode", &"broadcast", &"--preset", &"SMALL", &"--snr", &"40", &"--channel", &"awgn", &"--save-dir", &d.join("overs")]));
    assert!(o.out.contains("success True, airtime "), "{}", o.out);
    assert!(o.out.contains(", profile STANDARD"), "{}", o.out);
    assert!(std::fs::read_dir(d.join("overs")).unwrap().any(|e| {
        e.unwrap().file_name().to_string_lossy().starts_with("over_00_ZL1AAA")
    }));
}

#[test]
fn loopback_bad_input_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    assert_eq!(tool(d, &[&"loopback", &d.join("nope.png")]).code, 1);
    let src = d.join("in.png");
    make_test_picture(&src);
    assert_eq!(tool(d, &[&"loopback", &src, &"--callee", &"not a call!"]).code, 1);
}

/// Python test_cli_loopback: the connected default runs the whole handshake and prints the summary.
#[test]
fn test_cli_loopback() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    let o = tool(d, &[&"loopback", &src, &"--preset", &"SMALL", &"--save-dir", &d.join("o")]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("TX connect") && o.out.contains("sender DONE"), "{}", o.out);
    let last = o.out.trim().lines().last().unwrap_or("");
    assert!(last.starts_with("success True") && last.contains("airtime") && last.contains("elapsed"), "{last}");
    assert!(last.contains("overs saved"), "{last}");
    assert!(std::fs::read_dir(d.join("o")).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("over_")));
}

/// Python test_cli_loopback_failure_exit_code: a callee that never answers exits 2 with "no answer".
#[test]
fn test_cli_loopback_failure_exit_code() {
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    let o = tool(d, &[&"loopback", &src, &"--preset", &"SMALL", &"--callee", &"ZL9ZZZ", &"--deaf-callee"]);
    assert_eq!(o.code, 2, "{}", o.err);
    assert!(o.out.contains("no answer"), "{}", o.out);
}

// ---------------------------------------------------------------- cross-decode with Python
fn python() -> Option<PathBuf> {
    match std::env::var_os("HF_DSSTV_PY") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            eprintln!("SKIPPED: HF_DSSTV_PY is not set (path of the Python interpreter of the reference app)");
            None
        }
    }
}

fn py_tools(py: &Path, args: &[&dyn AsRef<std::ffi::OsStr>]) -> (i32, String) {
    let o = Command::new(py)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
        .args(["-m", "hf_dsstv.tools"])
        .args(args.iter().map(|a| a.as_ref()))
        .output()
        .expect("cannot start the Python interpreter");
    (o.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn all_webps(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok())
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "webp"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap())).collect();
    v.sort();
    v
}

#[test]
fn rust_tx_decodes_in_python_rx() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    for (label, strips) in [("whole", "0"), ("strips", "16")] {
        let wav = d.join(format!("{label}.wav"));
        ok(tool(d, &[&"tx", &src, &wav, &"--call", &"ZL4DOG", &"--preset", &"SMALL", &"--strips", &strips]));
        let (pout, rout) = (d.join(format!("py_{label}")), d.join(format!("rs_{label}")));
        let (code, text) = py_tools(&py, &[&"rx", &wav, &pout]);
        assert_eq!(code, 0, "python rx failed: {text}");
        ok(tool(d, &[&"rx", &wav, &rout]));
        let (a, b) = (all_webps(&pout), all_webps(&rout));
        assert_eq!(a, b, "{label}: python rx and rust rx saved different files");
        assert_eq!(a.len(), if strips == "0" { 1 } else { 8 });
    }
}

#[test]
fn python_tx_decodes_in_rust_rx() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let d = d.path();
    let src = d.join("in.png");
    make_test_picture(&src);
    for (label, strips) in [("whole", "0"), ("strips", "16")] {
        let wav = d.join(format!("py_{label}.wav"));
        let (code, text) = py_tools(&py, &[&"tx", &src, &wav, &"--call", &"ZL4DOG", &"--preset", &"SMALL", &"--strips", &strips]);
        assert_eq!(code, 0, "python tx failed: {text}");
        let (pout, rout) = (d.join(format!("py_{label}_out")), d.join(format!("rs_{label}_out")));
        let (code, text) = py_tools(&py, &[&"rx", &wav, &pout]);
        assert_eq!(code, 0, "python rx failed: {text}");
        ok(tool(d, &[&"rx", &wav, &rout]));
        assert_eq!(all_webps(&pout), all_webps(&rout), "{label}");
    }
}

#[test]
fn config_file_is_shared_with_python() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("c").join("config.json");
    ok(run_with(&cfg, &[&"config", &"--set", &"callsign=zl4dog", &"--set", &"rig.backend=flrig", &"--set", &"rig.port=12345"]));
    let o = Command::new(&py)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
        .env("HF_DSSTV_CONFIG", &cfg)
        .args(["-m", "hf_dsstv.tools", "config", "--show"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{text}{}", String::from_utf8_lossy(&o.stderr));
    assert!(text.contains("callsign = ZL4DOG") && text.contains("rig.backend = flrig") && text.contains("rig.port = 12345"), "{text}");
    // and the other way round: Python's `config --show` and ours print the same lines
    let mine = ok(run_with(&cfg, &[&"config", &"--show"])).out;
    assert_eq!(mine.lines().skip(1).collect::<Vec<_>>(), text.lines().skip(1).collect::<Vec<_>>());
}

// ---------------------------------------------------------------- test_live_cli.py: config
fn cfg_path(d: &Path) -> PathBuf {
    d.join("cfg").join("config.json")
}

fn load_json(p: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn config_set_callsign_persists_uppercase() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    let o = ok(run_with(&cfg, &[&"config", &"--set", &"callsign=zl4dog"]));
    assert_eq!(load_json(&cfg)["callsign"], "ZL4DOG");
    assert!(o.out.contains(&cfg.display().to_string()), "{}", o.out);
    assert!(o.out.starts_with("saved "), "{}", o.out);
}

#[test]
fn config_set_several_types_and_show() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    ok(run_with(&cfg, &[&"config", &"--set", &"audio_in=USB Audio", &"--set", &"rig.backend=flrig", &"--set", &"rig.port=12345",
        &"--set", &"auto_accept=no", &"--set", &"tx_level=0.4", &"--set", &"segments_file=none"]));
    let j = load_json(&cfg);
    assert_eq!(j["audio_in"], "USB Audio");
    assert_eq!(j["rig"]["backend"], "flrig");
    assert_eq!(j["rig"]["port"], 12345);
    assert_eq!(j["auto_accept"], false);
    assert_eq!(j["tx_level"], 0.4);
    assert!(j["segments_file"].is_null());
    let o = ok(run_with(&cfg, &[&"config", &"--show"]));
    assert!(o.out.contains("rig.backend = flrig") && o.out.contains("audio_in = USB Audio"), "{}", o.out);
    assert!(o.out.contains("auto_accept = False") && o.out.contains("segments_file = none"), "{}", o.out);
    assert!(o.out.contains("rx_dir = (default: "), "{}", o.out);
    // plain `config` shows too
    assert!(ok(run_with(&cfg, &[&"config"])).out.starts_with("config file: "));
}

#[test]
fn config_show_without_a_file_names_the_defaults() {
    let d = tempfile::tempdir().unwrap();
    let o = ok(run_with(&cfg_path(d.path()), &[&"config", &"--show"]));
    assert!(o.out.contains("(not created yet: defaults)") && o.out.contains("tx_level = 0.5"), "{}", o.out);
    assert!(!cfg_path(d.path()).exists());
}

#[test]
fn config_set_keeps_other_values() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    let c = hfstation::config::StationConfig { callsign: "ZL1AAA".into(), cw_id: true, ..Default::default() };
    hfstation::config::save_config(&c, Some(&cfg)).unwrap();
    ok(run_with(&cfg, &[&"config", &"--set", &"tx_level=0.3"]));
    let j = load_json(&cfg);
    assert_eq!((j["callsign"].as_str(), j["cw_id"].as_bool(), j["tx_level"].as_f64()), (Some("ZL1AAA"), Some(true), Some(0.3)));
}

#[test]
fn config_bad_set_exits_1_and_writes_nothing() {
    for arg in ["nosuchkey=1", "tx_level=abc", "tx_level=2", "callsign=not a call!", "rig.backend=telepathy",
                "auto_accept=maybe", "default_profile=TURBO", "noequals"] {
        let d = tempfile::tempdir().unwrap();
        let cfg = cfg_path(d.path());
        let o = run_with(&cfg, &[&"config", &"--set", &arg]);
        assert_eq!(o.code, 1, "{arg}: {}{}", o.out, o.err);
        assert!(!cfg.exists(), "{arg}");
        assert!(o.err.starts_with("error:") && o.err.matches('\n').count() == 1, "{arg}: {}", o.err);
    }
}

/// PTT lead / tail: 0-5000 ms (`PTT_MS_RANGE`, the Settings form's range); a huge tail would
/// key the radio for days after every over.
#[test]
fn config_set_limits_ptt_lead_and_tail() {
    assert_eq!(hfstation::config::PTT_MS_RANGE, 0..=5000);
    for key in ["ptt_lead_ms", "ptt_tail_ms"] {
        for v in ["0", "5000"] {
            let d = tempfile::tempdir().unwrap();
            let cfg = cfg_path(d.path());
            ok(run_with(&cfg, &[&"config", &"--set", &format!("{key}={v}")]));
            assert_eq!(load_json(&cfg)[key].as_u64(), Some(v.parse().unwrap()), "{key}={v}");
        }
        for v in ["5001", "4000000000"] {
            let d = tempfile::tempdir().unwrap();
            let cfg = cfg_path(d.path());
            let o = run_with(&cfg, &[&"config", &"--set", &format!("{key}={v}")]);
            assert_eq!(o.code, 1, "{key}={v}: {}{}", o.out, o.err);
            assert!(!cfg.exists(), "{key}={v}");
            assert_eq!(o.err, format!("error: {key} must be 0-5000\n"), "{key}={v}");
        }
    }
    // a hand-edited file with a huge tail is refused before anything is opened
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    seed_config(&cfg, r#"{"callsign": "ZL4DOG", "ptt_tail_ms": 4000000000}"#);
    let o = run_with(&cfg, &[&"listen", &"--seconds", &"1"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("ptt_tail_ms must be 0-5000"), "{}", o.err);
}

#[test]
fn config_unreadable_file_shows_path_and_is_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "{ this is not json").unwrap();
    let o = run_with(&cfg, &[&"config", &"--set", &"callsign=zl4dog"]);
    assert_eq!(o.code, 1);
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "{ this is not json");
    assert!(o.err.contains(&cfg.display().to_string()) && o.err.matches('\n').count() == 1, "{}", o.err);
    // the live commands refuse it too, before anything is opened
    let o = run_with(&cfg, &[&"listen", &"--seconds", &"1"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains(&cfg.display().to_string()), "{}", o.err);
}

#[test]
fn config_bad_value_in_file_shows_path() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, r#"{"tx_level": "loud"}"#).unwrap();
    let o = run_with(&cfg, &[&"config", &"--show"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains(&cfg.display().to_string()), "{}", o.err);
}

#[test]
fn config_unknown_key_in_file_warns_and_is_dropped_on_save() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, r#"{"callsign": "ZL1AAA", "bogus": 1}"#).unwrap();
    let o = ok(run_with(&cfg, &[&"config", &"--set", &"tx_level=0.3"]));
    assert!(o.err.contains("unknown config key 'bogus' ignored") && o.err.contains("removed if the file is saved"), "{}", o.err);
    assert!(load_json(&cfg).get("bogus").is_none());
}

// ---------------------------------------------------------------- live commands: error paths only
fn seed_config(cfg: &Path, text: &str) {
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(cfg, text).unwrap();
}

#[test]
fn send_without_callsign_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    seed_config(&cfg, "{}");
    let pic = d.path().join("pic.png");
    make_test_picture(&pic);
    let o = run_with(&cfg, &[&"send", &pic]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("callsign") && o.err.matches('\n').count() == 1, "{}", o.err);
}

#[test]
fn send_missing_image_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    seed_config(&cfg, r#"{"callsign": "ZL1AAA"}"#);
    let o = run_with(&cfg, &[&"send", &d.path().join("nope.png")]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("nope.png"), "{}", o.err);
}

#[test]
fn hand_edited_config_out_of_range_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    seed_config(&cfg, r#"{"callsign": "ZL1AAA", "center_hz": 3500.0}"#);
    let o = run_with(&cfg, &[&"listen", &"--seconds", &"1"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("center_hz") && o.err.contains(&cfg.display().to_string()) && o.err.matches('\n').count() == 1, "{}", o.err);
}

#[test]
fn bad_device_spec_exits_1_before_any_device_is_looked_at() {
    // a bare index is refused (ruling R10); the vox rig does no I/O
    let d = tempfile::tempdir().unwrap();
    let cfg = cfg_path(d.path());
    seed_config(&cfg, r#"{"callsign": "ZL1AAA", "audio_in": "3"}"#);
    let o = run_with(&cfg, &[&"listen", &"--seconds", &"1"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("device index 3") && o.err.matches('\n').count() == 1, "{}", o.err);
    let pic = d.path().join("pic.png");
    make_test_picture(&pic);
    seed_config(&cfg, r#"{"callsign": "ZL1AAA", "audio_out": "7"}"#);
    let o = run_with(&cfg, &[&"send", &pic]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("device index 7"), "{}", o.err);
}

#[test]
fn live_command_argument_errors() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(tool(d.path(), &[&"send"]).code, 1); // no picture
    assert_eq!(tool(d.path(), &[&"listen", &"--seconds", &"abc"]).code, 1);
    assert_eq!(tool(d.path(), &[&"send", &"x.png", &"--preset", &"HUGE"]).code, 1);
}

#[test]
fn connect_requires_callsign_and_picture() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(tool(d.path(), &[&"connect"]).code, 1); // no callsign
    assert_eq!(tool(d.path(), &[&"connect", &"zl2bbb"]).code, 1); // no picture
    assert_eq!(tool(d.path(), &[&"connect", &"zl2bbb", &"pic.png", &"--family", &"C"]).code, 1);
}

/// Lists the sound cards (enumeration only): hardware, so it never runs by default.
#[test]
#[ignore]
fn hardware_devices_lists_sound_cards() {
    let d = tempfile::tempdir().unwrap();
    let o = ok(tool(d.path(), &[&"devices"]));
    assert!(o.out.contains("index  in  out  rate   name") || o.out.contains("no sound devices found"), "{}", o.out);
}
