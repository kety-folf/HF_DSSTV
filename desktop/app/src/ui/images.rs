//! Pictures for the tabs, made off the UI thread: a job reads (and scales) a picture on its own
//! thread and sends back an `egui::ColorImage`; the UI only turns it into a texture.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::mpsc::Sender;

use eframe::egui::ColorImage;
use image::imageops::{self, FilterType};
use image::RgbImage;

/// `img` as egui pixels.
pub fn color_image(img: &RgbImage) -> ColorImage {
    ColorImage::from_rgb([img.width() as usize, img.height() as usize], img.as_raw())
}

/// `img` scaled down (aspect kept) to fit `max_w` x `max_h`; never scaled up.
pub fn fit_within(img: &RgbImage, max_w: u32, max_h: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || (w <= max_w && h <= max_h) {
        return img.clone();
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    let (nw, nh) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
    imageops::resize(img, nw, nh, FilterType::Triangle)
}

/// Read a saved picture and scale it to fit `max` (a received PNG: any file, never trusted).
pub fn load_scaled(path: &Path, max: (u32, u32)) -> Result<ColorImage, String> {
    let img = hfstation::picture::load_image(path)?;
    Ok(color_image(&fit_within(&img, max.0, max.1)))
}

/// Run `f` on a named thread; its result (a panic becomes an error) goes to `tx` with `key`.
/// `false` if the thread could not be started (nothing will arrive).
pub fn spawn<K, T>(name: &str, tx: Sender<(K, Result<T, String>)>, key: K, f: impl FnOnce() -> Result<T, String> + Send + 'static) -> bool
where
    K: Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let r = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err("internal error while working on the picture".into()));
            let _ = tx.send((key, r));
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_the_aspect_and_never_enlarges() {
        let big = RgbImage::new(640, 480);
        assert_eq!(fit_within(&big, 160, 160).dimensions(), (160, 120));
        let small = RgbImage::new(100, 50);
        assert_eq!(fit_within(&small, 160, 160).dimensions(), (100, 50));
    }
}
