//! Dev tool for the core: `tx` (WebP files -> WAV) and `rx` (WAV -> pictures), the Rust
//! counterparts of `python -m hf_dsstv.tools tx|rx`, built on `hfcore::api`.
//!
//!   hfcore_tool tx <webp...> --call ZL1ABC [--profile STANDARD] [--rows N] [--redundancy 25]
//!                            [--center 1500] [--rate 48000] --out x.wav
//!   hfcore_tool rx <wav> [--center 1500] [--out DIR]
//!
//! `tx` with `--rows N` treats the files as the bands of a striped picture (top to bottom,
//! N rows each). `rx` prints one line per decoded frame (`FRAME start ok codewords snr_db`),
//! per completed transfer (`PICTURE tid base_tid strip_index strip_count bytes file`) and a
//! final `SUMMARY frames=.. pictures=..`; exit status 0 when something decoded, else 2.
//! Errors go to stderr as one line, exit status 1.
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use hfcore::api::{self, ApiEvent, Receiver};
use hfcore::audio::resample::to_modem_rate;
use hfcore::modem::params::{profile_by_name, DEFAULT_CENTER_HZ};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32, String> {
    match args.first().map(|s| s.as_str()) {
        Some("tx") => cmd_tx(&args[1..]),
        Some("rx") => cmd_rx(&args[1..]),
        _ => Err("usage: hfcore_tool tx <webp...> --call C --out x.wav [--profile P] [--rows N] [--redundancy PCT] [--center HZ] [--rate HZ] | rx <wav> [--center HZ] [--out DIR]".into()),
    }
}

/// Split into positional arguments and `--key value` options.
fn parse(args: &[String], keys: &[&str]) -> Result<(Vec<String>, std::collections::HashMap<String, String>), String> {
    let mut pos = Vec::new();
    let mut opt = std::collections::HashMap::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(k) = args[i].strip_prefix("--") {
            if !keys.contains(&k) {
                return Err(format!("unknown option --{k}"));
            }
            let v = args.get(i + 1).ok_or_else(|| format!("--{k} needs a value"))?;
            opt.insert(k.to_string(), v.clone());
            i += 2;
        } else {
            pos.push(args[i].clone());
            i += 1;
        }
    }
    Ok((pos, opt))
}

fn num<T: std::str::FromStr>(o: &std::collections::HashMap<String, String>, k: &str, default: T) -> Result<T, String> {
    match o.get(k) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| format!("--{k}: bad number {v:?}")),
    }
}

// ------------------------------------------------------------------------------ WebP size
/// (width, height) from a WebP file header (lossy VP8, lossless VP8L or extended VP8X).
fn webp_size(b: &[u8]) -> Result<(u16, u16), String> {
    if b.len() < 30 || &b[0..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return Err("not a WebP file".into());
    }
    let le24 = |i: usize| b[i] as u32 | (b[i + 1] as u32) << 8 | (b[i + 2] as u32) << 16;
    let (w, h) = match &b[12..16] {
        b"VP8 " => {
            if b[23..26] != [0x9d, 0x01, 0x2a] {
                return Err("bad VP8 start code".into());
            }
            (u16::from_le_bytes([b[26], b[27]]) as u32 & 0x3fff, u16::from_le_bytes([b[28], b[29]]) as u32 & 0x3fff)
        }
        b"VP8L" => {
            if b[20] != 0x2f {
                return Err("bad VP8L signature".into());
            }
            let v = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            ((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1)
        }
        b"VP8X" => (le24(24) + 1, le24(27) + 1),
        _ => return Err("unknown WebP chunk".into()),
    };
    if w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err("bad WebP size".into());
    }
    Ok((w as u16, h as u16))
}

// ------------------------------------------------------------------------------ tx
fn write_wav(path: &str, pcm: &[i16], rate: u32) -> Result<(), String> {
    let n = pcm.len() * 2;
    let mut f = std::io::BufWriter::new(File::create(path).map_err(|e| format!("{path}: {e}"))?);
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + n as u32).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&(n as u32).to_le_bytes());
    f.write_all(&h).map_err(|e| e.to_string())?;
    for chunk in pcm.chunks(1 << 16) {
        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
        f.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    f.flush().map_err(|e| e.to_string())
}

