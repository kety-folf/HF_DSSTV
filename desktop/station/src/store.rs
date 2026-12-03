//! Saving received pictures: file names and JSON sidecar (port of `picture/store.py` and
//! `save_strip_picture` of `picture/strips.py`).
//!
//! For a picture from `from_call` with transfer id `tid` the stem is
//! `<from_call with / replaced by ->_<tid>` (`_2`, `_3`, ... appended when that name is
//! taken: nothing is overwritten); files are `<stem>.webp` (the raw received bytes, always
//! written), `<stem>.png` (when the bytes decode) and `<stem>.json` (the sidecar).
//! Received data may be anything: functions return errors, never panic.
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use hfcore::picture::strips::StripStatus;
use hfcore::picture::transfer::ImageHeader;
use image::{imageops, RgbImage};
use serde_json::{json, Map, Value};

use crate::picture::{decode_webp, MAX_DECODE_PIXELS};

const SUFFIXES: [&str; 3] = [".webp", ".png", ".json"];

pub fn picture_stem(from: &str, tid: u8) -> String {
    format!("{}_{}", from.replace('/', "-"), tid)
}

/// `stem` if none of its picture files exist in `dir`, else the first free `stem_2`, `stem_3`, ...
pub fn free_stem(dir: &Path, stem: &str) -> String {
    let mut cand = stem.to_string();
    let mut n = 1u32;
    while SUFFIXES.iter().any(|s| dir.join(format!("{cand}{s}")).exists()) {
        n += 1;
        cand = format!("{stem}_{n}");
    }
    cand
}

/// A stem must stay a plain file name inside the output directory.
fn check_stem(stem: &str) -> io::Result<()> {
    let dots_only = stem.split(['/', '\\']).all(|s| s.is_empty() || s == "." || s == "..");
    if dots_only || stem.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsafe file name {stem:?}")));
    }
    Ok(())
}

/// ISO-8601 UTC to the second with `+00:00`, like Python's `isoformat(timespec="seconds")`.
fn utc_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn opt_f64(v: Option<f64>) -> Value {
    v.map_or(Value::Null, |x| json!(x))
}

fn write_json(path: &Path, meta: Map<String, Value>) -> io::Result<()> {
    let text = serde_json::to_string_pretty(&Value::Object(meta)).map_err(io::Error::other)?;
    std::fs::write(path, text)
}

/// Decode received image bytes and save as PNG. `Ok(false)` when the bytes do not decode.
fn save_png(webp: &[u8], path: &Path) -> io::Result<bool> {
    match decode_webp(webp) {
        None => Ok(false),
        Some(img) => {
            img.save_with_format(path, image::ImageFormat::Png).map_err(io::Error::other)?;
            Ok(true)
        }
    }
}

/// Write `<stem>.webp`, `<stem>.png` (if it decodes) and `<stem>.json`. Returns the PNG path
/// and whether the bytes decoded. `freq_hz` (the rig's dial frequency) is added to the sidecar
/// only when known.
pub fn save_received_picture(
    dir: &Path,
    header: &ImageHeader,
    webp: &[u8],
    mean_snr_db: Option<f64>,
    freq_offset_hz: Option<f64>,
    freq_hz: Option<f64>,
) -> io::Result<(PathBuf, bool)> {
    let base = picture_stem(&header.from_call, header.transfer_id);
    check_stem(&base)?;
    std::fs::create_dir_all(dir)?;
    let stem = free_stem(dir, &base);
    let profile = hfcore::modem::params::profile_by_id(header.profile_id).map(|p| p.name);
    let mut meta = Map::new();
    meta.insert("from_call".into(), json!(header.from_call));
    meta.insert("to_call".into(), json!(header.to_call));
    meta.insert("transfer_id".into(), json!(header.transfer_id));
    meta.insert("profile".into(), profile.map_or(Value::Null, |n| json!(n)));
    meta.insert("width".into(), json!(header.width));
    meta.insert("height".into(), json!(header.height));
    meta.insert("bytes".into(), json!(webp.len()));
    meta.insert("mean_snr_db".into(), opt_f64(mean_snr_db));
    meta.insert("freq_offset_hz".into(), opt_f64(freq_offset_hz));
    meta.insert("received_utc".into(), json!(utc_now()));
    if let Some(f) = freq_hz {
        meta.insert("freq_hz".into(), json!(f));
    }
    std::fs::write(dir.join(format!("{stem}.webp")), webp)?;
    let png = dir.join(format!("{stem}.png"));
    let ok = save_png(webp, &png)?;
    meta.insert("png".into(), if ok { json!(format!("{stem}.png")) } else { Value::Null });
    write_json(&dir.join(format!("{stem}.json")), meta)?;
    Ok((png, ok))
}

