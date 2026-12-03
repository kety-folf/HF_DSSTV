//! Picture preparation: loading, size presets, WebP compression, strip encoding
//! (port of `hf_dsstv/picture/compress.py` and the encode side of `strips.py`).
//!
//! No thumbnail is sent on air; the gallery scales saved pictures down in memory.
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage};
use webp::{BitstreamFeatures, Decoder, Encoder, PixelLayout, WebPConfig};

/// Largest size kept by [`SizePreset::Original`].
pub const MAX_ORIGINAL: (u32, u32) = (640, 496);
/// Rows per strip (band) of a striped picture.
pub const STRIP_ROWS: u32 = 16;
/// Largest picture [`decode_webp`] will allocate (received data is untrusted).
pub const MAX_DECODE_PIXELS: u64 = 8_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizePreset {
    Small,
    Qvga,
    Vga,
    Original,
}

impl SizePreset {
    /// Target canvas of a fixed preset; `None` for `Original`.
    pub fn dims(self) -> Option<(u32, u32)> {
        match self {
            SizePreset::Small => Some((160, 120)),
            SizePreset::Qvga => Some((320, 240)),
            SizePreset::Vga => Some((640, 480)),
            SizePreset::Original => None,
        }
    }
}

/// Composite one RGBA pixel over black (what PIL's `alpha_composite` onto an opaque black does).
fn over_black(c: u8, a: u8) -> u8 {
    ((c as u32 * a as u32 + 127) / 255) as u8
}

fn flatten(rgba: &image::RgbaImage, ignore_zero_alpha: bool) -> RgbImage {
    // MMSSTV's 32-bit BMPs often carry an all-zero alpha channel: ignored, as in Python.
    let all_zero = ignore_zero_alpha && rgba.pixels().all(|p| p.0[3] == 0);
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, a] = p.0;
        *o = if all_zero { Rgb([r, g, b]) } else { Rgb([over_black(r, a), over_black(g, a), over_black(b, a)]) };
    }
    out
}

/// PNG colour type 3 (palette) in the IHDR: Python treats palette images as "P" mode, which
/// is composited even when every pixel is transparent.
fn is_palette_png(bytes: &[u8]) -> bool {
    bytes.len() > 25 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes[25] == 3
}

/// Load any supported image as upright RGB (EXIF orientation applied). Transparency is
/// composited onto black, except an all-zero alpha channel on an RGBA image, which is ignored.
pub fn load_image(p: &Path) -> Result<RgbImage, String> {
    let bytes = std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    catch_unwind(AssertUnwindSafe(|| load_bytes(&bytes))).unwrap_or_else(|_| Err("image decoder failed".into()))
}

/// Largest user-chosen WebP loaded (a phone photo is ~12 Mpixel). Received pictures use the
/// much smaller [`MAX_DECODE_PIXELS`] as a safety bound for untrusted on-air data (legitimate senders produce at most 640x496).
pub const MAX_LOAD_PIXELS: u64 = 100_000_000;

/// EXIF orientation of a WebP file: the RIFF `EXIF` chunk (TIFF data, optionally prefixed
/// with `Exif\0\0`).
fn webp_orientation(bytes: &[u8]) -> image::metadata::Orientation {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(bytes.len());
        if &bytes[pos..pos + 4] == b"EXIF" {
            let data = &bytes[start..end];
            let data = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
            return image::metadata::Orientation::from_exif_chunk(data)
                .unwrap_or(image::metadata::Orientation::NoTransforms);
        }
        pos = start.saturating_add(size).saturating_add(size & 1);
    }
    image::metadata::Orientation::NoTransforms
}

