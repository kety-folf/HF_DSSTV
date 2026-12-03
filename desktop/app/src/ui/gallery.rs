//! The Gallery tab: received pictures (newest first, from their JSON sidecars, as the Python
//! gallery), with open, open folder and Delete. Delete asks first and then moves the picture's
//! PNG and its sidecar to the Recycle Bin (never a permanent delete, never any other file).
//!
//! Listing the folder, reading thumbnails and moving files to the bin all run on background
//! threads; the UI thread only draws.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::SystemTime;

use eframe::egui::{self, ColorImage, CornerRadius, FontId, Margin, RichText, Sense, Stroke, TextureHandle, Vec2};
use serde_json::Value;

use super::images;
use crate::theme;

/// Thumbnails are read at most this size.
pub const THUMB_MAX: (u32, u32) = (240, 180);
/// Width of a gallery card.
pub const CARD_W: f32 = 200.0;

/// One received picture (one sidecar).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub sidecar: PathBuf,
    /// the PNG, when it exists
    pub png: Option<PathBuf>,
    pub png_mtime: Option<SystemTime>,
    pub from: String,
    /// "2026-12-04 17:20 UTC" (from `received_utc`)
    pub when: String,
    /// Python `_picture_info`: bands, completeness, SNR
    pub info: String,
}

impl Entry {
    /// What "open" shows: the PNG, else the sidecar (as Python).
    pub fn open_target(&self) -> &Path {
        self.png.as_deref().unwrap_or(&self.sidecar)
    }

    pub fn file_name(&self) -> String {
        self.open_target().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// Python `_picture_info` from a sidecar's contents.
pub fn picture_info(meta: &Value) -> String {
    let strips = meta.get("strips").and_then(Value::as_u64).filter(|&n| n > 0);
    let mut text = match strips {
        Some(total) => {
            let got = meta.get("received").and_then(Value::as_array).map_or(0, Vec::len);
            let state = if meta.get("complete").and_then(Value::as_bool).unwrap_or(false) {
                "complete".to_string()
            } else {
                let missing: Vec<String> = meta
                    .get("missing")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|v| v.to_string()).collect())
                    .unwrap_or_default();
                format!("missing bands [{}]", missing.join(", "))
            };
            format!("bands {got}/{total}, {state}")
        }
        None => "whole picture".to_string(),
    };
    if let Some(snr) = meta.get("mean_snr_db").and_then(Value::as_f64) {
        text += &format!(", SNR {snr:.1} dB");
    }
    text
}

/// The sidecar of a picture file, read and parsed (`None`: missing or not JSON).
pub fn read_sidecar(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// True if `meta` is one of HF DSSTV's picture sidecars: a JSON object with a string
/// `from_call` and a string `received_utc`. Any other JSON in the folder (config.json,
/// state.json, another program's files) is not ours and is never listed or deleted.
pub fn is_picture_sidecar(meta: &Value) -> bool {
    meta.get("from_call").is_some_and(Value::is_string) && meta.get("received_utc").is_some_and(Value::is_string)
}

/// `read_sidecar`, but only when the file is one of our picture sidecars.
pub fn read_picture_sidecar(path: &Path) -> Option<Value> {
    read_sidecar(path).filter(is_picture_sidecar)
}

/// Python `_picture_info` of a picture path (reads `<stem>.json`); empty without a sidecar.
pub fn picture_info_of(png: &Path) -> String {
    read_sidecar(&png.with_extension("json")).map(|m| picture_info(&m)).unwrap_or_default()
}

/// "2026-12-04T17:20:05+00:00" -> "2026-12-04 17:20 UTC" (anything else as it is).
pub fn short_time(utc: &str) -> String {
    match (utc.get(0..10), utc.get(11..16)) {
        (Some(d), Some(t)) if utc.len() >= 16 && utc.as_bytes()[10] == b'T' => format!("{d} {t} UTC"),
        _ => utc.to_string(),
    }
}

/// Every sidecar in `dir`, newest first (by the sidecar's modification time, as Python).
pub fn scan(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<(SystemTime, Entry)> = Vec::new();
    for e in rd.flatten() {
        let side = e.path();
        if !side.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")) || !side.is_file() {
            continue;
        }
        let Some(meta) = read_picture_sidecar(&side) else { continue };
        let png = side.with_extension("png");
        let png_mtime = std::fs::metadata(&png).and_then(|m| m.modified()).ok();
        let mtime = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((
            mtime,
            Entry {
                png: png_mtime.is_some().then_some(png),
                png_mtime,
                from: meta.get("from_call").and_then(Value::as_str).unwrap_or("?").to_string(),
                when: short_time(meta.get("received_utc").and_then(Value::as_str).unwrap_or("")),
                info: picture_info(&meta),
                sidecar: side,
            },
        ));
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|(_, e)| e).collect()
}

