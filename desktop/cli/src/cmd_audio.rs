//! `tx`, `rx` and `sim`: the offline file commands (port of `cmd_tx`, `cmd_rx`, `cmd_sim` of
//! `hf_dsstv/tools/__main__.py`; same output lines, `rx` exits 2 when no picture completed).
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use hfcore::audio::resample::{from_modem_rate, to_modem_rate};
use hfcore::link::callsign::normalize;
use hfcore::modem::frames::{build_frame, frame_seconds, FrameReceiver};
use hfcore::modem::params::{profile_by_name, FS};
use hfcore::picture::fountain::symbol_size;
use hfcore::picture::strips::{strip_header, StripAssembler};
use hfcore::picture::transfer::{
    plan_broadcast, striped_base_id, whole_transfer_id, ImageHeader, TransferEvent, TransferReceiver,
};
use hfstation::picture::{compress_webp, decode_webp, encode_strips, load_image, prepare_image, SizePreset};
use hfstation::sim::simulate;
use hfstation::store::{free_stem, picture_stem, save_received_picture, save_strip_picture};

use hfstation::audiofile::{read_audio, write_audio};
use crate::live::Io;
use crate::{py_repr, CliError, EXIT_NOTHING_DECODED};

pub const OUT_RATE: u32 = 48000;
pub const SILENCE_S: f64 = 0.5;
pub const PEAK: f64 = 0.9;
/// One second of 8 kHz audio per feed.
const RX_CHUNK: usize = FS;

fn to_f64(x: &[f32]) -> Vec<f64> {
    x.iter().map(|&v| f64::from(v)).collect()
}

fn to_f32(x: &[f64]) -> Vec<f32> {
    x.iter().map(|&v| v as f32).collect()
}

pub struct TxOpts {
    pub image: String,
    pub out: String,
    pub call: String,
    pub profile: String,
    pub preset: SizePreset,
    pub quality: u8,
    pub strips: u32,
    pub redundancy: f64,
    pub center: f64,
}

type Plan = Vec<(hfcore::link::frame_header::FrameClass, Vec<Vec<u8>>)>;

/// The frames of every plan as one 48 kHz file; returns the number of frames.
fn write_plans(out: &Path, profile_name: &str, plans: &[Plan], center: f64) -> Result<usize, CliError> {
    let profile = profile_by_name(profile_name).ok_or_else(|| CliError(format!("unknown profile {profile_name}")))?;
    let silence = vec![0.0f64; (SILENCE_S * FS as f64) as usize];
    let mut audio = silence.clone();
    let mut frames = 0;
    for plan in plans {
        for (fc, pkts) in plan {
            audio.extend(build_frame(profile, *fc, pkts, center)?);
        }
        frames += plan.len();
    }
    audio.extend(&silence);
    let peak = audio.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if peak > 0.0 {
        audio.iter_mut().for_each(|v| *v *= PEAK / peak);
    }
    write_audio(out, &to_f32(&from_modem_rate(&audio, OUT_RATE)), OUT_RATE)?;
    Ok(frames)
}

