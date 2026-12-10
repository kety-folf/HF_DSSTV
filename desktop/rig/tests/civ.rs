//! CI-V backend tests against a fake radio. No test opens a real port.
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use hfrig::civ::{bcd_to_freq, frame, freq_to_bcd, mode_name, parse_frames, CivRig, Frame, CONTROLLER};
use hfrig::{make_rig_with, Rig, SerialLine, SerialOpener};
use hfstation::config::{Backend, RigConfig};
use hfstation::rigmode::is_sideband_mode;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A CI-V radio at `addr`: answers 03/04/05/1C 00, optionally echoing what it is sent first
/// (a one-wire CI-V bus) and answering PTT the X108G way (1C instead of FB).
struct Radio {
    addr: u8,
    freq: u64,
    mode: u8,
    keyed: bool,
    echo: bool,
    ptt_quirk: bool,
    refuse: bool,
    silent: bool,
    /// Sent before every reply: noise, broadcasts, frames for other radios.
    prefix: Vec<u8>,
    sent: Vec<Vec<u8>>,
    out: VecDeque<u8>,
    rts_dtr_at_open: Option<(bool, bool)>,
    baud: u32,
    closed: bool,
}

impl Radio {
    fn new(addr: u8) -> Self {
        Radio {
            addr,
            freq: 14_230_000,
            mode: 0x01,
            keyed: false,
            echo: false,
            ptt_quirk: false,
            refuse: false,
            silent: false,
            prefix: Vec::new(),
            sent: Vec::new(),
            out: VecDeque::new(),
            rts_dtr_at_open: None,
            baud: 0,
            closed: false,
        }
    }

    fn reply(&mut self, payload: &[u8]) {
        let mut f = vec![0xFE, 0xFE, CONTROLLER, self.addr];
        f.extend_from_slice(payload);
        f.push(0xFD);
        self.out.extend(f);
    }

    fn handle(&mut self, data: &[u8]) {
        self.sent.push(data.to_vec());
        if self.echo {
            self.out.extend(data.iter().copied());
        }
        if self.silent {
            return;
        }
        self.out.extend(self.prefix.clone());
        let mut buf = data.to_vec();
        for f in parse_frames(&mut buf) {
            if f.to != self.addr {
                continue;
            }
            if self.refuse {
                self.reply(&[0xFA]);
                continue;
            }
            match f.payload.as_slice() {
                [0x03] => {
                    let mut p = vec![0x03];
                    p.extend(freq_to_bcd(self.freq).unwrap());
                    self.reply(&p);
                }
                [0x04] => {
                    let m = self.mode;
                    self.reply(&[0x04, m, 0x01]);
                }
                [0x05, rest @ ..] => {
                    self.freq = bcd_to_freq(rest).unwrap();
                    self.reply(&[0xFB]);
                }
                [0x1C, 0x00, on] => {
                    self.keyed = *on == 1;
                    if self.ptt_quirk {
                        self.reply(&[0x1C, 0x00, *on]);
                    } else {
                        self.reply(&[0xFB]);
                    }
                }
                _ => self.reply(&[0xFA]),
            }
        }
    }
}

struct Line(Arc<Mutex<Radio>>);

