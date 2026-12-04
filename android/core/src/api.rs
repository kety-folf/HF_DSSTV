//! The core's public surface for the app (the JNI layer wraps this 1:1).
//!
//! * [`build_broadcast`]: pictures -> the whole transmission as mono int16 (as `tools tx`).
//! * [`estimate_airtime`]: seconds on air without building anything.
//! * [`Receiver`]: live audio in, [`ApiEvent`]s out (JSON via [`events_to_json`]), plus the
//!   waterfall rows ([`Receiver::take_spectrum`]).
//!
//! Nothing here panics on caller input or received audio: every failure is an `Err(String)`
//! or simply no events.
use std::sync::Arc;

use base64::Engine;
use num_complex::Complex64;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;

use crate::audio::resample::{from_modem_rate, resample_poly, StreamingDecimator, FS as MODEM_RATE};
use crate::link::callsign;
use crate::link::frame_header::FrameClass;
use crate::modem::frames::{build_frame, FrameReceiver};
use crate::modem::ofdm_tx;
use crate::modem::params::profile_by_id;
use crate::picture::strips::{strip_count, strip_header};
use crate::picture::transfer::{
    estimate_airtime_s, plan_broadcast, striped_base_id, whole_transfer_id, ImageHeader, TransferEvent,
    TransferReceiver,
};

/// Silence before and after the transmission, seconds.
pub const SILENCE_S: f64 = 0.5;
/// Peak level of the transmission (fraction of full scale).
pub const PEAK: f64 = 0.9;
/// Frames of silence in `TransferReceiver` before a stalled transfer is dropped (Python default).
pub const EXPIRE_FRAMES: u64 = 200;
/// Most data cells sent in a `frame` event.
pub const MAX_EVENT_CELLS: usize = 256;
/// Longest transmission [`build_broadcast`] builds, seconds of frames (20 min). 20 min at
/// 48 kHz is 57.6 M int16 samples (115 MB, plus the same again as the Java `ShortArray`);
/// longer would risk an allocation failure, which aborts the process. The app refuses
/// earlier with the same limit (`AirtimeCap.MAX_AIRTIME_S` in Kotlin).
pub const MAX_AIRTIME_S: f64 = 20.0 * 60.0;

/// The `Err` for a transmission over [`MAX_AIRTIME_S`].
fn too_long(airtime_s: f64) -> String {
    format!(
        "too long on air ({:.0} min, at most {:.0} min): use a faster profile or a smaller size",
        (airtime_s / 60.0).ceil(),
        MAX_AIRTIME_S / 60.0
    )
}

// ------------------------------------------------------------------------------ TX

type Plan = Vec<(FrameClass, Vec<Vec<u8>>)>;

fn check_redundancy(pct: u8) -> Result<f64, String> {
    if pct > 100 {
        return Err("redundancy must be 0-100 percent".into());
    }
    Ok(pct as f64 / 100.0)
}