/// `tx`; the summary line goes to `io.out` (the app's Export transmission… shows it in its log).
pub fn cmd_tx(a: &TxOpts, io: &dyn Io) -> Result<i32, CliError> {
    let call = normalize(&a.call).map_err(|_| CliError(format!("invalid callsign: {}", py_repr(&a.call))))?;
    if !(0.0..=100.0).contains(&a.redundancy) {
        return Err(CliError("--redundancy must be 0-100 (percent)".into()));
    }
    let profile = profile_by_name(&a.profile).ok_or_else(|| CliError(format!("unknown profile {}", a.profile)))?;
    let img = prepare_image(&load_image(Path::new(&a.image))?, a.preset);
    let out = Path::new(&a.out);
    let width = u16::try_from(img.width()).map_err(|_| CliError("picture too wide".into()))?;
    let redundancy = a.redundancy / 100.0;
    if a.strips != 0 {
        if !(1..=255).contains(&a.strips) {
            return Err(CliError("--strips must be 1-255 rows".into()));
        }
        let bands = encode_strips(&img, a.quality, a.strips);
        let count = bands.len();
        if count == 0 || bands.iter().any(|b| b.is_empty()) {
            return Err(CliError("could not encode the picture".into()));
        }
        if count > 255 {
            return Err(CliError(format!("{count} strips: at most 255 (use taller strips)")));
        }
        let base = striped_base_id(&bands);
        let mut plans = Vec::new();
        for (i, band) in bands.iter().enumerate() {
            let h = strip_header(&call, base, i as u8, count as u8, profile.id, width, band.len(), a.strips as u16);
            plans.push(plan_broadcast(band, &h, redundancy)?);
        }
        let frames = write_plans(out, profile.name, &plans, a.center)?;
        let airtime = frames as f64 * frame_seconds(profile);
        io.out(&format!(
            "picture {}x{} as {} strips of {} rows, {} bytes, profile {}, airtime {:.1} s ({:.2} min)",
            img.width(),
            count as u32 * a.strips,
            count,
            a.strips,
            bands.iter().map(Vec::len).sum::<usize>(),
            profile.name,
            airtime,
            airtime / 60.0
        ));
        return Ok(0);
    }
    let webp = compress_webp(&img, a.quality);
    if webp.is_empty() {
        return Err(CliError("could not encode the picture".into()));
    }
    let header = ImageHeader {
        from_call: call,
        to_call: "CQ".into(),
        transfer_id: whole_transfer_id(&webp),
        profile_id: profile.id,
        width,
        height: u16::try_from(img.height()).map_err(|_| CliError("picture too tall".into()))?,
        length: webp.len() as u32,
        strip_index: 0,
        strip_count: 0,
    };
    let plan = plan_broadcast(&webp, &header, redundancy)?;
    let n_frames = plan.len();
    write_plans(out, profile.name, &[plan], a.center)?;
    let k = webp.len().div_ceil(symbol_size(profile));
    let airtime = n_frames as f64 * frame_seconds(profile);
    io.out(&format!(
        "picture {}x{}, {} bytes, k={}, {} frames, airtime {:.1} s ({:.2} min), profile {}",
        img.width(),
        img.height(),
        webp.len(),
        k,
        n_frames,
        airtime,
        airtime / 60.0,
        profile.name
    ));
    Ok(0)
}

// ---------------------------------------------------------------- rx
fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

struct RxState<'a> {
    io: &'a dyn Io,
    outdir: PathBuf,
    strips: StripAssembler,
    snrs: Vec<f64>,
    offs: Vec<f64>,
    frames: usize,
    pictures: usize,
    last_k: HashMap<u8, usize>,
    strip_stems: HashMap<(String, u8), String>,
    strip_pictures: usize,
    done: BTreeSet<(String, u8)>,
}

impl RxState<'_> {
    fn on_event(&mut self, ev: TransferEvent) -> Result<(), CliError> {
        match ev {
            TransferEvent::HeaderReceived(h) => {
                self.io.out(&format!(
                    "header: {} -> {}, id {}, {}x{}, {} bytes",
                    h.from_call, h.to_call, h.transfer_id, h.width, h.height, h.length
                ));
            }
            TransferEvent::Progress { transfer_id, received, k } => {
                if self.last_k.get(&transfer_id) != Some(&received) {
                    self.last_k.insert(transfer_id, received);
                    self.io.out(&format!("progress: id {transfer_id} {received}/{k} packets"));
                }
            }
            TransferEvent::ImageComplete { transfer_id, header, webp } => {
                if header.strip_count > 0 {
                    self.save_strip(&header, &webp)?;
                } else {
                    self.save_picture(&header, transfer_id, &webp)?;
                }
            }
            TransferEvent::TransferConflict { .. } => {}
        }
        Ok(())
    }

    /// Save one band and rewrite the picture so far (missing bands stay black).
    fn save_strip(&mut self, h: &ImageHeader, webp: &[u8]) -> Result<(), CliError> {
        let status = if decode_webp(webp).is_some() { self.strips.add(h, webp) } else { None };
        let Some(pic) = status else {
            self.io.err(&format!(
                "warning: band {}/{} from {} id {} rejected",
                h.strip_index as u32 + 1,
                h.strip_count,
                h.from_call,
                h.transfer_id
            ));
            return Ok(());
        };
        let key = (pic.from_call.clone(), pic.base_tid);
        let outdir = &self.outdir;
        let stem = self
            .strip_stems
            .entry(key.clone())
            .or_insert_with(|| free_stem(outdir, &picture_stem(&pic.from_call, pic.base_tid)))
            .clone();
        let strips = &self.strips;
        save_strip_picture(
            &self.outdir,
            &pic,
            &stem,
            h.strip_index,
            webp,
            |i| strips.band(&pic.from_call, pic.base_tid, i),
            mean(&self.snrs),
            mean(&self.offs),
            None,
        )
        .map_err(|e| CliError(e.to_string()))?;
        let missing = if pic.missing.is_empty() {
            "none".to_string()
        } else {
            format!("[{}]", pic.missing.iter().map(u8::to_string).collect::<Vec<_>>().join(", "))
        };
        self.io.out(&format!(
            "strip {}/{}: {} has {}/{} bands, missing {}",
            h.strip_index as u32 + 1,
            pic.count,
            stem,
            pic.received.len(),
            pic.count,
            missing
        ));
        if pic.complete && !self.done.contains(&key) {
            self.done.insert(key);
            self.strip_pictures += 1;
            self.io.out(&format!(
                "picture complete: {stem}.png ({}x{}, all {} strips)",
                pic.width,
                pic.count as u32 * pic.rows as u32,
                pic.count
            ));
        }
        Ok(())
    }

    fn save_picture(&mut self, header: &ImageHeader, tid: u8, webp: &[u8]) -> Result<(), CliError> {
        let h = ImageHeader { transfer_id: tid, ..header.clone() };
        let mean_snr = mean(&self.snrs);
        let (png, ok) = save_received_picture(&self.outdir, &h, webp, mean_snr, mean(&self.offs), None)
            .map_err(|e| CliError(e.to_string()))?;
        let stem = png.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if !ok {
            self.io.err(&format!(
                "warning: could not decode picture from {} id {} (raw data kept in {stem}.webp)",
                h.from_call, tid
            ));
            return Ok(());
        }
        self.pictures += 1;
        self.io.out(&format!(
            "picture complete: {stem}.png ({}x{}, {} bytes, mean SNR {:.1} dB)",
            h.width,
            h.height,
            webp.len(),
            mean_snr.unwrap_or(f64::NAN)
        ));
        Ok(())
    }
}