fn cmd_tx(args: &[String]) -> Result<i32, String> {
    let (files, o) = parse(args, &["call", "profile", "rows", "redundancy", "center", "rate", "out"])?;
    if files.is_empty() {
        return Err("tx needs at least one WebP file".into());
    }
    let call = o.get("call").ok_or("--call is required")?;
    let out = o.get("out").ok_or("--out is required")?;
    let pname = o.get("profile").map(|s| s.to_uppercase()).unwrap_or_else(|| "STANDARD".into());
    let profile = profile_by_name(&pname).ok_or_else(|| format!("unknown profile {pname}"))?;
    let rows: u32 = num(&o, "rows", 0)?;
    if rows > 255 {
        return Err("--rows must be 0-255".into());
    }
    let redundancy: u32 = num(&o, "redundancy", 25)?;
    let center: f64 = num(&o, "center", DEFAULT_CENTER_HZ)?;
    let rate: u32 = num(&o, "rate", 48000)?;
    let parts: Vec<Vec<u8>> =
        files.iter().map(|f| std::fs::read(f).map_err(|e| format!("{f}: {e}"))).collect::<Result<_, _>>()?;
    let (w, h0) = webp_size(&parts[0])?;
    let height = if rows > 0 { (rows as usize * parts.len()).min(u16::MAX as usize) as u16 } else { h0 };
    let sizes: Vec<usize> = parts.iter().map(|p| p.len()).collect();
    let airtime = api::estimate_airtime(&sizes, profile.id, redundancy.min(255) as u8)?;
    let pcm = api::build_broadcast(&parts, call, profile.id, w, height, rows as u8, redundancy.min(255) as u8, center, rate)?;
    write_wav(out, &pcm, rate)?;
    println!(
        "wrote {out}: {} parts, {} bytes, profile {}, airtime {:.1} s ({:.2} min), {} samples at {rate} Hz",
        parts.len(),
        sizes.iter().sum::<usize>(),
        profile.name,
        airtime,
        airtime / 60.0,
        pcm.len()
    );
    Ok(0)
}

// ------------------------------------------------------------------------------ WAV reading
struct WavReader {
    r: BufReader<File>,
    rate: u32,
    channels: usize,
    bits: u16,
    float: bool,
    remaining: u64,
}

impl WavReader {
    fn open(path: &Path) -> Result<WavReader, String> {
        let name = path.display();
        let mut r = BufReader::with_capacity(1 << 20, File::open(path).map_err(|e| format!("{name}: {e}"))?);
        let mut h = [0u8; 12];
        r.read_exact(&mut h).map_err(|e| format!("{name}: {e}"))?;
        if &h[0..4] != b"RIFF" || &h[8..12] != b"WAVE" {
            return Err(format!("{name}: not a WAV file"));
        }
        let (mut rate, mut channels, mut bits, mut float) = (0u32, 0usize, 0u16, false);
        loop {
            let mut ch = [0u8; 8];
            r.read_exact(&mut ch).map_err(|_| format!("{name}: no data chunk"))?;
            let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
            match &ch[0..4] {
                b"fmt " => {
                    let mut f = vec![0u8; size as usize];
                    r.read_exact(&mut f).map_err(|e| format!("{name}: {e}"))?;
                    if f.len() < 16 {
                        return Err(format!("{name}: short fmt chunk"));
                    }
                    let mut tag = u16::from_le_bytes([f[0], f[1]]);
                    if tag == 0xFFFE && f.len() >= 26 {
                        tag = u16::from_le_bytes([f[24], f[25]]);
                    }
                    channels = u16::from_le_bytes([f[2], f[3]]) as usize;
                    rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                    bits = u16::from_le_bytes([f[14], f[15]]);
                    float = tag == 3;
                    if tag != 1 && tag != 3 {
                        return Err(format!("{name}: unsupported WAV format tag {tag}"));
                    }
                    if size & 1 == 1 {
                        r.seek(SeekFrom::Current(1)).map_err(|e| e.to_string())?;
                    }
                }
                b"data" => {
                    if rate == 0 || channels == 0 {
                        return Err(format!("{name}: data before fmt"));
                    }
                    let ok = if float { bits == 32 || bits == 64 } else { matches!(bits, 8 | 16 | 24 | 32) };
                    if !ok {
                        return Err(format!("{name}: unsupported sample format ({bits} bit{})", if float { " float" } else { "" }));
                    }
                    let file_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(u64::MAX);
                    let pos = r.stream_position().map_err(|e| e.to_string())?;
                    let avail = file_len.saturating_sub(pos);
                    return Ok(WavReader { r, rate, channels, bits, float, remaining: size.min(avail) });
                }
                _ => {
                    r.seek(SeekFrom::Current((size + (size & 1)) as i64)).map_err(|e| e.to_string())?;
                }
            }
        }
    }

