//! The waterfall strip under the top bar: 0-4 kHz, newest row at the top, the modem band
//! (centre ± 200 Hz, 16 carriers × 25 Hz) and its centre marked, as the phone's
//! `Waterfall.kt` (same colour map), with the last decoded sender and offset as a label.
use std::collections::VecDeque;

use eframe::egui::{self, Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, TextureHandle, Vec2};

use crate::theme;

/// Spectrum bins per row (`hfcore::api::SPECTRUM_BINS`), 0-4000 Hz.
pub const BINS: usize = 256;
pub const MAX_HZ: f64 = 4000.0;
/// Rows kept (about 20 s at 8 kHz / 1024-sample hops).
pub const ROWS: usize = 160;
/// Half the signal width: 16 carriers × 25 Hz.
pub const PASSBAND_HALF_HZ: f64 = 200.0;
pub const STRIP_HEIGHT: f32 = 150.0;

/// Byte (-100..0 dB -> 0..255) to colour: Android's `PALETTE` (dark blue, red, yellow),
/// stretching about -80..-13 dB over the ramp.
pub fn colour(b: u8) -> Color32 {
    let t = ((f64::from(b) - 50.0) / 170.0).clamp(0.0, 1.0);
    let r = (255.0 * (2.0 * t).min(1.0)) as i32;
    let g = (255.0 * (2.0 * t - 1.0).max(0.0)) as i32;
    let bl = ((255.0 * (1.0 - 2.0 * t).max(0.0) * 0.6 + if t > 0.0 { 40.0 } else { 0.0 }) as i32).min(255);
    Color32::from_rgb(r as u8, g as u8, bl as u8)
}

/// x of `hz` in a strip `width` wide starting at `left`.
pub fn freq_to_x(hz: f64, left: f32, width: f32) -> f32 {
    left + (hz.clamp(0.0, MAX_HZ) / MAX_HZ) as f32 * width
}

pub struct Waterfall {
    rows: VecDeque<Vec<u8>>,
    palette: [Color32; 256],
    texture: Option<TextureHandle>,
    dirty: bool,
}

impl Default for Waterfall {
    fn default() -> Self {
        Waterfall { rows: VecDeque::new(), palette: std::array::from_fn(|b| colour(b as u8)), texture: None, dirty: true }
    }
}

impl Waterfall {
    pub fn push_rows(&mut self, rows: impl IntoIterator<Item = Vec<u8>>) {
        for r in rows {
            if r.len() == BINS {
                self.rows.push_front(r);
                self.dirty = true;
            }
        }
        self.rows.truncate(ROWS);
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.dirty = true;
    }

    fn image(&self) -> ColorImage {
        let mut px = vec![Color32::BLACK; BINS * ROWS];
        for (y, row) in self.rows.iter().enumerate() {
            for (x, b) in row.iter().enumerate() {
                px[y * BINS + x] = self.palette[*b as usize];
            }
        }
        ColorImage::new([BINS, ROWS], px)
    }