/// The files Delete moves for the picture of `sidecar`: `<stem>.png` (if it exists) and
/// `<stem>.json`. Nothing else (the raw `.webp` data stays). Refused unless `sidecar` is one
/// of our picture sidecars (`is_picture_sidecar`), so no other file is ever moved.
pub fn picture_files(sidecar: &Path) -> Result<Vec<PathBuf>, String> {
    let not_ours = || format!("{} is not a picture sidecar", sidecar.display());
    if !sidecar.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")) {
        return Err(not_ours());
    }
    if !sidecar.is_file() {
        return Err(format!("{} is already gone", sidecar.display()));
    }
    if read_picture_sidecar(sidecar).is_none() {
        return Err(not_ours());
    }
    let png = sidecar.with_extension("png");
    let mut files = Vec::new();
    if png.is_file() {
        files.push(png);
    }
    files.push(sidecar.to_path_buf());
    Ok(files)
}

/// Move the picture of `sidecar` (PNG and sidecar) with `mover`; returns the files moved.
pub fn delete_picture(
    sidecar: &Path,
    mover: impl FnOnce(&[PathBuf]) -> Result<(), String>,
) -> Result<Vec<PathBuf>, String> {
    let files = picture_files(sidecar)?;
    mover(&files)?;
    Ok(files)
}

/// The real mover: the OS recycle bin (restorable, never a permanent delete).
pub fn to_recycle_bin(files: &[PathBuf]) -> Result<(), String> {
    trash::delete_all(files).map_err(|e| format!("could not move to the Recycle Bin: {e}"))
}

/// What the gallery asks of the window.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Log(String),
    Warn(String),
    Open(PathBuf),
    OpenFolder,
}

type ThumbMsg = (PathBuf, Result<ColorImage, String>);

pub struct Gallery {
    pub entries: Vec<Entry>,
    thumbs: HashMap<PathBuf, (Option<SystemTime>, TextureHandle)>,
    /// thumbnails requested and not yet back
    wanted: HashMap<PathBuf, Option<SystemTime>>,
    scan_rx: Option<Receiver<Vec<Entry>>>,
    thumb_tx: Sender<ThumbMsg>,
    thumb_rx: Receiver<ThumbMsg>,
    del_tx: Sender<((), Result<Vec<PathBuf>, String>)>,
    del_rx: Receiver<((), Result<Vec<PathBuf>, String>)>,
    /// the picture whose Delete waits for the confirm
    confirm: Option<Entry>,
    deleting: bool,
    /// a rescan is wanted (set by the window when pictures may have changed)
    pub dirty: bool,
}

impl Default for Gallery {
    fn default() -> Self {
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let (del_tx, del_rx) = mpsc::channel();
        Gallery {
            entries: Vec::new(),
            thumbs: HashMap::new(),
            wanted: HashMap::new(),
            scan_rx: None,
            thumb_tx,
            thumb_rx,
            del_tx,
            del_rx,
            confirm: None,
            deleting: false,
            dirty: true,
        }
    }
}

