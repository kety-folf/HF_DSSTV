use hfstation::segments::*;

fn table() -> SegmentTable {
    SegmentTable {
        segments: vec![Segment {
            band: "20m".into(),
            start_hz: 14070000,
            end_hz: 14089000,
            note: "digital".into(),
        }],
        source: "test".into(),
        verified: true,
    }
}

fn usb(t: &SegmentTable, dial: f64) -> GuardResult {
    check_segment(t, Some(dial), "USB", 1500.0, 250.0)
}

fn lsb(t: &SegmentTable, dial: f64) -> GuardResult {
    check_segment(t, Some(dial), "LSB", 1500.0, 250.0)
}

#[test]
fn test_usb_inside_ok() {
    assert!(usb(&table(), 14070000.0).ok);
}

#[test]
fn test_usb_top_edge_out() {
    let r = usb(&table(), 14087500.0);
    assert!(!r.ok);
    assert!(!r.reason.is_empty());
    assert_eq!(r.reason, "14088.750-14089.250 kHz is not inside any digital segment");
}

#[test]
fn test_usb_bottom_edge() {
    assert!(usb(&table(), 14068750.0).ok);
    assert!(!usb(&table(), 14068749.0).ok);
}

#[test]
fn test_lsb_maths() {
    let t = table();
    assert!(lsb(&t, 14071750.0).ok);
    assert!(!lsb(&t, 14071749.0).ok);
    assert!(lsb(&t, 14090250.0).ok);
    assert!(!lsb(&t, 14090251.0).ok);
}

#[test]
fn test_inside_reason() {
    assert_eq!(usb(&table(), 14070000.0).reason, "14071.250-14071.750 kHz inside 20m segment");
}

#[test]
fn test_no_readout() {
    let r = check_segment(&table(), None, "USB", 1500.0, 250.0);
    assert!(r.ok);
    assert_eq!(r.reason, "no frequency readout \u{2014} check you are in a digital segment");
    assert_eq!(r.reason, NO_READOUT);
}

#[test]
fn test_unverified_prefix() {
    let t = SegmentTable { segments: table().segments, source: "x".into(), verified: false };
    assert!(usb(&t, 14070000.0).reason.starts_with("segment table not verified: "));
    let r = usb(&t, 14087500.0);
    assert!(r.ok); // warn-only until verified (R34)
    assert!(r.reason.starts_with("segment table not verified: "));
    assert!(r.reason.contains("not inside"));
    assert_eq!(
        r.reason,
        "segment table not verified: 14088.750-14089.250 kHz is not inside any digital segment \u{2014} TX allowed, check the band plan"
    );
}

#[test]
fn test_empty_unverified_table_warns_but_ok() {
    let t = SegmentTable { segments: vec![], source: "x".into(), verified: false };
    let r = usb(&t, 7000000.0);
    assert!(r.ok);
    assert!(r.reason.starts_with("segment table not verified: "));
    assert_eq!(
        r.reason,
        "segment table not verified: 7001.250-7001.750 kHz; no segments listed (x) \u{2014} check you are in a digital segment"
    );
}

// RSM General User Radio Licence for Amateur Radio Operators (NZ Gazette 2025-go3272): HF band edges.
const RSM_HF_BANDS: [(i64, i64); 10] = [
    (1_800_000, 1_950_000), (3_500_000, 3_900_000), (5_351_500, 5_366_500),
    (7_000_000, 7_300_000), (10_100_000, 10_150_000), (14_000_000, 14_350_000),
    (18_068_000, 18_168_000), (21_000_000, 21_450_000), (24_890_000, 24_990_000),
    (28_000_000, 29_700_000),
];
// Beacons that must never fall inside a segment (NCDXF network).
const BEACONS_HZ: [i64; 5] = [14_100_000, 18_110_000, 21_150_000, 24_930_000, 28_200_000];

#[test]
fn test_packaged_file_loads() {
    let t = load_segments(None).unwrap();
    assert!(t.verified);
    assert_eq!(t.segments.len(), 14);
    assert!(t.source.contains("RSM") && t.source.contains("NZART"));
}

#[test]
fn test_packaged_source_matches_python() {
    // Exact `source` string of hf_dsstv/data/nz_segments.json.
    let t = load_segments(None).unwrap();
    assert_eq!(
        t.source,
        "Band edges: RSM General User Radio Licence for Amateur Radio Operators (licence 409957, commencement 15 December 2023; restated in NZ Gazette 2025-go3272, 1 July 2025). 60 m (5351.5-5366.5 kHz) is covered by the GURL, not the GUSL.Digimode segments: NZART 'Amateur radio HF usage in New Zealand' guide by ZL3AB and ZL2iFB, updated February 2026 (advisory). Beacon frequencies and civil-emergency windows excluded. The official NZART band plan PDF (June 2026) is image-only and was not machine-read."
    );
}

#[test]
fn test_packaged_copy_is_byte_identical_to_python_package() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let py = manifest.join("..").join("..").join("hf_dsstv").join("data").join("nz_segments.json");
    if !py.exists() {
        eprintln!("skipped: {} not present", py.display());
        return;
    }
    let a = std::fs::read(&py).unwrap();
    let b = std::fs::read(manifest.join("data").join("nz_segments.json")).unwrap();
    assert_eq!(a, b);
}

