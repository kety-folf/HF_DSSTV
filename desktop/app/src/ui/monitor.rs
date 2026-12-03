//! The Monitor window (Python `ui/monitor.py`, laid out as the mockup's Monitor artboard): its
//! own viewport titled "HF DSSTV monitor", so it can sit on a second screen. A large waterfall
//! with a marker line per decoded frame, the constellation of the last frame's cells with the
//! mode's ideal points, the frame's SNR, offset, profile and codewords, and speed and contrast
//! controls. Whether it is open is kept in `desktop_ui.json` (never `state.json`).
use std::collections::VecDeque;

use eframe::egui::{self, Color32, ColorImage, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Shape, Stroke, TextureHandle, Vec2};
use hfcore::modem::mapping::map_bits;
use hfcore::modem::params::profile_by_name;

use crate::theme;
use crate::ui::waterfall::{colour, freq_to_x, BINS, PASSBAND_HALF_HZ};
use crate::worker::{FrameSeen, Snapshot};

pub const TITLE: &str = "HF DSSTV monitor";
/// Lines shown (at Fast, one line per spectrum row of 1024 samples: about 51 s).
pub const LINES: usize = 400;
/// Plot half-width for unit-amplitude equalised cells (Python `CONSTELLATION_RANGE`).
pub const CONSTELLATION_RANGE: f32 = 1.6;
/// A sender heard this soon after a frame names that frame's marker.
pub const SENDER_WINDOW_S: f64 = 5.0;
pub const DEFAULT_CONTRAST: u8 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Slow,
    Normal,
    Fast,
}

impl Speed {
    pub const ALL: [Speed; 3] = [Speed::Slow, Speed::Normal, Speed::Fast];

    /// Spectrum rows per waterfall line (the strongest of them is shown).
    pub fn rows_per_line(self) -> usize {
        match self {
            Speed::Slow => 4,
            Speed::Normal => 2,
            Speed::Fast => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Speed::Slow => "Slow",
            Speed::Normal => "Normal",
            Speed::Fast => "Fast",
        }
    }
}

/// Contrast 0..100 (50 = as the main waterfall): stretches the level around the middle of
/// the colour ramp, so weak signals stand out from the noise (or the other way round).
pub fn contrast_byte(b: u8, contrast: u8) -> u8 {
    let gain = 2f64.powf((f64::from(contrast.min(100)) - 50.0) / 25.0); // 0.25 .. 4
    (135.0 + (f64::from(b) - 135.0) * gain).round().clamp(0.0, 255.0) as u8
}

/// The ideal constellation points of a profile, from the transmitter's own mapping.
pub fn reference_points(profile: &str) -> Vec<[f32; 2]> {
    let Some(p) = profile_by_name(profile) else { return Vec::new() };
    let bpc = p.bits_per_cell;
    let labels: Vec<u8> = (0..1usize << bpc).flat_map(|n| (0..bpc).rev().map(move |i| ((n >> i) & 1) as u8)).collect();
    std::panic::catch_unwind(|| map_bits(&labels, bpc))
        .map(|z| z.iter().map(|c| [c.re as f32, c.im as f32]).collect())
        .unwrap_or_default()
}

/// Where a cell lands in a square plot `rect` (centre = origin, +imaginary up); `None`
/// outside the plot or not finite.
pub fn plot_point(c: [f32; 2], rect: Rect) -> Option<Pos2> {
    if !(c[0].is_finite() && c[1].is_finite()) {
        return None;
    }
    let x = rect.center().x + c[0] / CONSTELLATION_RANGE * rect.width() / 2.0;
    let y = rect.center().y - c[1] / CONSTELLATION_RANGE * rect.height() / 2.0;
    let p = Pos2::new(x, y);
    rect.contains(p).then_some(p)
}

/// One decoded frame on the waterfall: the spectrum row it ended on, and its label.
#[derive(Clone, Debug, PartialEq)]
struct Marker {
    row: u64,
    hms: String,
    profile: String,
    snr_db: f64,
    from: Option<String>,
    /// UI clock (seconds) when it arrived
    at: f64,
}

