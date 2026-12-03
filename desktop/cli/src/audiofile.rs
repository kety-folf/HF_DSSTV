//! Audio file import/export for the CLI (port of `hf_dsstv/audio/wav.py`): WAV only.
//!
//! Reading takes 8000-48000 Hz, mono or stereo (stereo is averaged by the caller's
//! `to_modem_rate`, as Python does); writing is mono 16-bit PCM.
use std::path::Path;

use crate::py_repr;

pub const MIN_RATE: u32 = 8000;
pub const MAX_RATE: u32 = 48000;

fn check_format(path: &Path) -> Result<(), String> {
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy()));
    match ext.as_deref().map(str::to_lowercase).as_deref() {
        Some(".wav") => Ok(()),
        _ => Err(format!(
            "unsupported audio file type {} for {}: use .wav",
            py_repr(ext.as_deref().unwrap_or("(none)")),
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        )),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Read a WAV file as mono samples (channels averaged) and its rate.
pub fn read_audio(path: &Path) -> Result<(Vec<f64>, u32), String> {
    check_format(path)?;
    let mut r = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(hound::Error::IoError(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("file not found: {}", path.display()));
        }
        Err(e) => return Err(format!("cannot read audio file {}: {e}", file_name(path))),
    };
    let spec = r.spec();
    if !(MIN_RATE..=MAX_RATE).contains(&spec.sample_rate) {
        return Err(format!(
            "unsupported sample rate {} Hz in {}: need {MIN_RATE}-{MAX_RATE} Hz",
            spec.sample_rate,
            file_name(path)
        ));
    }
    if !matches!(spec.channels, 1 | 2) {
        return Err(format!(
            "unsupported channel count {} in {}: need mono or stereo",
            spec.channels,
            file_name(path)
        ));
    }
    let bad = |e: hound::Error| format!("cannot read audio file {}: {e}", file_name(path));
    let all: Vec<f64> = match spec.sample_format {
        hound::SampleFormat::Float => {
            r.samples::<f32>().map(|s| s.map(f64::from)).collect::<Result<_, _>>().map_err(bad)?
        }
        hound::SampleFormat::Int => {
            let scale = 2f64.powi(spec.bits_per_sample as i32 - 1);
            r.samples::<i32>().map(|s| s.map(|v| v as f64 / scale)).collect::<Result<_, _>>().map_err(bad)?
        }
    };
    let ch = spec.channels as usize;
    let mono = all.chunks(ch).map(|c| c.iter().sum::<f64>() / c.len() as f64).collect();
    Ok((mono, spec.sample_rate))
}

/// Write mono 16-bit PCM (clipped to full scale, non-finite samples as 0).
pub fn write_audio(path: &Path, x: &[f64], rate: u32) -> Result<(), String> {
    check_format(path)?;
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(format!("unsupported sample rate {rate} Hz: need {MIN_RATE}-{MAX_RATE} Hz"));
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let bad = |e: hound::Error| format!("cannot write {}: {e}", path.display());
    let mut w = hound::WavWriter::create(path, spec).map_err(bad)?;
    for &v in x {
        let s = if v.is_finite() { (v.clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i16 } else { 0 };
        w.write_sample(s).map_err(bad)?;
    }
    w.finalize().map_err(bad)
}
