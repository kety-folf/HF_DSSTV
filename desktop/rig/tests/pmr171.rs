mod common;

use common::{lock, status_data, FakeOpener};
use hfrig::pmr171::{crc16, frame, mode_name, parse_frames, parse_status, Pmr171Rig};
use hfrig::{make_rig_with, Rig};
use hfstation::config::{Backend, RigConfig};
use hfstation::rigmode::is_sideband_mode;

// ---- framing and CRC (check values from the protocol page / manual)
#[test]
fn test_crc_check_values() {
    assert_eq!(crc16(b"123456789"), 0x29B1);
    assert_eq!(crc16(&[0x05, 0x02, 0x24, 0xA4]), 0x69A9);
}

#[test]
fn test_status_request_frame_matches_manual() {
    assert_eq!(frame(0x0B, &[]), [0xA5, 0xA5, 0xA5, 0xA5, 0x03, 0x0B, 0xF9, 0x37]);
}

#[test]
fn test_ptt_frames() {
    let key = frame(0x07, &[0x00]);
    assert_eq!(&key[..6], [0xA5, 0xA5, 0xA5, 0xA5, 0x04, 0x07]);
    assert_eq!(key[6], 0x00);
    assert_eq!(parse_frames(&mut key.clone()), vec![(0x07, vec![0x00])]);
}

#[test]
fn test_parse_resyncs_after_garbage_and_bad_crc() {
    let good = frame(0x07, &[0x01]);
    let mut bad = frame(0x07, &[0x00]);
    *bad.last_mut().unwrap() ^= 0xFF;
    let mut buf = vec![0x00, 0x11];
    buf.extend(&bad);
    buf.extend(&good);
    buf.extend(&good[..5]);
    assert_eq!(parse_frames(&mut buf), vec![(0x07, vec![0x01])]);
    assert_eq!(buf, &good[..5]); // partial frame kept for the next read
    buf.extend(&good[5..]);
    assert_eq!(parse_frames(&mut buf), vec![(0x07, vec![0x01])]);
    assert!(buf.is_empty());
}

#[test]
fn parse_frames_garbage_never_panics() {
    // deterministic pseudo-random bytes, with headers and tiny/huge length bytes sprinkled in
    let mut x: u32 = 0x1234_5678;
    let mut next = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        (x >> 24) as u8
    };
    for round in 0..300 {
        let mut buf = Vec::new();
        for _ in 0..(round % 90) {
            match next() % 7 {
                0 => buf.extend([0xA5; 4]),
                1 => buf.extend([0xA5, 0xA5, 0xA5, 0xA5, next() % 4]),
                2 => buf.extend([0xA5, 0xA5, 0xA5, 0xA5, 0xFF]),
                _ => buf.push(next()),
            }
        }
        let before = buf.len();
        let _ = parse_frames(&mut buf);
        assert!(buf.len() <= before);
    }
    // truncated at every length: never a frame, never a panic, nothing lost
    let good = frame(0x0B, &status_data(0, 0, 1, 14_074_000, 7_074_000, 0, true));
    for n in 0..good.len() {
        let mut buf = good[..n].to_vec();
        assert!(parse_frames(&mut buf).is_empty(), "truncated at {n}");
    }
    // a length byte of 0, 1 or 2 is not a frame
    for n in 0u8..3 {
        let mut buf = vec![0xA5, 0xA5, 0xA5, 0xA5, n, 0x07, 0x00, 0x00];
        assert!(parse_frames(&mut buf).is_empty());
    }
}

#[test]
fn test_parse_status_fields_and_short_reply() {
    let st = parse_status(&status_data(1, 0, 1, 14_074_000, 7_074_000, 1, true)).unwrap();
    assert!(st.transmitting && st.vfo_b);
    assert_eq!((st.freq_a, st.freq_b), (14_074_000, 7_074_000));
    assert_eq!((st.freq(), st.mode()), (7_074_000, 1)); // VFO B active: its mode
    assert_eq!(parse_status(&status_data(0, 0, 1, 14_074_000, 7_074_000, 0, false)).unwrap().freq(), 14_074_000);
    for n in 0..12 {
        assert!(parse_status(&vec![0u8; n]).is_err(), "{n} bytes");
    }
    assert_eq!(mode_name(0), "USB");
    assert_eq!(mode_name(1), "LSB");
    assert_eq!(mode_name(42), "mode 42");
    assert_eq!(mode_name(7), "DMR"); // printed "DIGI" in the manual, but it is DMR
    assert_eq!(mode_name(255), "mode 255");
}

// ---- the rig over a fake serial port that behaves like the radio
fn clock() -> Box<dyn FnMut() -> f64 + Send> {
    let mut t = 0.0;
    Box::new(move || {
        t += 0.1; // each loop "takes" 0.1 s, so timeouts end quickly
        t
    })
}

fn rig(op: &FakeOpener) -> Pmr171Rig {
    Pmr171Rig::open_full(op, "COM7", 115200, 1.0, clock()).unwrap()
}

#[test]
fn test_open_checks_radio_and_releases_ptt() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    let h = op.first();
    {
        let s = lock(&h);
        assert_eq!((s.port.as_str(), s.baud), ("COM7", 115200));
        assert_eq!(s.states_at_open, Some((false, false))); // RTS/DTR low before open
        assert_eq!(s.sent[0], frame(0x0B, &[]));
        assert_eq!(s.sent[1], frame(0x07, &[0x01]));
        assert!(!s.keyed);
    }
    assert_eq!(r.name(), "pmr171");
    r.close();
}

#[test]
fn test_ptt_is_inverted_on_the_wire() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    let h = op.first();
    r.ptt(true).unwrap();
    assert_eq!(lock(&h).sent.last().unwrap(), &frame(0x07, &[0x00]));
    assert!(lock(&h).keyed);
    r.ptt(false).unwrap();
    assert_eq!(lock(&h).sent.last().unwrap(), &frame(0x07, &[0x01]));
    assert!(!lock(&h).keyed);
}

