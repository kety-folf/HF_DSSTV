use hfstation::rigmode::*;

#[test]
fn test_sideband_modes_allowed() {
    for mode in [
        "USB", "LSB", "usb",
        "USB-D", "LSB-D", "USB-D1", "LSB-D3", "USBD", "USB-DATA", // Icom
        "DATA-U", "DATA-L", "DATA-USB", "DATA USB", "DATA_LSB",   // Yaesu, Kenwood
        "PKTUSB", "PKTLSB",                                       // Hamlib
        "DIGU", "DIGL",                                           // Flex
    ] {
        assert_eq!(is_sideband_mode(Some(mode)), Some(true), "{mode}");
    }
}

#[test]
fn test_other_modes_refused() {
    for mode in [
        "CW", "CW-R", "CWL", "AM", "FM", "NFM", "WFM", "RTTY", "RTTY-L",
        "DMR", // PMR-171 "DIGI"
        "PKT", "PKTFM", "DATA", "DATA-R", "DATA-FM", "DIG", "mode 42",
    ] {
        assert_eq!(is_sideband_mode(Some(mode)), Some(false), "{mode}");
    }
}

#[test]
fn test_no_readout() {
    for mode in [None, Some(""), Some("  ")] {
        assert_eq!(is_sideband_mode(mode), None, "{mode:?}");
    }
}

#[test]
fn test_normalize_mode() {
    assert_eq!(normalize_mode("  data usb "), "DATA-USB");
    assert_eq!(normalize_mode("data_lsb"), "DATA-LSB");
    assert_eq!(normalize_mode("a \t_ b"), "A-B");
    assert_eq!(normalize_mode("usb"), "USB");
}

#[test]
fn test_mode_hint() {
    assert_eq!(MODE_HINT, "set the radio to USB or LSB (or its data-sideband mode, e.g. USB-D / DATA-U)");
}

#[test]
fn test_python_end_anchor_quirks() {
    // Python's `$` would match before a trailing newline, but the mode is stripped first.
    assert_eq!(is_sideband_mode(Some("USB\n")), Some(true));
    // Python str.strip()/\s also treat \x1c-\x1f as whitespace.
    assert_eq!(is_sideband_mode(Some("\u{1c}USB\u{1f}")), Some(true));
    assert_eq!(is_sideband_mode(Some("\u{1c}")), None);
}