impl SerialLine for Line {
    fn set_rts(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_dtr(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        lock(&self.0).handle(data);
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut r = lock(&self.0);
        // hand out at most 3 bytes per read: frames arrive in pieces
        let n = buf.len().min(r.out.len()).min(3);
        for b in buf.iter_mut().take(n) {
            *b = r.out.pop_front().unwrap();
        }
        Ok(n)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        lock(&self.0).out.clear();
        Ok(())
    }
    fn close(&mut self) -> io::Result<()> {
        lock(&self.0).closed = true;
        Ok(())
    }
}

struct Opener(Arc<Mutex<Radio>>);

impl SerialOpener for Opener {
    fn open(&self, _port: &str, baud: u32, rts: bool, dtr: bool) -> io::Result<Box<dyn SerialLine>> {
        let mut r = lock(&self.0);
        r.rts_dtr_at_open = Some((rts, dtr));
        r.baud = baud;
        Ok(Box::new(Line(self.0.clone())))
    }
}

fn radio(r: Radio) -> (Arc<Mutex<Radio>>, Opener) {
    let a = Arc::new(Mutex::new(r));
    (a.clone(), Opener(a))
}

/// A clock that moves 0.02 s per call (50 reads per 1 s timeout), so a silent radio times out quickly.
fn fast_clock() -> Box<dyn FnMut() -> f64 + Send> {
    let mut t = 0.0;
    Box::new(move || {
        t += 0.02;
        t
    })
}

fn open(op: &Opener, addr: u8) -> Result<CivRig, hfrig::RigError> {
    CivRig::open_full(op, "COM9", 19200, addr, 1.0, fast_clock())
}

// ---- framing and BCD (Icom CI-V reference examples)
#[test]
fn frames_match_the_ci_v_layout() {
    assert_eq!(frame(0xA4, 0x1C, &[0x00, 0x01]), [0xFE, 0xFE, 0xA4, 0xE0, 0x1C, 0x00, 0x01, 0xFD]);
    assert_eq!(frame(0x88, 0x03, &[]), [0xFE, 0xFE, 0x88, 0xE0, 0x03, 0xFD]);
}

#[test]
fn bcd_round_trips_and_matches_the_manual_example() {
    // 14.230.000 Hz -> 00 00 23 14 00 (least significant byte first)
    assert_eq!(freq_to_bcd(14_230_000).unwrap(), [0x00, 0x00, 0x23, 0x14, 0x00]);
    assert_eq!(freq_to_bcd(7_074_123).unwrap(), [0x23, 0x41, 0x07, 0x07, 0x00]);
    for hz in [0, 1, 1_800_000, 7_074_123, 28_120_050, 9_999_999_999] {
        assert_eq!(bcd_to_freq(&freq_to_bcd(hz).unwrap()).unwrap(), hz);
    }
    assert!(freq_to_bcd(10_000_000_000).is_err());
    assert!(bcd_to_freq(&[0x0A, 0, 0, 0, 0]).is_err());
    assert!(bcd_to_freq(&[]).is_err());
}

#[test]
fn parser_takes_frames_in_pieces_skips_noise_and_keeps_the_tail() {
    let a = frame(0xA4, 0x03, &[]);
    let mut buf = vec![0x12, 0xFD, 0xFE];
    buf.extend(&a);
    buf.extend([0xFE, 0xFE, 0xFE, 0xE0, 0xA4, 0xFB, 0xFD]); // three FE
    buf.extend(&a[..4]);
    let got = parse_frames(&mut buf);
    assert_eq!(
        got,
        vec![
            Frame { to: 0xA4, from: 0xE0, payload: vec![0x03] },
            Frame { to: 0xE0, from: 0xA4, payload: vec![0xFB] }
        ]
    );
    assert_eq!(buf, &a[..4]);
    buf.extend(&a[4..]);
    assert_eq!(parse_frames(&mut buf).len(), 1);
    assert!(buf.is_empty());
}

#[test]
fn parser_drops_a_cut_frame_and_never_panics_on_garbage() {
    // a frame cut short by the next preamble: only the whole one comes out
    let mut buf = vec![0xFE, 0xFE, 0xE0, 0xA4, 0x03, 0x00];
    buf.extend(frame(0xA4, 0x04, &[]));
    assert_eq!(parse_frames(&mut buf), vec![Frame { to: 0xA4, from: 0xE0, payload: vec![0x04] }]);

    let mut x: u32 = 0x9E37_79B9;
    let mut next = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        (x >> 24) as u8
    };
    for round in 0..300 {
        let mut buf = Vec::new();
        for _ in 0..(round % 120) {
            match next() % 5 {
                0 => buf.extend([0xFE, 0xFE]),
                1 => buf.push(0xFD),
                _ => buf.push(next()),
            }
        }
        let _ = parse_frames(&mut buf);
        assert!(buf.len() <= 70, "the buffer is bounded");
    }
}

#[test]
fn mode_names_the_engine_understands() {
    assert_eq!(is_sideband_mode(Some(&mode_name(0x01))), Some(true));
    assert_eq!(is_sideband_mode(Some(&mode_name(0x00))), Some(true));
    assert_eq!(is_sideband_mode(Some(&mode_name(0x05))), Some(false));
    assert_eq!(mode_name(0x42), "mode 42");
}