#[test]
fn test_freq_and_mode() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    let h = op.first();
    assert_eq!(r.get_freq().unwrap(), Some(14_074_000.0));
    assert_eq!(r.get_mode().unwrap().as_deref(), Some("USB"));
    r.set_freq(14_230_000.4).unwrap();
    let ab = |h: &common::Fake| {
        let s = lock(h);
        (s.fa, s.fb)
    };
    assert_eq!(ab(&h), (14_230_000, 7_074_000)); // VFO B kept
    lock(&h).vfo_b = true;
    r.set_freq(3_630_000.0).unwrap();
    assert_eq!(ab(&h), (14_230_000, 3_630_000)); // VFO A kept
    assert_eq!(r.get_freq().unwrap(), Some(3_630_000.0));
    assert!(r.set_freq(-1.0).is_err());
    assert!(r.set_freq(f64::NAN).is_err());
    assert!(r.set_freq(1e12).is_err());
}

#[test]
fn test_get_mode_reads_the_active_vfo() {
    // (vfo_b, mode_a, mode_b, expect, sideband)
    let cases = [
        (false, 0, 1, "USB", true),
        (true, 0, 1, "LSB", true), // VFO B active: its mode, not VFO A's
        (false, 7, 0, "DMR", false), // front panel "DIGI"
        (false, 4, 0, "AM", false),
        (true, 0, 6, "NFM", false),
        (false, 3, 0, "CWL", false),
    ];
    for (vfo_b, mode_a, mode_b, expect, sideband) in cases {
        let op = FakeOpener::radio();
        let mut r = rig(&op);
        let h = op.first();
        {
            let mut s = lock(&h);
            s.vfo_b = vfo_b;
            s.mode_a = mode_a;
            s.mode_b = mode_b;
        }
        let m = r.get_mode().unwrap();
        assert_eq!(m.as_deref(), Some(expect));
        assert_eq!(lock(&h).sent.last().unwrap(), &frame(0x0B, &[]));
        assert_eq!(is_sideband_mode(m.as_deref()), Some(sideband));
    }
}

#[test]
fn test_mode_change_is_seen_on_the_next_read() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    let h = op.first();
    assert_eq!(r.get_mode().unwrap().as_deref(), Some("USB"));
    lock(&h).mode_a = 7;
    assert_eq!(r.get_mode().unwrap().as_deref(), Some("DMR"));
    lock(&h).mode_a = 1;
    assert_eq!(r.get_mode().unwrap().as_deref(), Some("LSB"));
}

#[test]
fn test_close_releases_and_closes() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    r.ptt(true).unwrap();
    r.close();
    let h = op.first();
    let s = lock(&h);
    assert!(!s.keyed && s.closed);
}

#[test]
fn drop_releases_ptt() {
    let op = FakeOpener::radio();
    {
        let mut r = rig(&op);
        r.ptt(true).unwrap();
    }
    let h = op.first();
    let s = lock(&h);
    assert!(!s.keyed && s.closed);
}

#[test]
fn test_no_reply_is_rigerror_and_port_closed() {
    let mut op = FakeOpener::radio();
    op.silent = true;
    let e = Pmr171Rig::open_full(&op, "COM7", 115200, 1.0, clock()).err().unwrap();
    assert!(e.0.contains("no reply"), "{e}");
    assert!(lock(&op.first()).closed);
}

#[test]
fn test_lost_echo_on_ptt_is_rigerror() {
    let op = FakeOpener::radio();
    let mut r = rig(&op);
    lock(&op.first()).silent = true;
    let e = r.ptt(true).unwrap_err();
    assert!(e.0.contains("0x07"), "{e}");
}

#[test]
fn test_open_failure_is_rigerror() {
    let mut op = FakeOpener::radio();
    op.fail_open = true;
    let e = Pmr171Rig::open_full(&op, "COM7", 115200, 1.0, clock()).err().unwrap();
    assert!(e.0.contains("COM7"), "{e}");
}

#[test]
fn garbage_and_corrupt_replies_are_rigerror() {
    // pure noise, a CRC-bad echo, a truncated frame and a too-short status all end in Err
    let mut bad_crc = frame(0x0B, &status_data(0, 0, 1, 1, 2, 0, true));
    *bad_crc.last_mut().unwrap() ^= 0x55;
    let short_status = frame(0x0B, &[0u8; 5]);
    let cases: Vec<Vec<u8>> = vec![
        vec![0xFF, 0x00, 0xA5, 0xA5, 0x13, 0x37, 0xA5],
        bad_crc.clone(),
        bad_crc[..9].to_vec(),
        short_status,
        vec![0xA5; 400],
        Vec::new(),
    ];
    for inject in cases {
        let mut op = FakeOpener::radio();
        op.inject = Some(inject);
        let e = Pmr171Rig::open_full(&op, "COM7", 115200, 1.0, clock()).err();
        assert!(e.is_some(), "garbage reply must fail the open");
        assert!(lock(&op.first()).closed);
    }
}

#[test]
fn test_factory_and_config() {
    let mut c = RigConfig { backend: Backend::Pmr171, serial_port: "COM7".into(), serial_baud: 38400, ..RigConfig::default() };
    let op = FakeOpener::radio();
    let r = make_rig_with(&c, &op).unwrap();
    assert_eq!(r.name(), "pmr171");
    assert_eq!(lock(&op.first()).baud, 38400);
    drop(r);
    c.serial_port.clear();
    let e = make_rig_with(&c, &op).err().unwrap();
    assert!(e.0.contains("serial port"), "{e}");
}