/// The whole transmission for `parts` as mono int16 at `out_rate`, with 0.5 s of silence
/// on each side, peak-normalised to 0.9 (exactly as `tools tx`).
///
/// `strip_rows == 0`: `parts` is one WebP (transfer id `crc32(webp) & 0xFF`, `to = "CQ"`).
/// `strip_rows > 0`: `parts` are the band WebPs top to bottom (`height` is the picture
/// height, so `parts.len() == ceil(height / strip_rows)`); base id `crc32(concat) & 0xFF`,
/// band i has id `(base + i) & 0xFF`; the plans are concatenated in band order.
#[allow(clippy::too_many_arguments)]
pub fn build_broadcast(
    parts: &[Vec<u8>],
    from_call: &str,
    profile_id: u8,
    width: u16,
    height: u16,
    strip_rows: u8,
    redundancy_pct: u8,
    center_hz: f64,
    out_rate: u32,
) -> Result<Vec<i16>, String> {
    let profile = profile_by_id(profile_id).ok_or_else(|| format!("unknown profile id {profile_id}"))?;
    let call = callsign::normalize(from_call)?;
    let redundancy = check_redundancy(redundancy_pct)?;
    if !(8000..=48000).contains(&out_rate) {
        return Err(format!("unsupported output rate {out_rate} Hz: need 8000-48000"));
    }
    ofdm_tx::bins(center_hz)?;
    if parts.is_empty() {
        return Err("no picture data".into());
    }
    if width == 0 || height == 0 {
        return Err("width and height must be positive".into());
    }
    // Airtime cap before any fountain encoding or audio allocation (cheap: no encoding).
    let sizes: Vec<usize> = parts.iter().map(|p| p.len()).collect();
    let airtime = estimate_airtime(&sizes, profile_id, redundancy_pct)?;
    if airtime > MAX_AIRTIME_S {
        return Err(too_long(airtime));
    }
    let mut plans: Vec<Plan> = Vec::new();
    if strip_rows == 0 {
        if parts.len() != 1 {
            return Err("a whole picture is exactly one part".into());
        }
        let webp = &parts[0];
        let header = ImageHeader {
            from_call: call,
            to_call: "CQ".to_string(),
            transfer_id: whole_transfer_id(webp),
            profile_id,
            width,
            height,
            length: u32::try_from(webp.len()).map_err(|_| "picture too large".to_string())?,
            strip_index: 0,
            strip_count: 0,
        };
        plans.push(plan_broadcast(webp, &header, redundancy)?);
    } else {
        let count = parts.len();
        if count > 255 {
            return Err("at most 255 strips".into());
        }
        let expected = strip_count(height as usize, strip_rows as usize)?;
        if count != expected {
            return Err(format!("{count} strips given, but height {height} at {strip_rows} rows needs {expected}"));
        }
        let base = striped_base_id(parts);
        for (i, band) in parts.iter().enumerate() {
            let h = strip_header(&call, base, i as u8, count as u8, profile_id, width, band.len(), strip_rows as u16);
            plans.push(plan_broadcast(band, &h, redundancy)?);
        }
    }
    // 8 kHz audio as float32 (numpy's dtype at this point), concatenated
    let sil = (SILENCE_S * MODEM_RATE as f64) as usize;
    let n_frames: usize = plans.iter().map(|p| p.len()).sum();
    // Backstop on the real plan (the estimate above matches it; see tests/api.rs).
    let planned_s = n_frames as f64 * crate::modem::params::FRAME_SECONDS;
    if planned_s > MAX_AIRTIME_S {
        return Err(too_long(planned_s));
    }
    let mut audio: Vec<f32> = Vec::with_capacity(2 * sil + n_frames * crate::modem::params::FRAME_SAMPLES);
    audio.resize(sil, 0.0);
    for plan in &plans {
        for (fc, pkts) in plan {
            let w = build_frame(profile, *fc, pkts, center_hz)?;
            audio.extend(w.iter().map(|&v| v as f32));
        }
    }
    audio.resize(audio.len() + sil, 0.0);
    let peak = audio.iter().fold(0.0f64, |m, &v| m.max((v as f64).abs()));
    let scale = if peak > 0.0 { PEAK / peak } else { 1.0 };
    Ok(to_out_rate_i16(&audio, scale, out_rate))
}

/// float -> int16 as `write_audio` (soundfile/libsndfile) does: float32 rounding, clip to
/// [-1, 1], x32768, floor (measured: this is exactly what the bundled libsndfile does for
/// float64 -> PCM_16; 0 of 20000 random samples differ), saturate.
fn pcm16(v: f64) -> i16 {
    let v = (v as f32 as f64).clamp(-1.0, 1.0);
    (v * 32768.0).floor().clamp(-32768.0, 32767.0) as i16
}

const RESAMPLE_CHUNK: usize = 1 << 16;
/// Input samples each side of a chunk: the polyphase filter reaches 10 input samples.
const RESAMPLE_MARGIN: usize = 12;

/// `from_modem_rate(audio * scale, out_rate)` as int16. For rates that are a multiple of
/// 8000 the (identical) polyphase filter runs in chunks to keep memory small; other rates
/// resample in one piece.
fn to_out_rate_i16(audio: &[f32], scale: f64, out_rate: u32) -> Vec<i16> {
    let n = audio.len();
    if out_rate % MODEM_RATE != 0 {
        let x: Vec<f64> = audio.iter().map(|&v| v as f64 * scale).collect();
        return from_modem_rate(&x, out_rate).into_iter().map(pcm16).collect();
    }
    let up = out_rate / MODEM_RATE;
    let mut out = Vec::with_capacity(n * up as usize);
    let mut a = 0;
    while a < n {
        let b = (a + RESAMPLE_CHUNK).min(n);
        let s0 = a.saturating_sub(RESAMPLE_MARGIN);
        let s1 = (b + RESAMPLE_MARGIN).min(n);
        let seg: Vec<f64> = audio[s0..s1].iter().map(|&v| v as f64 * scale).collect();
        let y = resample_poly(&seg, up, 1);
        let u = up as usize;
        out.extend(y[(a - s0) * u..(b - s0) * u].iter().map(|&v| pcm16(v)));
        a = b;
    }
    out
}

