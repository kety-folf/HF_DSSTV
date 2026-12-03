//! Which rig modes HF_DSSTV can run in: USB or LSB, or a sideband data mode.
//!
//! HF_DSSTV is an audio-tone signal, so the radio must pass it as single sideband. Plain
//! USB/LSB works on every radio; data-sideband modes are better where the radio has them
//! (Icom USB-D / LSB-D, Yaesu DATA-U / DATA-L, Kenwood "DATA USB", Hamlib PKTUSB / PKTLSB,
//! Flex DIGU / DIGL). Everything else is refused: CW, AM, FM, RTTY, DMR, PKT without a
//! sideband, and modes whose sideband cannot be told from the name (DATA, DATA-R, DIG).
//! A rig with no mode readout returns `None` and is not checked.

use std::sync::OnceLock;

use regex::Regex;

pub const MODE_HINT: &str =
    "set the radio to USB or LSB (or its data-sideband mode, e.g. USB-D / DATA-U)";

/// Python's `str.strip()` whitespace: Unicode White_Space plus U+001C..U+001F.
pub(crate) fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

fn sideband_modes() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:",
            r"(?:USB|LSB)",
            r"|(?:USB|LSB)-?D(?:ATA)?[1-3]?",
            r"|(?:USB|LSB)-?DIG(?:ITAL)?",
            r"|PKT-?(?:USB|LSB)",
            r"|DATA-?(?:U|L|USB|LSB)",
            r"|DIG-?(?:U|L)",
            r")$"
        ))
        .expect("static regex")
    })
}

fn whitespace_runs() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Python's `\s` also covers U+001C..U+001F.
    RE.get_or_init(|| Regex::new(r"[\s\x1c-\x1f_]+").expect("static regex"))
}

/// Upper case, with spaces and underscores turned into single hyphens.
pub fn normalize_mode(mode: &str) -> String {
    let upper = py_strip(mode).to_uppercase();
    whitespace_runs().replace_all(&upper, "-").into_owned()
}

/// `Some(true)` for USB/LSB or a data-sideband mode, `Some(false)` for any other mode,
/// `None` when the rig has no mode readout.
pub fn is_sideband_mode(mode: Option<&str>) -> Option<bool> {
    let m = mode?;
    if py_strip(m).is_empty() {
        return None;
    }
    Some(sideband_modes().is_match(&normalize_mode(m)))
}
