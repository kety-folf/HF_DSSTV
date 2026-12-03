//! The dark theme of the approved mockup (it matches the phone app): palette, Inter and
//! JetBrains Mono (embedded, SIL OFL 1.1, licence texts in `assets/fonts`), 8-12 px corners.
use std::sync::Arc;

use eframe::egui::epaint::text::{FontData, FontDefinitions, FontTweak, VariationCoords};
use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle, Vec2};

/// Window background.
pub const BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x19);
/// Top bar and status bar.
pub const BAR: Color32 = Color32::from_rgb(0x1a, 0x1d, 0x23);
/// Tab content area.
pub const SURFACE: Color32 = Color32::from_rgb(0x1f, 0x22, 0x29);
/// Cards inside a tab.
pub const CARD: Color32 = Color32::from_rgb(0x17, 0x1a, 0x20);
pub const BORDER: Color32 = Color32::from_rgb(0x2c, 0x30, 0x39);
/// Buttons, inputs and pills.
pub const CONTROL: Color32 = Color32::from_rgb(0x24, 0x28, 0x33);
pub const CONTROL_BORDER: Color32 = Color32::from_rgb(0x3a, 0x3f, 0x4b);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xee);
pub const MUTED: Color32 = Color32::from_rgb(0x9a, 0xa1, 0xad);
pub const DISABLED: Color32 = Color32::from_rgb(0x6f, 0x76, 0x84);
pub const ACCENT: Color32 = Color32::from_rgb(0x8a, 0xb4, 0xff);
/// Text on an accent button.
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x0d, 0x1b, 0x33);
/// RX light / "clear" / in-segment.
pub const RX: Color32 = Color32::from_rgb(0x5f, 0xd0, 0x7e);
pub const RX_TEXT: Color32 = Color32::from_rgb(0x8f, 0xdc, 0xa8);
pub const RX_BG: Color32 = Color32::from_rgb(0x1d, 0x33, 0x26);
/// TX light, errors, "outside the band plan".
pub const TX: Color32 = Color32::from_rgb(0xff, 0x6b, 0x5e);
pub const TX_BG: Color32 = Color32::from_rgb(0x3a, 0x1f, 0x1f);
/// "Channel busy" / warnings.
pub const WARN: Color32 = Color32::from_rgb(0xff, 0xc0, 0x78);
pub const WARN_BG: Color32 = Color32::from_rgb(0x36, 0x2b, 0x1c);

pub const R_SMALL: u8 = 8;
pub const R_MEDIUM: u8 = 10;
pub const R_LARGE: u8 = 12;
/// Fully rounded pill.
pub const R_PILL: u8 = 255;

const INTER: &[u8] = include_bytes!("../assets/fonts/Inter.ttf");
const JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono.ttf");

/// Inter at weight 600 / 700 (the variable font with its `wght` axis set).
pub fn semibold() -> FontFamily {
    FontFamily::Name("inter-semibold".into())
}

pub fn bold() -> FontFamily {
    FontFamily::Name("inter-bold".into())
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let weighted = |w: f32| {
        Arc::new(FontData::from_static(INTER).tweak(FontTweak {
            coords: VariationCoords::new([("wght", w)]),
            ..FontTweak::default()
        }))
    };
    f.font_data.insert("inter".into(), weighted(400.0));
    f.font_data.insert("inter-semibold".into(), weighted(600.0));
    f.font_data.insert("inter-bold".into(), weighted(700.0));
    f.font_data.insert("jetbrains-mono".into(), Arc::new(FontData::from_static(JETBRAINS_MONO)));
    // egui's own fonts stay behind ours as fallbacks (symbols, emoji)
    let fallback: Vec<String> = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    f.families.entry(FontFamily::Proportional).or_default().insert(0, "inter".into());
    f.families.entry(FontFamily::Monospace).or_default().insert(0, "jetbrains-mono".into());
    for (fam, name) in [(semibold(), "inter-semibold"), (bold(), "inter-bold")] {
        let mut list = vec![name.to_string()];
        list.extend(fallback.iter().cloned());
        f.families.insert(fam, list);
    }
    f
}

/// Fonts, colours, spacing and corner radii for the whole app (dark only).
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::new(15.0, semibold())),
            (TextStyle::Monospace, mono(13.0)),
        ]
        .into();
        let sp = &mut s.spacing;
        sp.item_spacing = Vec2::new(10.0, 8.0);
        sp.button_padding = Vec2::new(14.0, 8.0);
        sp.interact_size.y = 32.0;
        sp.menu_margin = Margin::same(6);
        let v = &mut s.visuals;
        v.dark_mode = true;
        v.override_text_color = Some(TEXT);
        v.panel_fill = SURFACE;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(R_LARGE);
        v.menu_corner_radius = CornerRadius::same(R_SMALL);
        v.extreme_bg_color = Color32::from_rgb(0x0e, 0x10, 0x14);
        v.faint_bg_color = CARD;
        v.hyperlink_color = ACCENT;
        v.warn_fg_color = WARN;
        v.error_fg_color = TX;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        let r = CornerRadius::same(R_SMALL);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = CARD;
        w.noninteractive.weak_bg_fill = CARD;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = r;
        for (wv, fill, border) in [
            (&mut w.inactive, CONTROL, CONTROL_BORDER),
            (&mut w.hovered, Color32::from_rgb(0x2b, 0x30, 0x3c), Color32::from_rgb(0x4a, 0x50, 0x5e)),
            (&mut w.active, Color32::from_rgb(0x31, 0x37, 0x45), ACCENT),
            (&mut w.open, Color32::from_rgb(0x2b, 0x30, 0x3c), CONTROL_BORDER),
        ] {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.bg_stroke = Stroke::new(1.0, border);
            wv.fg_stroke = Stroke::new(1.0, TEXT);
            wv.corner_radius = r;
            wv.expansion = 0.0;
        }
    });
}