// ---- the rig
#[test]
fn opens_reads_and_never_starts_keyed() {
    let (r, op) = radio(Radio { keyed: true, ..Radio::new(0xA4) });
    let mut rig = open(&op, 0xA4).unwrap();
    {
        let r = lock(&r);
        assert_eq!(r.rts_dtr_at_open, Some((false, false)), "control lines low: some ports key on them");
        assert_eq!(r.baud, 19200);
        assert!(!r.keyed, "open releases PTT");
    }
    assert_eq!(rig.name(), "civ");
    assert_eq!(rig.get_freq().unwrap(), Some(14_230_000.0));
    assert_eq!(rig.get_mode().unwrap().as_deref(), Some("USB"));
}

#[test]
fn keys_unkeys_and_sets_the_frequency() {
    let (r, op) = radio(Radio::new(0x88));
    let mut rig = open(&op, 0x88).unwrap();
    rig.ptt(true).unwrap();
    assert!(lock(&r).keyed);
    assert_eq!(lock(&r).sent.last().unwrap(), &frame(0x88, 0x1C, &[0x00, 0x01]));
    rig.ptt(false).unwrap();
    assert!(!lock(&r).keyed);
    rig.set_freq(7_074_000.4).unwrap();
    assert_eq!(lock(&r).freq, 7_074_000);
    assert!(rig.set_freq(-1.0).is_err());
}

#[test]
fn works_through_an_echoing_bus_noise_and_other_radios() {
    let mut other = vec![0x00, 0x55, 0xFE, 0xFE, 0x00, 0xA4, 0x00, 0x00, 0x00, 0x23, 0x14, 0x00, 0xFD]; // broadcast
    other.extend([0xFE, 0xFE, 0xE0, 0x94, 0xFB, 0xFD]); // another radio answering
    let (r, op) = radio(Radio { echo: true, prefix: other, ..Radio::new(0xA4) });
    let mut rig = open(&op, 0xA4).unwrap();
    rig.ptt(true).unwrap();
    assert!(lock(&r).keyed);
    assert_eq!(rig.get_freq().unwrap(), Some(14_230_000.0));
}

#[test]
fn the_xiegu_ptt_reply_counts_as_ok() {
    let (r, op) = radio(Radio { ptt_quirk: true, ..Radio::new(0x70) });
    let mut rig = open(&op, 0x70).unwrap();
    rig.ptt(true).unwrap();
    assert!(lock(&r).keyed);
}

#[test]
fn a_refusal_and_a_silent_radio_are_errors_and_close_the_port() {
    let (r, op) = radio(Radio { refuse: true, ..Radio::new(0xA4) });
    let e = open(&op, 0xA4).err().unwrap();
    assert!(e.0.contains("refused"), "{e}");
    assert!(lock(&r).closed);

    let (r, op) = radio(Radio { silent: true, ..Radio::new(0xA4) });
    let e = open(&op, 0xA4).err().unwrap();
    assert!(e.0.contains("no reply") && e.0.contains("A4"), "{e}");
    assert!(lock(&r).closed);

    // the wrong address: the radio never answers
    let (_r, op) = radio(Radio::new(0x88));
    assert!(open(&op, 0xA4).err().unwrap().0.contains("no reply"));
}

#[test]
fn a_controller_or_broadcast_address_is_refused_before_opening() {
    for addr in [0x00, 0xE0, 0xFE] {
        let (r, op) = radio(Radio::new(0xA4));
        assert!(open(&op, addr).is_err());
        assert!(lock(&r).rts_dtr_at_open.is_none(), "no port opened");
    }
}

#[test]
fn dropping_the_rig_releases_ptt() {
    let (r, op) = radio(Radio::new(0xA4));
    let mut rig = open(&op, 0xA4).unwrap();
    rig.ptt(true).unwrap();
    drop(rig);
    let r = lock(&r);
    assert!(!r.keyed && r.closed);
}

#[test]
fn the_factory_opens_civ_with_the_configured_address_and_baud() {
    let (r, op) = radio(Radio::new(0x88));
    let c = RigConfig {
        backend: Backend::Civ,
        serial_port: "COM9".into(),
        serial_baud: 19200,
        civ_addr: 0x88,
        ..RigConfig::default()
    };
    let mut rig = make_rig_with(&c, &op).unwrap();
    assert_eq!(rig.name(), "civ");
    assert_eq!(lock(&r).baud, 19200);
    rig.close();

    let none = RigConfig { serial_port: String::new(), ..c };
    let (r, op) = radio(Radio::new(0x88));
    assert!(make_rig_with(&none, &op).err().unwrap().0.contains("serial port"));
    assert!(lock(&r).rts_dtr_at_open.is_none());
}