/// Seconds of airtime (frames only, without the 2 x 0.5 s silence) of sending parts of the
/// given sizes (one whole picture, or the bands of a striped one) with `profile_id`.
pub fn estimate_airtime(part_sizes: &[usize], profile_id: u8, redundancy_pct: u8) -> Result<f64, String> {
    profile_by_id(profile_id).ok_or_else(|| format!("unknown profile id {profile_id}"))?;
    let redundancy = check_redundancy(redundancy_pct)?;
    if part_sizes.is_empty() {
        return Err("no picture data".into());
    }
    let mut total = 0.0;
    for &n in part_sizes {
        let header = ImageHeader {
            from_call: "CQ".into(),
            to_call: "CQ".into(),
            transfer_id: 0,
            profile_id,
            width: 1,
            height: 1,
            length: u32::try_from(n).map_err(|_| "picture too large".to_string())?,
            strip_index: 0,
            strip_count: 0,
        };
        total += estimate_airtime_s(n, &header, redundancy)?;
    }
    Ok(total)
}

// ------------------------------------------------------------------------------ events

/// An event for the app; serialises to one JSON object with a `"type"` field.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApiEvent {
    /// A transfer started (header packet decoded).
    Header {
        from: String,
        to: String,
        tid: u8,
        w: u16,
        h: u16,
        length: u32,
        strip_index: u8,
        /// 0 = whole picture.
        strip_count: u8,
        profile: u8,
        profile_name: String,
    },
    Progress {
        tid: u8,
        received: usize,
        k: usize,
    },
    /// One decoded frame. `cells` = equalised data cells, decimated to <= 256 points as
    /// `[re0, im0, re1, im1, ...]`, 3 decimals. `ok` of `codewords` converged.
    Frame {
        snr_db: f64,
        freq_offset_hz: f64,
        profile: u8,
        profile_name: String,
        ok: usize,
        codewords: usize,
        /// 8 kHz sample index of the frame start since the receiver was created / flushed.
        start: i64,
        cells: Vec<f64>,
    },
    /// A transfer finished. For a striped picture each band is one transfer: `strip_count > 0`,
    /// `h` is the band height, `base_tid` the picture's id (`tid - strip_index`).
    Complete {
        from: String,
        to: String,
        tid: u8,
        base_tid: u8,
        w: u16,
        h: u16,
        length: u32,
        strip_index: u8,
        strip_count: u8,
        profile: u8,
        profile_name: String,
        webp_b64: String,
    },
    /// Two active transfers from different stations share a transfer id.
    Conflict { tid: u8, calls: [String; 2] },
}

/// JSON array of the events.
pub fn events_to_json(events: &[ApiEvent]) -> String {
    serde_json::to_string(events).unwrap_or_else(|_| "[]".to_string())
}