#[test]
fn test_packaged_segments_inside_licensed_bands_and_avoid_beacons() {
    let t = load_segments(None).unwrap();
    for s in &t.segments {
        assert!(s.start_hz < s.end_hz);
        assert!(
            RSM_HF_BANDS.iter().any(|&(lo, hi)| lo <= s.start_hz && s.end_hz <= hi),
            "{s:?}"
        );
        for b in BEACONS_HZ {
            assert!(!(s.start_hz <= b && b <= s.end_hz), "{s:?} {b}");
        }
    }
}

#[test]
fn test_packaged_table_blocks_outside_digimode_segments() {
    let cases: [(f64, bool); 6] = [
        (14_074_000.0, true),  // 20 m digimodes, signal 14075.25-14075.75 kHz
        (7_040_000.0, true),   // 40 m digimodes
        (5_351_500.0, true),   // 60 m, 500 Hz digimode slot: 5352.75-5353.25 kHz
        (14_200_000.0, false), // 20 m SSB
        (14_099_000.0, false), // would straddle the 14100 kHz NCDXF beacon
        (7_100_000.0, false),  // 40 m SSB
    ];
    let t = load_segments(None).unwrap();
    for (dial, ok) in cases {
        let r = usb(&t, dial);
        assert_eq!(r.ok, ok, "{dial}: {}", r.reason);
    }
}

fn temp_file(tag: &str, text: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("hfstation-segments-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("s.json");
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn test_load_custom() {
    let p = temp_file(
        "custom",
        r#"{"source": "me", "verified": true, "segments": [{"band": "40m", "start_hz": 7030000, "end_hz": 7040000}]}"#,
    );
    let t = load_segments(Some(&p)).unwrap();
    assert!(t.verified);
    assert_eq!(t.source, "me");
    assert_eq!(
        t.segments,
        vec![Segment { band: "40m".into(), start_hz: 7030000, end_hz: 7040000, note: "".into() }]
    );
}

#[test]
fn test_load_defaults_and_errors() {
    let p = temp_file("defaults", "{}");
    let t = load_segments(Some(&p)).unwrap();
    assert!(!t.verified && t.source.is_empty() && t.segments.is_empty());
    let bad = temp_file("bad", "{not json");
    assert!(load_segments(Some(&bad)).is_err());
    let missing = std::env::temp_dir().join("hfstation-segments-no-such-file.json");
    assert!(load_segments(Some(&missing)).is_err());
    let nokey = temp_file("nokey", r#"{"segments": [{"band": "40m", "start_hz": 1}]}"#);
    assert!(load_segments(Some(&nokey)).is_err());
}

#[test]
fn test_sideband_of_mode() {
    let cases: [(Option<&str>, &str); 20] = [
        (Some("LSB"), "LSB"), (Some("lsb"), "LSB"), (Some("LSB-D"), "LSB"), (Some("LSB-D1"), "LSB"),
        (Some("PKTLSB"), "LSB"), (Some("DATA-L"), "LSB"), (Some("RTTY-L"), "LSB"), (Some("CW-L"), "LSB"),
        (Some("USB"), "USB"), (Some("USB-D"), "USB"), (Some("DATA-U"), "USB"), (Some("PKTUSB"), "USB"),
        (Some("DATA-R"), "USB"), (Some("FSK-R"), "USB"), (Some("DIG"), "USB"), (Some("AM"), "USB"),
        (Some("FM"), "USB"), (Some("FM-N"), "USB"), (Some(""), "USB"), (None, "USB"),
    ];
    for (mode, side) in cases {
        assert_eq!(sideband_of(mode), side, "{mode:?}");
    }
}

#[test]
fn test_sideband_of_dash_l_boundary() {
    // Python: LSB|-L(?![A-Z0-9]) -- "-L" counts only at end or before a non-alphanumeric.
    let cases: [(&str, &str); 14] = [
        ("DATA-L", "LSB"),
        ("-L", "LSB"),
        ("CW-L ", "LSB"),   // trailing space is stripped: end of string
        ("DATA-L D", "LSB"), // followed by space
        ("DATA-L-D", "LSB"), // followed by hyphen
        ("X-L_1", "LSB"),    // followed by underscore
        ("DATA-LA", "USB"),  // followed by a letter
        ("DATA-L1", "USB"),  // followed by a digit
        ("-LX", "USB"),
        ("DATA-LSB", "LSB"), // LSB token itself
        ("DATA-LU", "USB"),
        ("A-LB-L", "LSB"),   // second -L at end
        ("A-LB-LC", "USB"),
        ("L", "USB"),
    ];
    for (mode, side) in cases {
        assert_eq!(sideband_of(Some(mode)), side, "{mode:?}");
    }
}

#[test]
fn test_am_fm_modes_are_placed_as_usb_and_not_blocked_in_segment() {
    let t = table();
    for mode in ["AM", "FM"] {
        let r = check_segment(&t, Some(14_075_000.0), sideband_of(Some(mode)), 1500.0, 250.0);
        assert!(r.ok);
    }
}

#[test]
fn test_reason_rounding_matches_python_format() {
    // Python f"{x:.3f}" of 14087.5-0.25 etc.; values chosen on .xxx5 boundaries.
    let t = SegmentTable { segments: vec![], source: "s".into(), verified: true };
    let r = check_segment(&t, Some(14_070_000.4), "USB", 1500.0, 250.0);
    // lo = 14071250.4 Hz -> 14071.2504 -> "14071.250"; hi = 14071750.4 -> "14071.750"
    assert_eq!(r.reason, "14071.250-14071.750 kHz is not inside any digital segment");
    let r = check_segment(&t, Some(100.0), "LSB", 1500.0, 250.0);
    assert_eq!(r.reason, "-1.650--1.150 kHz is not inside any digital segment");
}