impl Marker {
    fn text(&self) -> String {
        let from = self.from.as_ref().map(|f| format!(" from {f}")).unwrap_or_default();
        format!("{} frame{from} · {} · {:.1} dB", self.hms, self.profile, self.snr_db)
    }
}

pub struct Monitor {
    /// newest first
    rows: VecDeque<Vec<u8>>,
    /// spectrum rows received so far (the next row's number)
    next_row: u64,
    markers: VecDeque<Marker>,
    pub speed: Speed,
    pub contrast: u8,
    texture: Option<TextureHandle>,
    dirty: bool,
    reference: (String, Vec<[f32; 2]>),
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor {
            rows: VecDeque::new(),
            next_row: 0,
            markers: VecDeque::new(),
            speed: Speed::Normal,
            contrast: DEFAULT_CONTRAST,
            texture: None,
            dirty: true,
            reference: (String::new(), Vec::new()),
        }
    }
}

impl Monitor {
    fn kept_rows() -> usize {
        LINES * Speed::Slow.rows_per_line()
    }

    pub fn push_rows(&mut self, rows: &[Vec<u8>]) {
        for r in rows.iter().filter(|r| r.len() == BINS) {
            self.rows.push_front(r.clone());
            self.next_row += 1;
            self.dirty = true;
        }
        self.rows.truncate(Self::kept_rows());
        let oldest = self.next_row.saturating_sub(Self::kept_rows() as u64);
        while self.markers.front().is_some_and(|m| m.row < oldest) {
            self.markers.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.markers.clear();
        self.dirty = true;
    }

    /// A decoded frame: a marker on the newest row (`hms`: UTC time, `now`: UI clock in s).
    /// Its rows reach the window with the next snapshot, so the marker sits at the frame's end.
    pub fn on_frame(&mut self, profile: &str, snr_db: f64, hms: &str, now: f64) {
        self.markers.push_back(Marker {
            row: self.next_row.saturating_sub(1),
            hms: hms.to_string(),
            profile: profile.to_string(),
            snr_db,
            from: None,
            at: now,
        });
    }

    /// The station named the sender of the frame just decoded: put it on that frame's marker.
    pub fn note_sender(&mut self, from: &str, now: f64) {
        if let Some(m) = self.markers.back_mut() {
            if m.from.is_none() && now - m.at <= SENDER_WINDOW_S {
                m.from = Some(from.to_string());
            }
        }
    }

    /// (line from the top, label) of each marker on screen at the current speed, newest first.
    pub fn marker_lines(&self) -> Vec<(usize, String)> {
        let newest = self.next_row.saturating_sub(1);
        let per = self.speed.rows_per_line() as u64;
        self.markers
            .iter()
            .rev()
            .filter_map(|m| {
                let line = (newest.checked_sub(m.row)? / per) as usize;
                (line < LINES).then(|| (line, m.text()))
            })
            .collect()
    }

    fn image(&self) -> ColorImage {
        let per = self.speed.rows_per_line();
        let palette: Vec<Color32> = (0..=255u8).map(|b| colour(contrast_byte(b, self.contrast))).collect();
        let mut px = vec![Color32::BLACK; BINS * LINES];
        for (line, chunk) in self.rows.iter().collect::<Vec<_>>().chunks(per).take(LINES).enumerate() {
            for x in 0..BINS {
                let b = chunk.iter().map(|r| r[x]).max().unwrap_or(0);
                px[line * BINS + x] = palette[b as usize];
            }
        }
        ColorImage::new([BINS, LINES], px)
    }

    fn reference_for(&mut self, profile: &str) -> &[[f32; 2]] {
        if self.reference.0 != profile {
            self.reference = (profile.to_string(), reference_points(profile));
        }
        &self.reference.1
    }

    // ------------------------------------------------------------ drawing
    /// The window's contents (called inside its viewport).
    pub fn show(&mut self, ui: &mut egui::Ui, snap: &Snapshot, center_hz: f64) {
        egui::Panel::top("monitor-header")
            .frame(egui::Frame::new().fill(theme::BAR).inner_margin(Margin::symmetric(18, 10)))
            .show(ui, |ui| self.header(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(18, 16))).show(ui, |ui| {
            let side = 340.0f32.min(ui.available_width() * 0.45);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let h = ui.available_height();
                let wf_w = (ui.available_width() - side - 16.0).max(200.0);
                ui.allocate_ui_with_layout(Vec2::new(wf_w, h), egui::Layout::top_down(egui::Align::Min), |ui| {
                    self.waterfall(ui, snap, center_hz);
                });
                ui.allocate_ui_with_layout(Vec2::new(side, h), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 12.0;
                    self.constellation(ui, snap.last_frame.as_ref());
                    tiles(ui, snap.last_frame.as_ref());
                });
            });
        });
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.label(RichText::new(TITLE).font(FontId::new(14.0, theme::semibold())));
            ui.label(RichText::new("separate window, can sit on a second screen").size(12.0).color(theme::MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().slider_width = 100.0;
                if ui.add(egui::Slider::new(&mut self.contrast, 0..=100).show_value(false)).changed() {
                    self.dirty = true;
                }
                ui.label(RichText::new("Contrast").size(12.0).color(theme::MUTED));
                let before = self.speed;
                egui::ComboBox::from_id_salt("monitor-speed").width(90.0).selected_text(self.speed.label()).show_ui(ui, |ui| {
                    for s in Speed::ALL {
                        ui.selectable_value(&mut self.speed, s, s.label());
                    }
                });
                if self.speed != before {
                    self.dirty = true;
                }
                ui.label(RichText::new("Speed").size(12.0).color(theme::MUTED));
            });
        });
    }

    fn waterfall(&mut self, ui: &mut egui::Ui, snap: &Snapshot, center_hz: f64) {
        if self.dirty || self.texture.is_none() {
            let img = self.image();
            match &mut self.texture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ui.ctx().load_texture("monitor-waterfall", img, egui::TextureOptions::LINEAR)),
            }
            self.dirty = false;
        }
        let width = ui.available_width();
        let height = (ui.available_height() - 22.0).max(120.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let r = CornerRadius::same(theme::R_MEDIUM);
        if let Some(t) = &self.texture {
            egui::Image::from_texture((t.id(), rect.size())).corner_radius(r).paint_at(ui, rect);
        }
        let p = ui.painter_at(rect);
        let (x_lo, x_hi, x_c) = (
            freq_to_x(center_hz - PASSBAND_HALF_HZ, rect.left(), width),
            freq_to_x(center_hz + PASSBAND_HALF_HZ, rect.left(), width),
            freq_to_x(center_hz, rect.left(), width),
        );
        let edge = Stroke::new(1.0, Color32::from_white_alpha(230));
        p.line_segment([Pos2::new(x_lo, rect.top()), Pos2::new(x_lo, rect.bottom())], edge);
        p.line_segment([Pos2::new(x_hi, rect.top()), Pos2::new(x_hi, rect.bottom())], edge);
        p.extend(Shape::dashed_line(
            &[Pos2::new(x_c, rect.top()), Pos2::new(x_c, rect.bottom())],
            Stroke::new(1.0, Color32::from_white_alpha(153)),
            6.0,
            6.0,
        ));
        // a marker line per decoded frame; labels only where they do not overlap
        let line_h = rect.height() / LINES as f32;
        let mut last_label_y = f32::NEG_INFINITY;
        for (line, text) in self.marker_lines() {
            let y = rect.top() + (line as f32 + 0.5) * line_h;
            p.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.9)));
            if y - last_label_y >= 24.0 {
                let galley = p.layout_no_wrap(text, FontId::proportional(12.0), theme::TEXT);
                let at = Pos2::new(rect.left() + 8.0, y + 4.0);
                p.rect_filled(Rect::from_min_size(at, galley.size() + Vec2::new(16.0, 4.0)), 6.0, Color32::from_rgba_unmultiplied(18, 20, 25, 204));
                p.galley(at + Vec2::new(8.0, 2.0), galley, theme::TEXT);
                last_label_y = y;
            }
        }
        if !snap.station_on {
            p.text(rect.center(), egui::Align2::CENTER_CENTER, "receiver off", FontId::proportional(13.0), theme::MUTED);
        }
        ui.painter().rect_stroke(rect, r, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
        let (scale, _) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
        for (i, t) in ["0", "1000", "2000", "3000", "4000 Hz"].iter().enumerate() {
            let x = scale.left() + 2.0 + (scale.width() - 4.0) * i as f32 / 4.0;
            let align = match i {
                0 => egui::Align2::LEFT_TOP,
                4 => egui::Align2::RIGHT_TOP,
                _ => egui::Align2::CENTER_TOP,
            };
            ui.painter().text(Pos2::new(x, scale.top() + 4.0), align, *t, theme::mono(12.0), theme::MUTED);
        }
    }

    fn constellation(&mut self, ui: &mut egui::Ui, frame: Option<&FrameSeen>) {
        let reference = frame.map(|f| self.reference_for(&f.profile).to_vec()).unwrap_or_default();
        card(ui, 10, |ui| {
            let side = ui.available_width();
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
            let p = ui.painter_at(rect);
            p.rect_filled(rect, 8.0, theme::CARD);
            let inner = rect.shrink(10.0);
            let axis = Stroke::new(1.0, theme::BORDER);
            p.line_segment([Pos2::new(inner.center().x, inner.top()), Pos2::new(inner.center().x, inner.bottom())], axis);
            p.line_segment([Pos2::new(inner.left(), inner.center().y), Pos2::new(inner.right(), inner.center().y)], axis);
            match frame {
                Some(f) => {
                    let dot = theme::ACCENT.gamma_multiply(0.8);
                    for c in &f.cells {
                        if let Some(at) = plot_point(*c, inner) {
                            p.circle_filled(at, 2.0, dot);
                        }
                    }
                    let cross = Stroke::new(2.0, Color32::WHITE);
                    for c in &reference {
                        if let Some(at) = plot_point(*c, inner) {
                            p.line_segment([at - Vec2::new(4.0, 0.0), at + Vec2::new(4.0, 0.0)], cross);
                            p.line_segment([at - Vec2::new(0.0, 4.0), at + Vec2::new(0.0, 4.0)], cross);
                        }
                    }
                    p.text(inner.left_top(), egui::Align2::LEFT_TOP, &f.profile, FontId::proportional(12.0), theme::MUTED);
                }
                None => {
                    p.text(inner.center(), egui::Align2::CENTER_CENTER, "no frame yet", FontId::proportional(13.0), theme::MUTED);
                }
            }
        });
    }
}