    /// Draw the strip and its frequency scale. `label`: the text in the band (sender and
    /// offset of the last decode, else the centre and width).
    pub fn show(&mut self, ui: &mut egui::Ui, center_hz: f64, label: &str, off_text: Option<&str>) {
        if self.dirty || self.texture.is_none() {
            let img = self.image();
            match &mut self.texture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ui.ctx().load_texture("waterfall", img, egui::TextureOptions::LINEAR)),
            }
            self.dirty = false;
        }
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, STRIP_HEIGHT), Sense::hover());
        let r = CornerRadius::same(theme::R_MEDIUM);
        if let Some(t) = &self.texture {
            egui::Image::from_texture((t.id(), rect.size())).corner_radius(r).paint_at(ui, rect);
        }
        let p = ui.painter_at(rect);
        let (lo, hi) = (center_hz - PASSBAND_HALF_HZ, center_hz + PASSBAND_HALF_HZ);
        let (x_lo, x_hi, x_c) =
            (freq_to_x(lo, rect.left(), width), freq_to_x(hi, rect.left(), width), freq_to_x(center_hz, rect.left(), width));
        let band = Rect::from_x_y_ranges(x_lo..=x_hi, rect.y_range());
        p.rect_filled(band, 0.0, Color32::from_white_alpha(26));
        let edge = Stroke::new(1.0, Color32::from_white_alpha(230));
        p.line_segment([Pos2::new(x_lo, rect.top()), Pos2::new(x_lo, rect.bottom())], edge);
        p.line_segment([Pos2::new(x_hi, rect.top()), Pos2::new(x_hi, rect.bottom())], edge);
        p.extend(Shape::dashed_line(
            &[Pos2::new(x_c, rect.top()), Pos2::new(x_c, rect.bottom())],
            Stroke::new(1.0, Color32::from_white_alpha(153)),
            6.0,
            6.0,
        ));
        let font = FontId::proportional(12.0);
        let galley = p.layout_no_wrap(label.to_string(), font.clone(), theme::TEXT);
        let at = Pos2::new((x_lo + 8.0).min(rect.right() - galley.size().x - 16.0), rect.top() + 8.0);
        let bg = Rect::from_min_size(at, galley.size() + Vec2::new(16.0, 4.0));
        p.rect_filled(bg, 6.0, Color32::from_rgba_unmultiplied(18, 20, 25, 191));
        p.galley(at + Vec2::new(8.0, 2.0), galley, theme::TEXT);
        if let Some(t) = off_text {
            p.text(rect.center(), egui::Align2::CENTER_CENTER, t, FontId::proportional(13.0), theme::MUTED);
        }
        ui.painter().rect_stroke(rect, r, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);

        // scale: 0 1000 2000 3000 4000 Hz
        let (scale, _) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
        let mono = theme::mono(12.0);
        for (i, t) in ["0", "1000", "2000", "3000", "4000 Hz"].iter().enumerate() {
            let x = scale.left() + 2.0 + (scale.width() - 4.0) * i as f32 / 4.0;
            let align = match i {
                0 => egui::Align2::LEFT_TOP,
                4 => egui::Align2::RIGHT_TOP,
                _ => egui::Align2::CENTER_TOP,
            };
            ui.painter().text(Pos2::new(x, scale.top() + 4.0), align, *t, mono.clone(), theme::MUTED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_map_matches_android() {
        // Waterfall.kt: below 50 = dark blue (0, 0, 153); the top = yellow-white (255, 255, 40)
        assert_eq!(colour(0), Color32::from_rgb(0, 0, 153));
        assert_eq!(colour(50), Color32::from_rgb(0, 0, 153));
        assert_eq!(colour(255), Color32::from_rgb(255, 255, 40));
        // t = 0.5 at 135: full red, no green, blue only the +40
        assert_eq!(colour(135), Color32::from_rgb(255, 0, 40));
        // t = 0.25 at 92.5 -> 93: t = 43/170
        let t = 43.0f64 / 170.0;
        let want = Color32::from_rgb((255.0 * 2.0 * t) as u8, 0, ((255.0 * (1.0 - 2.0 * t) * 0.6) + 40.0) as u8);
        assert_eq!(colour(93), want);
    }

    #[test]
    fn rows_are_newest_first_and_bounded() {
        let mut w = Waterfall::default();
        w.push_rows((0..(ROWS + 10)).map(|i| vec![i as u8; BINS]));
        w.push_rows([vec![1u8; 3]]); // wrong length: ignored
        assert_eq!(w.rows.len(), ROWS);
        assert_eq!(w.rows[0][0], (ROWS + 9) as u8);
    }

    #[test]
    fn band_markers_scale_to_4_khz() {
        assert_eq!(freq_to_x(2000.0, 10.0, 400.0), 210.0);
        assert_eq!(freq_to_x(5000.0, 0.0, 400.0), 400.0);
    }
}