    /// Next up to `frames` sample frames, channel 0 only, as floats in -1..1; None at the end.
    fn read_block(&mut self, frames: usize) -> Option<Vec<f64>> {
        let bps = (self.bits / 8) as usize;
        let fsz = bps * self.channels;
        let want = ((frames * fsz) as u64).min(self.remaining) as usize / fsz * fsz;
        if want == 0 {
            return None;
        }
        let mut buf = vec![0u8; want];
        self.r.read_exact(&mut buf).ok()?;
        self.remaining -= want as u64;
        let v = buf
            .chunks_exact(fsz)
            .map(|f| {
                let s = &f[..bps];
                match (self.float, self.bits) {
                    (true, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
                    (true, _) => f64::from_le_bytes(s.try_into().unwrap()),
                    (false, 8) => (s[0] as f64 - 128.0) / 128.0,
                    (false, 16) => i16::from_le_bytes([s[0], s[1]]) as f64 / 32768.0,
                    (false, 24) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f64 / 8388608.0,
                    (false, _) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64 / 2147483648.0,
                }
            })
            .collect();
        Some(v)
    }
}

// ------------------------------------------------------------------------------ rx
struct Tally {
    frames: usize,
    ok_codewords: usize,
    pictures: usize,
    out_dir: Option<PathBuf>,
}

fn report(events: &[ApiEvent], t: &mut Tally) -> Result<(), String> {
    for e in events {
        match e {
            ApiEvent::Frame { start, ok, codewords, snr_db, .. } => {
                t.frames += 1;
                t.ok_codewords += ok;
                println!("FRAME {start} {ok} {codewords} {snr_db}");
            }
            ApiEvent::Header { from, to, tid, w, h, length, strip_index, strip_count, profile_name, .. } => {
                println!("header: {from} -> {to}, id {tid}, {w}x{h}, {length} bytes, {profile_name}, strip {strip_index}/{strip_count}");
            }
            ApiEvent::Conflict { tid, calls } => println!("conflict: id {tid} {} / {}", calls[0], calls[1]),
            ApiEvent::Complete { from, tid, base_tid, strip_index, strip_count, webp_b64, .. } => {
                let webp = base64::engine::general_purpose::STANDARD.decode(webp_b64).map_err(|e| e.to_string())?;
                t.pictures += 1;
                let mut file = String::from("-");
                if let Some(dir) = &t.out_dir {
                    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    let name = if *strip_count > 0 {
                        format!("{from}_{base_tid}_strip{strip_index}of{strip_count}.webp")
                    } else {
                        format!("{from}_{tid}.webp")
                    };
                    let p = dir.join(&name);
                    std::fs::write(&p, &webp).map_err(|e| format!("{}: {e}", p.display()))?;
                    file = name;
                }
                println!("PICTURE {tid} {base_tid} {strip_index} {strip_count} {} {file}", webp.len());
            }
            ApiEvent::Progress { .. } => {}
        }
    }
    Ok(())
}

fn cmd_rx(args: &[String]) -> Result<i32, String> {
    let (files, o) = parse(args, &["center", "out"])?;
    if files.len() != 1 {
        return Err("rx needs exactly one WAV file".into());
    }
    let center: f64 = num(&o, "center", DEFAULT_CENTER_HZ)?;
    let mut t = Tally { frames: 0, ok_codewords: 0, pictures: 0, out_dir: o.get("out").map(PathBuf::from) };
    let mut wav = WavReader::open(Path::new(&files[0]))?;
    let rate = wav.rate;
    if rate % 8000 == 0 && rate <= 192_000 {
        // the app's path: block-wise int16 through the streaming decimator
        let mut rx = Receiver::new(rate, center)?;
        let block = (rate / 10) as usize; // 100 ms
        while let Some(b) = wav.read_block(block) {
            let pcm: Vec<i16> = b.iter().map(|v| (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16).collect();
            report(&rx.feed(&pcm), &mut t)?;
        }
        report(&rx.flush(), &mut t)?;
    } else {
        // any other rate: resample the whole file to 8 kHz like Python's `rx`
        let mut x = Vec::new();
        while let Some(b) = wav.read_block(1 << 16) {
            x.extend(b.iter().map(|&v| v as f32 as f64));
        }
        let y = to_modem_rate(&x, rate);
        let mut rx = Receiver::new(8000, center)?;
        for ch in y.chunks(8000) {
            report(&rx.feed_modem_rate(ch), &mut t)?;
        }
        report(&rx.flush(), &mut t)?;
    }
    println!("SUMMARY frames={} codewords_ok={} pictures={}", t.frames, t.ok_codewords, t.pictures);
    Ok(if t.pictures > 0 { 0 } else { 2 })
}