/// Frame 0 of an animated WebP composited on its canvas (what PIL gives), RGBA. Only one
/// `WebPAnimDecoderGetNext` call is made: a corrupt frame fails (or is skipped by libwebp) and
/// never loops, and only one canvas-sized buffer exists (the caller capped `w * h`).
fn webp_first_frame(bytes: &[u8], w: u32, h: u32) -> Result<image::RgbaImage, String> {
    use libwebp_sys as sys;
    struct Dec(*mut sys::WebPAnimDecoder);
    impl Drop for Dec {
        fn drop(&mut self) {
            // SAFETY: the pointer came from WebPAnimDecoderNew and is deleted exactly once.
            unsafe { sys::WebPAnimDecoderDelete(self.0) }
        }
    }
    // SAFETY: `data` outlives the decoder; libwebp copies nothing it does not own, and every
    // returned pointer is checked before use. The frame buffer is owned by the decoder and is
    // copied out before the guard drops.
    unsafe {
        let mut opts: sys::WebPAnimDecoderOptions = std::mem::zeroed();
        if sys::WebPAnimDecoderOptionsInit(&mut opts) == 0 {
            return Err("WebP animation init failed".into());
        }
        opts.color_mode = sys::WEBP_CSP_MODE::MODE_RGBA;
        opts.use_threads = 0;
        let data = sys::WebPData { bytes: bytes.as_ptr(), size: bytes.len() };
        let ptr = sys::WebPAnimDecoderNew(&data, &opts);
        if ptr.is_null() {
            return Err("animated WebP is not valid".into());
        }
        let dec = Dec(ptr);
        let mut info: sys::WebPAnimInfo = std::mem::zeroed();
        if sys::WebPAnimDecoderGetInfo(dec.0, &mut info) == 0 || info.canvas_width != w || info.canvas_height != h {
            return Err("animated WebP has inconsistent size".into());
        }
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut ts: std::os::raw::c_int = 0;
        if sys::WebPAnimDecoderGetNext(dec.0, &mut buf, &mut ts) == 0 || buf.is_null() {
            return Err("animated WebP frame 0 does not decode".into());
        }
        let len = w as usize * h as usize * 4;
        let rgba = std::slice::from_raw_parts(buf, len).to_vec();
        image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| "WebP size mismatch".to_string())
    }
}
/// WebP files (the picker offers `*.webp`): libwebp; EXIF orientation applied, alpha handled
/// like any RGBA image, animated files give frame 0 (as PIL does).
fn load_webp(bytes: &[u8]) -> Result<RgbImage, String> {
    let f = BitstreamFeatures::new(bytes).ok_or("not a valid WebP file")?;
    if f.width() as u64 * f.height() as u64 > MAX_LOAD_PIXELS {
        return Err("WebP picture too large".into());
    }
    let mut img = if f.has_animation() {
        DynamicImage::ImageRgba8(webp_first_frame(bytes, f.width(), f.height())?)
    } else {
        let d = Decoder::new(bytes).decode().ok_or("WebP decode failed")?;
        let (w, h) = (d.width(), d.height());
        let data: &[u8] = &d;
        match d.layout() {
            PixelLayout::Rgb => DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, data.to_vec()).ok_or("WebP size mismatch")?),
            PixelLayout::Rgba => {
                DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, h, data.to_vec()).ok_or("WebP size mismatch")?)
            }
        }
    };
    img.apply_orientation(webp_orientation(bytes));
    Ok(match img {
        DynamicImage::ImageRgba8(a) => flatten(&a, true),
        other => other.to_rgb8(),
    })
}
fn load_bytes(bytes: &[u8]) -> Result<RgbImage, String> {
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return load_webp(bytes);
    }
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
    let palette = is_palette_png(bytes);
    Ok(match img {
        DynamicImage::ImageRgba8(_) | DynamicImage::ImageRgba16(_) | DynamicImage::ImageRgba32F(_) => {
            flatten(&img.to_rgba8(), !palette)
        }
        DynamicImage::ImageLumaA8(_) | DynamicImage::ImageLumaA16(_) => flatten(&img.to_rgba8(), false),
        other => other.to_rgb8(),
    })
}