fn strip_dims(status: &StripStatus) -> Option<(u32, u32)> {
    let (w, h) = (status.width as u32, status.count as u32 * status.rows as u32);
    (w > 0 && h > 0 && (w as u64) * (h as u64) <= MAX_DECODE_PIXELS).then_some((w, h))
}

/// The picture so far: missing and undecodable bands stay black; bands are clipped to the
/// canvas. `band(i)` returns the received WebP bytes of band `i`. A status with no valid or
/// absurd size (over [`MAX_DECODE_PIXELS`]) renders as a 1x1 black image.
pub fn render_strips<'a>(status: &StripStatus, band: impl Fn(u8) -> Option<&'a [u8]>) -> RgbImage {
    let Some((w, h)) = strip_dims(status) else { return RgbImage::new(1, 1) };
    let mut canvas = RgbImage::new(w, h);
    for &idx in &status.received {
        let Some(img) = band(idx).and_then(decode_webp) else { continue };
        imageops::replace(&mut canvas, &img, 0, idx as i64 * status.rows as i64);
    }
    canvas
}

/// Save one newly received band and rewrite the picture so far: `<stem>_sNN.webp` (the band),
/// `<stem>.png` (picture so far) and `<stem>.json` (received/missing bands). Returns the PNG
/// path. The same `stem` is reused for every band of one picture.
#[allow(clippy::too_many_arguments)]
pub fn save_strip_picture<'a>(
    dir: &Path,
    status: &StripStatus,
    stem: &str,
    band_index: u8,
    band_webp: &[u8],
    band: impl Fn(u8) -> Option<&'a [u8]>,
    mean_snr_db: Option<f64>,
    freq_offset_hz: Option<f64>,
    freq_hz: Option<f64>,
) -> io::Result<PathBuf> {
    check_stem(stem)?;
    if strip_dims(status).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "strip picture size out of range"));
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(format!("{stem}_s{band_index:02}.webp")), band_webp)?;
    let png = dir.join(format!("{stem}.png"));
    render_strips(status, band)
        .save_with_format(&png, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    let mut meta = Map::new();
    meta.insert("from_call".into(), json!(status.from_call));
    meta.insert("base_transfer_id".into(), json!(status.base_tid));
    meta.insert("width".into(), json!(status.width));
    meta.insert("height".into(), json!(status.count as u32 * status.rows as u32));
    meta.insert("strip_rows".into(), json!(status.rows));
    meta.insert("strips".into(), json!(status.count));
    meta.insert("received".into(), json!(status.received));
    meta.insert("missing".into(), json!(status.missing));
    meta.insert("complete".into(), json!(status.complete));
    meta.insert("mean_snr_db".into(), opt_f64(mean_snr_db));
    meta.insert("freq_offset_hz".into(), opt_f64(freq_offset_hz));
    meta.insert("received_utc".into(), json!(utc_now()));
    if let Some(f) = freq_hz {
        meta.insert("freq_hz".into(), json!(f));
    }
    write_json(&dir.join(format!("{stem}.json")), meta)?;
    Ok(png)
}
