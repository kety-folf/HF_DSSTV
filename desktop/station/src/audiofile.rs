//! Audio file import/export (port of `hf_dsstv/audio/wav.py`): WAV and FLAC, the format chosen
//! by the file extension. Shared by the CLI and the app.
//!
//! Reading accepts 8000-48000 Hz, mono or stereo; stereo is mixed down to mono by averaging the
//! channels (what Python's `to_modem_rate` does with the `(n, 2)` array). Writing is mono 16-bit
//! PCM, clipped to full scale, non-finite samples written as 0.
use std::io::ErrorKind;
use std::path::Path;

use flacenc::component::BitRepr;
use flacenc::error::Verify;

pub const MIN_RATE: u32 = 8000;
pub const MAX_RATE: u32 = 48000;

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Wav,
    Flac,
}

/// Python `repr()` of a str (enough for the extension in the error text).
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn format_for(path: &Path) -> Result<Format, String> {
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy()));
    match ext.as_deref().map(str::to_lowercase).as_deref() {
        Some(".wav") => Ok(Format::Wav),
        Some(".flac") => Ok(Format::Flac),
        _ => Err(format!(
            "unsupported audio file type {} for {}: use .wav or .flac",
            py_repr(ext.as_deref().unwrap_or("(none)")),
            name(path)
        )),
    }
}

fn check(path: &Path, rate: u32, channels: u32) -> Result<(), String> {
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(format!(
            "unsupported sample rate {rate} Hz in {}: need {MIN_RATE}-{MAX_RATE} Hz",
            name(path)
        ));
    }
    if !matches!(channels, 1 | 2) {
        return Err(format!(
            "unsupported channel count {channels} in {}: need mono or stereo",
            name(path)
        ));
    }
    Ok(())
}

fn mix(all: Vec<f32>, channels: usize) -> Vec<f32> {
    all.chunks(channels).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect()
}

fn read_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let bad = |e: hound::Error| format!("cannot read audio file {}: {e}", name(path));
    let mut r = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(hound::Error::IoError(e)) if e.kind() == ErrorKind::NotFound => {
            return Err(format!("file not found: {}", path.display()));
        }
        Err(e) => return Err(bad(e)),
    };
    let spec = r.spec();
    check(path, spec.sample_rate, spec.channels as u32)?;
    let all: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>().map_err(bad)?,
        hound::SampleFormat::Int => {
            let scale = 2f64.powi(spec.bits_per_sample as i32 - 1);
            r.samples::<i32>().map(|s| s.map(|v| (v as f64 / scale) as f32)).collect::<Result<_, _>>().map_err(bad)?
        }
    };
    Ok((mix(all, spec.channels as usize), spec.sample_rate))
}

fn read_flac(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let bad = |e: claxon::Error| format!("cannot read audio file {}: {e}", name(path));
    let mut r = match claxon::FlacReader::open(path) {
        Ok(r) => r,
        Err(claxon::Error::IoError(e)) if e.kind() == ErrorKind::NotFound => {
            return Err(format!("file not found: {}", path.display()));
        }
        Err(e) => return Err(bad(e)),
    };
    let info = r.streaminfo();
    check(path, info.sample_rate, info.channels)?;
    let scale = 2f64.powi(info.bits_per_sample as i32 - 1);
    let all: Vec<f32> = r
        .samples()
        .map(|s| s.map(|v| (v as f64 / scale) as f32))
        .collect::<Result<_, _>>()
        .map_err(bad)?;
    let mut all = all;
    // the encoder pads the last block; STREAMINFO holds the true length per channel
    if let Some(n) = info.samples {
        all.truncate((n as usize).saturating_mul(info.channels as usize));
    }
    Ok((mix(all, info.channels as usize), info.sample_rate))
}

/// Read a WAV or FLAC file as mono float samples (stereo averaged) and its sample rate.
/// Anything else is an `Err` naming the problem.
pub fn read_audio(path: &Path) -> Result<(Vec<f32>, u32), String> {
    match format_for(path)? {
        Format::Wav => read_wav(path),
        Format::Flac => read_flac(path),
    }
}

fn pcm16(x: &[f32]) -> Vec<i16> {
    x.iter()
        .map(|&v| if v.is_finite() { (v.clamp(-1.0, 1.0) as f64 * 32767.0).round_ties_even() as i16 } else { 0 })
        .collect()
}

/// Write mono 16-bit PCM; the format comes from the extension (`.wav` or `.flac`).
pub fn write_audio(path: &Path, x: &[f32], rate: u32) -> Result<(), String> {
    let fmt = format_for(path)?;
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(format!("unsupported sample rate {rate} Hz: need {MIN_RATE}-{MAX_RATE} Hz"));
    }
    let pcm = pcm16(x);
    let cannot = |e: &dyn std::fmt::Display| format!("cannot write {}: {e}", path.display());
    match fmt {
        Format::Wav => {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut w = hound::WavWriter::create(path, spec).map_err(|e| cannot(&e))?;
            for s in pcm {
                w.write_sample(s).map_err(|e| cannot(&e))?;
            }
            w.finalize().map_err(|e| cannot(&e))
        }
        Format::Flac => {
            let samples: Vec<i32> = pcm.into_iter().map(i32::from).collect();
            let config = flacenc::config::Encoder::default()
                .into_verified()
                .map_err(|e| format!("cannot write {}: {:?}", path.display(), e.1))?;
            let source = flacenc::source::MemSource::from_samples(&samples, 1, 16, rate as usize);
            let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
                .map_err(|e| format!("cannot write {}: {e:?}", path.display()))?;
            let mut sink = flacenc::bitsink::ByteSink::new();
            stream.write(&mut sink).map_err(|e| format!("cannot write {}: {e:?}", path.display()))?;
            std::fs::write(path, sink.as_slice()).map_err(|e| cannot(&e))
        }
    }
}