/// The last frame's (SNR, offset, profile, codewords) texts.
pub fn tile_texts(f: Option<&FrameSeen>) -> [String; 4] {
    match f {
        Some(f) => [
            format!("{:.1} dB", f.snr_db),
            format!("{:+.1} Hz", f.offset_hz),
            f.profile.clone(),
            format!("{} / {} OK", f.codewords_ok, f.codewords),
        ],
        None => ["—".into(), "—".into(), "—".into(), "—".into()],
    }
}

fn tiles(ui: &mut egui::Ui, f: Option<&FrameSeen>) {
    let [snr, off, profile, cw] = tile_texts(f);
    card(ui, 12, |ui| {
        let w = (ui.available_width() - 10.0) / 2.0;
        egui::Grid::new("monitor-tiles").num_columns(2).spacing(Vec2::new(10.0, 10.0)).min_col_width(w).show(ui, |ui| {
            tile(ui, "SNR", &snr, 18.0);
            tile(ui, "Offset", &off, 18.0);
            ui.end_row();
            tile(ui, "Profile", &profile, 15.0);
            tile(ui, "Codewords", &cw, 15.0);
            ui.end_row();
        });
    });
}

fn tile(ui: &mut egui::Ui, label: &str, value: &str, size: f32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(label).size(12.0).color(theme::MUTED));
        let family = if size > 16.0 { theme::bold() } else { theme::semibold() };
        ui.label(RichText::new(value).font(FontId::new(size, family)));
    });
}

