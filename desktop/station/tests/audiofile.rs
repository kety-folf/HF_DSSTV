//! `hfstation::audiofile` (port of `hf_dsstv/audio/wav.py`): WAV and FLAC by extension.
//! Python interop tests read `HF_DSSTV_PY` and skip with a printed reason when it is unset.
use std::path::{Path, PathBuf};
use std::process::Command;

use hfstation::audiofile::{read_audio, write_audio};

fn tone(n: usize) -> Vec<f32> {
    (0..n).map(|i| (i as f32 * 0.07).sin() * 0.6 + (i as f32 * 0.31).sin() * 0.2).collect()
}

fn max_err(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[test]
fn wav_and_flac_round_trip_16_bit_mono() {
    let d = tempfile::tempdir().unwrap();
    for ext in ["wav", "flac"] {
        for rate in [8000u32, 11025, 44100, 48000] {
            let p = d.path().join(format!("t{rate}.{ext}"));
            let x = tone(5000);
            write_audio(&p, &x, rate).unwrap();
            let (y, r) = read_audio(&p).unwrap();
            assert_eq!((r, y.len()), (rate, x.len()), "{ext} {rate}");
            assert!(max_err(&x, &y) < 1e-4, "{ext} {rate}");
        }
    }
}

#[test]
fn flac_and_wav_hold_the_same_samples() {
    let d = tempfile::tempdir().unwrap();
    let x = tone(20000);
    write_audio(&d.path().join("a.wav"), &x, 48000).unwrap();
    write_audio(&d.path().join("a.flac"), &x, 48000).unwrap();
    assert_eq!(read_audio(&d.path().join("a.wav")).unwrap(), read_audio(&d.path().join("a.flac")).unwrap());
}

#[test]
fn write_clips_and_zeroes_non_finite() {
    let d = tempfile::tempdir().unwrap();
    for ext in ["wav", "flac"] {
        let p = d.path().join(format!("c.{ext}"));
        write_audio(&p, &[0.0, 2.0, -2.0, f32::NAN, f32::INFINITY, 0.5], 8000).unwrap();
        let (y, _) = read_audio(&p).unwrap();
        assert!((y[1] - 1.0).abs() < 1e-3 && (y[2] + 1.0).abs() < 1e-3 && y[3] == 0.0 && y[4] == 0.0, "{ext}: {y:?}");
    }
}

#[test]
fn stereo_is_averaged() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("s.wav");
    let spec = hound::WavSpec { channels: 2, sample_rate: 44100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(&p, spec).unwrap();
    for _ in 0..100 {
        w.write_sample(16384i16).unwrap();
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();
    let (y, r) = read_audio(&p).unwrap();
    assert_eq!((r, y.len()), (44100, 100));
    assert!((y[0] - 0.25).abs() < 1e-4);
}

#[test]
fn errors_use_pythons_texts() {
    let d = tempfile::tempdir().unwrap();
    let e = read_audio(&d.path().join("x.mp3")).unwrap_err();
    assert_eq!(e, "unsupported audio file type '.mp3' for x.mp3: use .wav or .flac");
    assert_eq!(write_audio(&d.path().join("noext"), &[0.0], 8000).unwrap_err(),
        "unsupported audio file type '(none)' for noext: use .wav or .flac");
    for ext in ["wav", "flac"] {
        let m = d.path().join(format!("missing.{ext}"));
        assert!(read_audio(&m).unwrap_err().starts_with("file not found: "), "{ext}");
        let bad = d.path().join(format!("bad.{ext}"));
        std::fs::write(&bad, b"not an audio file at all").unwrap();
        assert!(read_audio(&bad).unwrap_err().starts_with(&format!("cannot read audio file bad.{ext}: ")), "{ext}");
        let p = d.path().join(format!("w.{ext}"));
        assert_eq!(write_audio(&p, &[0.0], 96000).unwrap_err(), "unsupported sample rate 96000 Hz: need 8000-48000 Hz");
        assert!(write_audio(&p, &[0.0], 7999).is_err());
    }
    let hi = d.path().join("hi.wav");
    let spec = hound::WavSpec { channels: 1, sample_rate: 96000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(&hi, spec).unwrap();
    w.write_sample(0i16).unwrap();
    w.finalize().unwrap();
    assert_eq!(read_audio(&hi).unwrap_err(), "unsupported sample rate 96000 Hz in hi.wav: need 8000-48000 Hz");
    let six = d.path().join("six.wav");
    let spec = hound::WavSpec { channels: 6, sample_rate: 8000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(&six, spec).unwrap();
    for _ in 0..6 {
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();
    assert_eq!(read_audio(&six).unwrap_err(), "unsupported channel count 6 in six.wav: need mono or stereo");
}

// ---------------------------------------------------------------- Python interop
fn python() -> Option<PathBuf> {
    match std::env::var_os("HF_DSSTV_PY") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            eprintln!("SKIPPED: HF_DSSTV_PY is not set (path of the Python interpreter of the reference app)");
            None
        }
    }
}

fn py(py: &Path, code: &str, args: &[&Path]) -> String {
    let o = Command::new(py)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
        .args(["-c", code])
        .args(args)
        .output()
        .expect("cannot start the Python interpreter");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn python_reads_rust_written_files() {
    let Some(p) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let x = tone(8000);
    for ext in ["wav", "flac"] {
        let f = d.path().join(format!("r.{ext}"));
        write_audio(&f, &x, 44100).unwrap();
        let out = py(
            &p,
            "import sys; from hf_dsstv.audio.wav import read_audio; x, r = read_audio(sys.argv[1]); \
             print(r, x.ndim, len(x), float(abs(x).max()))",
            &[&f],
        );
        let t: Vec<&str> = out.split_whitespace().collect();
        assert_eq!((t[0], t[1], t[2]), ("44100", "1", "8000"), "{ext}: {out}");
        let peak: f32 = x.iter().fold(0.0, |m, v| m.max(v.abs()));
        assert!((t[3].parse::<f32>().unwrap() - peak).abs() < 1e-3, "{ext}: {out}");
    }
}

#[test]
fn rust_reads_python_written_files() {
    let Some(p) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    for ext in ["wav", "flac"] {
        let f = d.path().join(format!("p.{ext}"));
        py(
            &p,
            "import sys, numpy as np; from hf_dsstv.audio.wav import write_audio; \
             write_audio(sys.argv[1], 0.6*np.sin(np.arange(8000)*0.07), 22050)",
            &[&f],
        );
        let (y, r) = read_audio(&f).unwrap();
        assert_eq!((r, y.len()), (22050, 8000), "{ext}");
        let want: Vec<f32> = (0..8000).map(|i| (0.6 * (i as f64 * 0.07).sin()) as f32).collect();
        assert!(max_err(&y, &want) < 1e-3, "{ext}");
    }
}