/// `rx`; lines go to `io` (the app's Decode audio file… shows them in its log).
pub fn cmd_rx(input: &str, outdir: &str, center: f64, io: &dyn Io) -> Result<i32, CliError> {
    let (x, rate) = read_audio(Path::new(input))?;
    let audio = to_modem_rate(&to_f64(&x), rate);
    std::fs::create_dir_all(outdir).map_err(|e| CliError(format!("cannot create {outdir}: {e}")))?;
    let mut frx = FrameReceiver::new(center);
    let mut trx = TransferReceiver::new(200);
    let mut st = RxState {
        io,
        outdir: PathBuf::from(outdir),
        strips: StripAssembler::new(),
        snrs: Vec::new(),
        offs: Vec::new(),
        frames: 0,
        pictures: 0,
        last_k: HashMap::new(),
        strip_stems: HashMap::new(),
        strip_pictures: 0,
        done: BTreeSet::new(),
    };
    let mut handle = |frames: Vec<hfcore::modem::frames::DecodedFrame>, st: &mut RxState<'_>| -> Result<(), CliError> {
        for fr in frames {
            st.frames += 1;
            st.snrs.push(fr.snr_db);
            st.offs.push(fr.freq_offset_hz);
            for ev in trx.add_frame(&fr) {
                st.on_event(ev)?;
            }
        }
        Ok(())
    };
    for chunk in audio.chunks(RX_CHUNK) {
        handle(frx.feed(chunk), &mut st)?;
    }
    handle(frx.flush(), &mut st)?;
    let complete = st.pictures + st.strip_pictures;
    let finals = mean(&st.snrs).map(|m| format!(", final mean SNR {m:.1} dB")).unwrap_or_default();
    io.out(&format!("{} frames decoded, {} picture(s) complete{}", st.frames, complete, finals));
    Ok(if complete > 0 { 0 } else { EXIT_NOTHING_DECODED })
}

// ---------------------------------------------------------------- sim
pub struct SimOpts {
    pub input: String,
    pub out: String,
    pub snr: f64,
    pub channel: String,
    pub offset: f64,
    pub ppm: f64,
    pub seed: u64,
}

pub fn cmd_sim(a: &SimOpts) -> Result<i32, CliError> {
    let (x, rate) = read_audio(Path::new(&a.input))?;
    let x8: Vec<f32> = to_modem_rate(&to_f64(&x), rate).into_iter().map(|v| v as f32).collect();
    let y = simulate(&x8, a.snr, &a.channel, a.offset, a.ppm, a.seed, 0.0)?;
    let mut y: Vec<f64> = y.into_iter().map(f64::from).collect();
    let peak = y.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if peak > PEAK {
        y.iter_mut().for_each(|v| *v *= PEAK / peak);
    }
    write_audio(Path::new(&a.out), &to_f32(&from_modem_rate(&y, OUT_RATE)), OUT_RATE)?;
    println!("wrote {} ({:.1} s, {}, {} dB)", a.out, y.len() as f64 / FS as f64, a.channel, a.snr);
    Ok(0)
}