fn card(ui: &mut egui::Ui, margin: i8, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::SURFACE)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(theme::R_LARGE))
        .inner_margin(Margin::same(margin))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(profile: &str, snr: f64) -> FrameSeen {
        FrameSeen { profile: profile.into(), snr_db: snr, offset_hz: 0.7, cells: vec![[0.7, 0.7]], codewords_ok: 2, codewords: 2 }
    }

    #[test]
    fn contrast_50_is_the_main_waterfall_and_more_contrast_stretches() {
        for b in [0u8, 50, 135, 200, 255] {
            assert_eq!(contrast_byte(b, 50), b);
        }
        assert!(contrast_byte(200, 100) > 200 && contrast_byte(80, 100) < 80);
        assert!(contrast_byte(200, 0) < 200 && contrast_byte(80, 0) > 80);
        assert_eq!(contrast_byte(255, 100), 255);
        assert_eq!(contrast_byte(0, 100), 0);
    }

    #[test]
    fn reference_points_are_the_modes_own_constellation() {
        assert_eq!(reference_points("ROBUST").len(), 2); // BPSK
        assert_eq!(reference_points("STANDARD").len(), 4); // QPSK
        assert_eq!(reference_points("HYPER").len(), 16); // 16-QAM
        assert!(reference_points("NOPE").is_empty());
        for c in reference_points("STANDARD") {
            assert!((c[0].hypot(c[1]) - 1.0).abs() < 1e-3, "{c:?}");
        }
    }

    #[test]
    fn cells_map_into_the_plot_with_imaginary_up() {
        let r = Rect::from_min_size(Pos2::ZERO, Vec2::splat(320.0));
        assert_eq!(plot_point([0.0, 0.0], r), Some(Pos2::new(160.0, 160.0)));
        assert_eq!(plot_point([0.8, 0.8], r), Some(Pos2::new(240.0, 80.0)));
        assert_eq!(plot_point([2.0, 0.0], r), None);
        assert_eq!(plot_point([f32::NAN, 0.0], r), None);
    }

    #[test]
    fn markers_follow_the_rows_and_the_speed() {
        let mut m = Monitor::default();
        m.push_rows(&vec![vec![0u8; BINS]; 10]);
        m.on_frame("STANDARD", 9.1, "17:19:42", 100.0);
        m.note_sender("ZL2BKW", 101.0);
        m.note_sender("ZL9ZZZ", 101.5); // only the first sender names it
        m.push_rows(&vec![vec![0u8; BINS]; 6]);
        m.speed = Speed::Fast;
        assert_eq!(m.marker_lines(), vec![(6, "17:19:42 frame from ZL2BKW · STANDARD · 9.1 dB".to_string())]);
        m.speed = Speed::Normal;
        assert_eq!(m.marker_lines()[0].0, 3);
        // a sender heard long after the frame does not name it
        m.on_frame("ROBUST", 3.0, "17:20:00", 200.0);
        m.note_sender("ZL1ABC", 220.0);
        assert_eq!(m.marker_lines()[0].1, "17:20:00 frame · ROBUST · 3.0 dB");
        // markers leave with their rows
        m.push_rows(&vec![vec![0u8; BINS]; LINES * 4]);
        assert!(m.marker_lines().is_empty());
        assert_eq!(m.rows.len(), LINES * 4);
    }

    #[test]
    fn slower_speeds_show_the_strongest_row_of_each_line() {
        let mut m = Monitor::default();
        m.push_rows(&[vec![200u8; BINS], vec![10u8; BINS], vec![10u8; BINS], vec![10u8; BINS]]);
        m.speed = Speed::Fast;
        let fast = m.image();
        assert_eq!(fast.pixels()[0], colour(10)); // newest row
        assert_eq!(fast.pixels()[3 * BINS], colour(200));
        m.speed = Speed::Slow;
        let slow = m.image();
        assert_eq!(slow.pixels()[0], colour(200));
        assert_eq!(slow.pixels()[BINS], Color32::BLACK);
    }

    #[test]
    fn tiles_show_the_last_frame() {
        assert_eq!(tile_texts(None), ["—", "—", "—", "—"].map(String::from));
        assert_eq!(tile_texts(Some(&frame("STANDARD", 9.06))), ["9.1 dB", "+0.7 Hz", "STANDARD", "2 / 2 OK"].map(String::from));
    }
}