fn finite(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn round3(v: f64) -> f64 {
    let v = finite(v);
    // keep -0.0 out of the JSON
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn decimate_cells(cells: &[Complex64]) -> Vec<f64> {
    if cells.is_empty() {
        return Vec::new();
    }
    let stride = cells.len().div_ceil(MAX_EVENT_CELLS);
    cells.iter().step_by(stride).flat_map(|c| [round3(c.re), round3(c.im)]).collect()
}

fn profile_name(id: u8) -> String {
    profile_by_id(id).map(|p| p.name.to_string()).unwrap_or_default()
}

fn from_transfer_event(ev: TransferEvent, out: &mut Vec<ApiEvent>) {
    match ev {
        TransferEvent::HeaderReceived(h) => out.push(ApiEvent::Header {
            profile_name: profile_name(h.profile_id),
            from: h.from_call,
            to: h.to_call,
            tid: h.transfer_id,
            w: h.width,
            h: h.height,
            length: h.length,
            strip_index: h.strip_index,
            strip_count: h.strip_count,
            profile: h.profile_id,
        }),
        TransferEvent::Progress { transfer_id, received, k } => {
            out.push(ApiEvent::Progress { tid: transfer_id, received, k })
        }
        TransferEvent::ImageComplete { transfer_id, header: h, webp } => {
            let base_tid = if h.strip_count > 0 { transfer_id.wrapping_sub(h.strip_index) } else { transfer_id };
            out.push(ApiEvent::Complete {
                profile_name: profile_name(h.profile_id),
                from: h.from_call,
                to: h.to_call,
                tid: transfer_id,
                base_tid,
                w: h.width,
                h: h.height,
                length: h.length,
                strip_index: h.strip_index,
                strip_count: h.strip_count,
                profile: h.profile_id,
                webp_b64: base64::engine::general_purpose::STANDARD.encode(&webp),
            })
        }
        TransferEvent::TransferConflict { transfer_id, calls } => {
            out.push(ApiEvent::Conflict { tid: transfer_id, calls: [calls.0, calls.1] })
        }
    }
}

// ------------------------------------------------------------------------------ waterfall

pub const SPECTRUM_FFT: usize = 2048;
pub const SPECTRUM_HOP: usize = 1024;
pub const SPECTRUM_BINS: usize = 256;
/// Unread rows kept at most (about 4 minutes); older rows are dropped.
const MAX_PENDING_ROWS: usize = 2048;

struct Spectrum {
    buf: Vec<f64>,
    rows: Vec<u8>,
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    /// 1 / (sum(window) / 2): a full-scale sine reads 1.0 (0 dB).
    norm: f64,
}

impl Spectrum {
    fn new() -> Self {
        let n = SPECTRUM_FFT;
        // periodic Hann
        let window: Vec<f64> =
            (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()).collect();
        let norm = 2.0 / window.iter().sum::<f64>();
        Spectrum {
            buf: Vec::new(),
            rows: Vec::new(),
            fft: FftPlanner::<f64>::new().plan_fft_forward(n),
            window,
            norm,
        }
    }

    fn push(&mut self, x: &[f64]) {
        self.buf.extend(x.iter().map(|&v| finite(v)));
        let mut off = 0;
        let mut spec = vec![Complex64::new(0.0, 0.0); SPECTRUM_FFT];
        while self.buf.len() - off >= SPECTRUM_FFT {
            for (i, s) in spec.iter_mut().enumerate() {
                *s = Complex64::new(self.buf[off + i] * self.window[i], 0.0);
            }
            self.fft.process(&mut spec);
            let group = SPECTRUM_FFT / 2 / SPECTRUM_BINS; // 4 FFT bins per output bin
            for b in 0..SPECTRUM_BINS {
                let m = spec[b * group..(b + 1) * group].iter().map(|c| c.norm()).fold(0.0, f64::max) * self.norm;
                let db = 20.0 * m.max(1e-10).log10();
                self.rows.push((((db + 100.0) / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            off += SPECTRUM_HOP;
        }
        self.buf.drain(..off);
        let cap = MAX_PENDING_ROWS * SPECTRUM_BINS;
        if self.rows.len() > cap {
            let cut = self.rows.len() - cap;
            self.rows.drain(..cut);
        }
    }
}

// ------------------------------------------------------------------------------ RX

/// Live receiver: PCM at `rate_in` in, events out. One handle lives as long as the app
/// listens; partial transfers survive pauses (they expire by frame count).
pub struct Receiver {
    dec: StreamingDecimator,
    frx: FrameReceiver,
    trx: TransferReceiver,
    spectrum: Spectrum,
    /// Opt-in hand-off to a connected-mode driver (see [`Receiver::keep_for_driver`]).
    keep: Option<Keep>,
}

/// What a driver takes from the receiver: every decoded frame, and the 8 kHz audio they came from.
/// Bounded: if nothing collects them (no driver polling), the oldest are dropped, so a stalled
/// host can never grow memory without limit.
#[derive(Default)]
struct Keep {
    frames: Vec<crate::modem::frames::DecodedFrame>,
    audio: Vec<f64>,
}

/// The most 8 kHz audio kept for a driver: 10 s (the driver only needs it for busy detection).
pub const KEEP_AUDIO_MAX: usize = 10 * MODEM_RATE as usize;
/// The most decoded frames kept for a driver (far more than one over carries).
pub const KEEP_FRAMES_MAX: usize = 64;

/// Drops the oldest items so `v` holds at most `max`.
fn keep_newest<T>(v: &mut Vec<T>, max: usize) {
    if v.len() > max {
        let extra = v.len() - max;
        v.drain(..extra);
    }
}

impl Receiver {
    /// `rate_in` must be a multiple of 8000 Hz (8000..=192000); `center_hz` a valid centre.
    pub fn new(rate_in: u32, center_hz: f64) -> Result<Receiver, String> {
        if rate_in == 0 || rate_in % MODEM_RATE != 0 || rate_in > 192_000 {
            return Err(format!("input rate {rate_in} Hz must be a multiple of 8000 (8000-192000)"));
        }
        ofdm_tx::bins(center_hz)?;
        Ok(Receiver {
            dec: StreamingDecimator::new(rate_in),
            frx: FrameReceiver::new(center_hz),
            trx: TransferReceiver::new(EXPIRE_FRAMES),
            spectrum: Spectrum::new(),
            keep: None,
        })
    }

    /// Keep the decoded frames and the 8 kHz audio until [`Receiver::take_frames`] and
    /// [`Receiver::take_audio`] collect them, so the frames are decoded once and handed to a
    /// connected-mode driver without a copy through the host. Off by default.
    pub fn keep_for_driver(&mut self) {
        self.keep.get_or_insert_with(Keep::default);
    }

    /// Frames decoded since the last call (empty unless [`Receiver::keep_for_driver`] was called).
    pub fn take_frames(&mut self) -> Vec<crate::modem::frames::DecodedFrame> {
        self.keep.as_mut().map(|k| std::mem::take(&mut k.frames)).unwrap_or_default()
    }

    /// 8 kHz audio fed since the last call (empty unless kept).
    pub fn take_audio(&mut self) -> Vec<f64> {
        self.keep.as_mut().map(|k| std::mem::take(&mut k.audio)).unwrap_or_default()
    }

    /// Feed mono int16 PCM at `rate_in` (any block size).
    pub fn feed(&mut self, pcm: &[i16]) -> Vec<ApiEvent> {
        let x: Vec<f64> = pcm.iter().map(|&s| s as f64 / 32768.0).collect();
        let y = self.dec.process(&x);
        self.feed_modem_rate(&y)
    }

    /// Feed audio that is already at 8 kHz (floats, full scale = 1.0). Used by the dev tool
    /// for files whose rate is not a multiple of 8000 (resampled like Python's `rx`).
    /// Do not mix with [`Receiver::feed`] on one receiver.
    pub fn feed_modem_rate(&mut self, y: &[f64]) -> Vec<ApiEvent> {
        self.spectrum.push(y);
        if let Some(k) = self.keep.as_mut() {
            k.audio.extend_from_slice(y);
            keep_newest(&mut k.audio, KEEP_AUDIO_MAX);
        }
        let frames = self.frx.feed(y);
        self.handle_frames(frames)
    }

    /// End of a recording: decode what is still buffered (the live app never needs this).
    pub fn flush(&mut self) -> Vec<ApiEvent> {
        let pad = vec![0.0; (self.dec.delay_samples + 1) * self.dec.factor];
        let y = self.dec.process(&pad);
        let mut ev = self.feed_modem_rate(&y);
        let frames = self.frx.flush();
        ev.extend(self.handle_frames(frames));
        ev
    }

    fn handle_frames(&mut self, frames: Vec<crate::modem::frames::DecodedFrame>) -> Vec<ApiEvent> {
        let mut out = Vec::new();
        for fr in frames {
            out.push(ApiEvent::Frame {
                snr_db: round3(fr.snr_db),
                freq_offset_hz: round3(fr.freq_offset_hz),
                profile: fr.profile.id,
                profile_name: fr.profile.name.to_string(),
                ok: fr.payloads.iter().filter(|p| p.is_some()).count(),
                codewords: fr.payloads.len(),
                start: fr.start_sample,
                cells: decimate_cells(&fr.cells),
            });
            for ev in self.trx.add_frame(&fr) {
                from_transfer_event(ev, &mut out);
            }
            if let Some(k) = self.keep.as_mut() {
                k.frames.push(fr);
                keep_newest(&mut k.frames, KEEP_FRAMES_MAX);
            }
        }
        out
    }

    /// Waterfall rows produced since the last call: 256 bytes per row (bins 0-4000 Hz,
    /// -100..0 dB re full scale -> 0..255), one row per 1024 modem-rate samples (2048-sample
    /// Hann window, 50 % overlap). Empty when there is nothing new.
    pub fn take_spectrum(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.spectrum.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(n: usize) -> Vec<f32> {
        let mut s = 99u64;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((s >> 33) as f64 / (1u64 << 31) as f64 - 0.5) as f32
            })
            .collect()
    }

    #[test]
    fn chunked_resample_equals_whole() {
        // spans several chunks and a short tail
        let x = lcg(3 * RESAMPLE_CHUNK + 777);
        let scale = 0.9 / 0.5;
        let whole: Vec<i16> = {
            let xs: Vec<f64> = x.iter().map(|&v| v as f64 * scale).collect();
            from_modem_rate(&xs, 48000).into_iter().map(pcm16).collect()
        };
        assert_eq!(to_out_rate_i16(&x, scale, 48000), whole);
        let short = lcg(100);
        let xs: Vec<f64> = short.iter().map(|&v| v as f64 * scale).collect();
        let w: Vec<i16> = from_modem_rate(&xs, 16000).into_iter().map(pcm16).collect();
        assert_eq!(to_out_rate_i16(&short, scale, 16000), w);
    }
}