impl Gallery {
    /// Collect background results; start a rescan / thumbnail reads when needed.
    pub fn pump(&mut self, ctx: &egui::Context, dir: &Path) -> Vec<Outcome> {
        let mut out = Vec::new();
        if let Some(rx) = &self.scan_rx {
            match rx.try_recv() {
                Ok(entries) => {
                    self.scan_rx = None;
                    self.entries = entries;
                    self.request_thumbs();
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.scan_rx = None,
            }
        }
        if self.dirty && self.scan_rx.is_none() {
            self.dirty = false;
            let (tx, rx) = mpsc::channel();
            let dir = dir.to_path_buf();
            let _ = std::thread::Builder::new().name("hf-gallery-scan".into()).spawn(move || {
                let _ = tx.send(scan(&dir));
            });
            self.scan_rx = Some(rx);
        }
        while let Ok((png, r)) = self.thumb_rx.try_recv() {
            let stamp = self.wanted.remove(&png).flatten();
            if let Ok(img) = r {
                let tex = ctx.load_texture(format!("thumb:{}", png.display()), img, egui::TextureOptions::LINEAR);
                self.thumbs.insert(png, (stamp, tex));
            }
        }
        while let Ok(((), r)) = self.del_rx.try_recv() {
            self.deleting = false;
            self.dirty = true;
            match r {
                Ok(files) => {
                    let names: Vec<String> =
                        files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                    out.push(Outcome::Log(format!("moved {} to the Recycle Bin", names.join(" and "))));
                }
                Err(e) => out.push(Outcome::Warn(format!("Delete failed: {e}"))),
            }
        }
        out
    }

    /// Read the thumbnails that are missing or older than their PNG (one thread, in order).
    fn request_thumbs(&mut self) {
        let keep: std::collections::HashSet<&PathBuf> = self.entries.iter().filter_map(|e| e.png.as_ref()).collect();
        self.thumbs.retain(|p, _| keep.contains(p));
        let need: Vec<(PathBuf, Option<SystemTime>)> = self
            .entries
            .iter()
            .filter_map(|e| e.png.clone().map(|p| (p, e.png_mtime)))
            .filter(|(p, t)| self.thumbs.get(p).is_none_or(|(s, _)| s != t) && self.wanted.get(p) != Some(t))
            .collect();
        if need.is_empty() {
            return;
        }
        for (p, t) in &need {
            self.wanted.insert(p.clone(), *t);
        }
        let tx = self.thumb_tx.clone();
        let _ = std::thread::Builder::new().name("hf-gallery-thumbs".into()).spawn(move || {
            for (p, _) in need {
                let r = std::panic::catch_unwind(|| images::load_scaled(&p, THUMB_MAX))
                    .unwrap_or_else(|_| Err("internal error while reading the picture".into()));
                if tx.send((p, r)).is_err() {
                    return;
                }
            }
        });
    }

    pub fn thumb(&self, png: Option<&PathBuf>) -> Option<&TextureHandle> {
        png.and_then(|p| self.thumbs.get(p)).map(|(_, t)| t)
    }

    /// Draw a thumbnail (or a placeholder) of `size`; the response is clickable.
    pub fn thumb_widget(&self, ui: &mut egui::Ui, e: &Entry, size: Vec2) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(6), egui::Color32::from_rgb(0x0e, 0x10, 0x14));
        match self.thumb(e.png.as_ref()) {
            Some(t) => {
                let ts = t.resolution_vec2();
                let s = (size.x / ts.x).min(size.y / ts.y);
                let r = egui::Rect::from_center_size(rect.center(), ts * s);
                egui::Image::from_texture((t.id(), ts)).corner_radius(CornerRadius::same(6)).paint_at(ui, r);
            }
            None => {
                let text = if e.png.is_some() { "loading…" } else { "no picture (data kept)" };
                p.text(rect.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(12.0), theme::DISABLED);
            }
        }
        resp
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Vec<Outcome> {
        let mut out = Vec::new();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Received pictures").font(FontId::new(15.0, theme::semibold())));
            ui.label(RichText::new(format!("{} · newest first", self.entries.len())).size(12.0).color(theme::MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Open folder").clicked() {
                    out.push(Outcome::OpenFolder);
                }
                if ui.button("Refresh").clicked() {
                    self.dirty = true;
                }
            });
        });
        ui.add_space(8.0);
        if self.entries.is_empty() {
            ui.label(RichText::new("No received pictures yet.").color(theme::MUTED));
        }
        let mut delete = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 12.0);
                for e in &self.entries {
                    egui::Frame::new()
                        .fill(theme::CARD)
                        .stroke(Stroke::new(1.0, theme::BORDER))
                        .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(CARD_W);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                let r = self.thumb_widget(ui, e, Vec2::new(CARD_W, CARD_W * 0.75));
                                if r.on_hover_text(format!("Open {} full size", e.file_name())).clicked() {
                                    out.push(Outcome::Open(e.open_target().to_path_buf()));
                                }
                                ui.label(RichText::new(&e.from).font(FontId::new(13.0, theme::semibold())));
                                ui.add(egui::Label::new(RichText::new(&e.info).size(12.0).color(theme::MUTED)).wrap());
                                ui.label(RichText::new(&e.when).size(11.0).color(theme::MUTED));
                                ui.horizontal(|ui| {
                                    if ui.small_button("Open").clicked() {
                                        out.push(Outcome::Open(e.open_target().to_path_buf()));
                                    }
                                    let del = ui.add_enabled(!self.deleting, egui::Button::new("Delete").small());
                                    if del.on_hover_text("Move to the Recycle Bin").clicked() {
                                        delete = Some(e.clone());
                                    }
                                });
                            });
                        });
                }
            });
        });
        if delete.is_some() {
            self.confirm = delete;
        }
        self.confirm_dialog(ui.ctx());
        out
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(e) = self.confirm.clone() else { return };
        let files = picture_files(&e.sidecar).unwrap_or_default();
        let names: Vec<String> =
            files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        let mut close = false;
        let mut go = false;
        let m = egui::Modal::new(egui::Id::unique("gallery-delete")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(RichText::new("Delete picture").font(FontId::new(15.0, theme::semibold())));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(format!(
                    "Move the picture from {} ({}) to the Recycle Bin? It can be restored from there.",
                    e.from,
                    names.join(" and ")
                ))
                .wrap(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Move to Recycle Bin").clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if m.should_close() {
            close = true;
        }
        if go {
            self.deleting =
                images::spawn("hf-gallery-delete", self.del_tx.clone(), (), move || delete_picture(&e.sidecar, to_recycle_bin));
            close = true;
        }
        if close {
            self.confirm = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn touch(p: &Path) {
        std::fs::write(p, b"x").unwrap();
    }

    /// A mover that moves into `bin` (the tests never use the real Recycle Bin).
    fn into(bin: &Path) -> impl FnOnce(&[PathBuf]) -> Result<(), String> + '_ {
        move |files| {
            for f in files {
                std::fs::rename(f, bin.join(f.file_name().unwrap())).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
    }

    /// A picture sidecar as the station writes it (the fields the gallery checks).
    fn sidecar(p: &Path) {
        std::fs::write(p, json!({"from_call": "ZL1ABC", "received_utc": "2026-12-04T17:20:05+00:00"}).to_string()).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn delete_moves_the_png_and_its_sidecar_and_nothing_else() {
        let d = tempfile::tempdir().unwrap();
        let (rx, bin) = (d.path().join("rx"), d.path().join("bin"));
        std::fs::create_dir_all(&rx).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        for f in [
            "ZL1ABC_5.png",
            "ZL1ABC_5.json",
            "ZL1ABC_5.webp",
            "ZL1ABC_5_s00.webp",
            "ZL1ABC_5_2.png",
            "ZL1ABC_5_2.json",
            "notes.txt",
        ] {
            if f.ends_with(".json") {
                sidecar(&rx.join(f));
            } else {
                touch(&rx.join(f));
            }
        }
        let moved = delete_picture(&rx.join("ZL1ABC_5.json"), into(&bin)).unwrap();
        assert_eq!(moved, vec![rx.join("ZL1ABC_5.png"), rx.join("ZL1ABC_5.json")]);
        assert_eq!(names(&bin), ["ZL1ABC_5.json", "ZL1ABC_5.png"]);
        assert_eq!(names(&rx), ["ZL1ABC_5.webp", "ZL1ABC_5_2.json", "ZL1ABC_5_2.png", "ZL1ABC_5_s00.webp", "notes.txt"]);
    }

    #[test]
    fn delete_of_an_undecoded_picture_moves_only_its_sidecar() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        sidecar(&d.path().join("A_1.json"));
        touch(&d.path().join("A_1.webp"));
        delete_picture(&d.path().join("A_1.json"), into(&bin)).unwrap();
        assert_eq!(names(&bin), ["A_1.json"]);
        assert!(d.path().join("A_1.webp").exists());
    }

    #[test]
    fn delete_refuses_anything_but_a_sidecar_and_a_failed_move_keeps_the_files() {
        let d = tempfile::tempdir().unwrap();
        touch(&d.path().join("A_1.png"));
        sidecar(&d.path().join("A_1.json"));
        let never = |_: &[PathBuf]| -> Result<(), String> { panic!("must not move") };
        assert!(delete_picture(&d.path().join("A_1.png"), never).is_err());
        assert!(delete_picture(&d.path().join("gone.json"), never).is_err());
        let fail = |_: &[PathBuf]| -> Result<(), String> { Err("bin full".into()) };
        assert_eq!(delete_picture(&d.path().join("A_1.json"), fail).unwrap_err(), "bin full");
        assert!(d.path().join("A_1.png").exists() && d.path().join("A_1.json").exists());
    }

    /// rx_dir may be a shared folder (the config folder, a Pictures folder): JSON files that
    /// are not our picture sidecars are neither listed nor ever moved by Delete.
    #[test]
    fn foreign_json_files_are_not_listed_and_never_deleted() {
        let d = tempfile::tempdir().unwrap();
        let (rx, bin) = (d.path().join("rx"), d.path().join("bin"));
        std::fs::create_dir_all(&rx).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(rx.join("config.json"), json!({"callsign": "ZL4DOG", "ptt_tail_ms": 50}).to_string()).unwrap();
        std::fs::write(rx.join("state.json"), json!({"busy_floor": 0.001}).to_string()).unwrap();
        // unrelated: has from_call but no received_utc; a non-object; a same-named PNG
        std::fs::write(rx.join("other.json"), json!({"from_call": "ZL1ABC"}).to_string()).unwrap();
        touch(&rx.join("other.png"));
        std::fs::write(rx.join("list.json"), "[1, 2, 3]").unwrap();
        touch(&rx.join("config.png"));
        sidecar(&rx.join("ZL1ABC_5.json"));
        touch(&rx.join("ZL1ABC_5.png"));
        let before = names(&rx);

        let listed: Vec<PathBuf> = scan(&rx).into_iter().map(|e| e.sidecar).collect();
        assert_eq!(listed, vec![rx.join("ZL1ABC_5.json")]);
        for f in ["config.json", "state.json", "other.json", "list.json"] {
            let never = |_: &[PathBuf]| -> Result<(), String> { panic!("must not move {f}") };
            let err = delete_picture(&rx.join(f), never).unwrap_err();
            assert!(err.contains("is not a picture sidecar"), "{err}");
        }
        assert_eq!(names(&rx), before);
        assert!(names(&bin).is_empty());

        // Delete of the real picture moves exactly its PNG and sidecar
        delete_picture(&rx.join("ZL1ABC_5.json"), into(&bin)).unwrap();
        assert_eq!(names(&bin), ["ZL1ABC_5.json", "ZL1ABC_5.png"]);
        assert_eq!(names(&rx), ["config.json", "config.png", "list.json", "other.json", "other.png", "state.json"]);
    }

    #[test]
    fn info_matches_python() {
        let m = json!({"strips": 8, "received": [0, 1, 2], "complete": false, "missing": [3, 4, 5, 6, 7], "mean_snr_db": 5.62});
        assert_eq!(picture_info(&m), "bands 3/8, missing bands [3, 4, 5, 6, 7], SNR 5.6 dB");
        let m = json!({"strips": 2, "received": [0, 1], "complete": true, "mean_snr_db": null});
        assert_eq!(picture_info(&m), "bands 2/2, complete");
        assert_eq!(picture_info(&json!({"width": 320})), "whole picture");
    }

    #[test]
    fn scan_lists_sidecars_newest_first() {
        let d = tempfile::tempdir().unwrap();
        let side = |n: &str, call: &str| {
            std::fs::write(d.path().join(n), json!({"from_call": call, "received_utc": "2026-12-04T17:20:05+00:00"}).to_string())
                .unwrap();
        };
        side("A_1.json", "A");
        std::thread::sleep(std::time::Duration::from_millis(30));
        side("B_2.json", "B");
        touch(&d.path().join("B_2.png"));
        std::fs::write(d.path().join("broken.json"), "{").unwrap();
        let e = scan(d.path());
        assert_eq!(e.iter().map(|e| e.from.as_str()).collect::<Vec<_>>(), ["B", "A"]);
        assert_eq!(e[0].png.as_deref(), Some(d.path().join("B_2.png").as_path()));
        assert!(e[1].png.is_none());
        assert_eq!(e[0].when, "2026-12-04 17:20 UTC");
    }
}