fn fit(img: &RgbImage, bw: u32, bh: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }
    let scale = (bw as f64 / w as f64).min(bh as f64 / h as f64);
    // Python's round() is half-to-even.
    let dim = |v: u32, b: u32| ((v as f64 * scale).round_ties_even() as u32).clamp(1, b);
    let (nw, nh) = (dim(w, bw), dim(h, bh));
    if (nw, nh) == (w, h) {
        return img.clone();
    }
    imageops::resize(img, nw, nh, FilterType::Lanczos3)
}

/// Scale to the preset (aspect kept, black padding) or, for `Original`, only shrink to
/// [`MAX_ORIGINAL`].
pub fn prepare_image(img: &RgbImage, p: SizePreset) -> RgbImage {
    match p.dims() {
        None => {
            if img.width() <= MAX_ORIGINAL.0 && img.height() <= MAX_ORIGINAL.1 {
                img.clone()
            } else {
                fit(img, MAX_ORIGINAL.0, MAX_ORIGINAL.1)
            }
        }
        Some((bw, bh)) => {
            let fitted = fit(img, bw, bh);
            let mut canvas = RgbImage::new(bw, bh);
            let x = ((bw - fitted.width().min(bw)) / 2) as i64;
            let y = ((bh - fitted.height().min(bh)) / 2) as i64;
            imageops::replace(&mut canvas, &fitted, x, y);
            canvas
        }
    }
}

/// Lossy WebP, libwebp method 6. `quality` is clamped to 1..=100 (Python raises). An image
/// libwebp cannot encode (zero or over 16383 pixels a side) gives an empty Vec.
pub fn compress_webp(img: &RgbImage, quality: u8) -> Vec<u8> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let Ok(mut config) = WebPConfig::new() else { return Vec::new() };
    config.lossless = 0;
    config.quality = quality.clamp(1, 100) as f32;
    config.method = 6;
    let encoder = Encoder::new(img.as_raw(), PixelLayout::Rgb, w, h);
    match encoder.encode_advanced(&config) {
        Ok(mem) => mem.to_vec(),
        Err(_) => Vec::new(),
    }
}

/// Decode WebP bytes (received data: anything) to RGB; alpha is dropped like Python's
/// `convert("RGB")`. `None` for undecodable, animated or oversized (> [`MAX_DECODE_PIXELS`]) data.
pub fn decode_webp(bytes: &[u8]) -> Option<RgbImage> {
    catch_unwind(AssertUnwindSafe(|| {
        let f = BitstreamFeatures::new(bytes)?;
        if f.has_animation() || f.width() as u64 * f.height() as u64 > MAX_DECODE_PIXELS {
            return None;
        }
        let img = Decoder::new(bytes).decode()?;
        let (w, h) = (img.width(), img.height());
        let data: &[u8] = &img;
        match img.layout() {
            PixelLayout::Rgb => RgbImage::from_raw(w, h, data.to_vec()),
            PixelLayout::Rgba => {
                let rgb: Vec<u8> = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
                RgbImage::from_raw(w, h, rgb)
            }
        }
    }))
    .ok()
    .flatten()
}

/// `img` padded at the bottom with black to a whole number of bands. `rows == 0` returns it
/// unchanged (Python raises).
pub fn pad_to_strips(img: &RgbImage, rows: u32) -> RgbImage {
    if rows == 0 || img.height() == 0 {
        return img.clone();
    }
    let h = img.height().div_ceil(rows) * rows;
    if h == img.height() {
        return img.clone();
    }
    let mut canvas = RgbImage::new(img.width(), h);
    imageops::replace(&mut canvas, img, 0, 0);
    canvas
}

/// WebP bytes for each band, top to bottom. Empty for `rows == 0` or an empty image.
pub fn encode_strips(img: &RgbImage, quality: u8, rows: u32) -> Vec<Vec<u8>> {
    if rows == 0 || img.height() == 0 || img.width() == 0 {
        return Vec::new();
    }
    let padded = pad_to_strips(img, rows);
    (0..padded.height())
        .step_by(rows as usize)
        .map(|y| compress_webp(&imageops::crop_imm(&padded, 0, y, padded.width(), rows).to_image(), quality))
        .collect()
}
