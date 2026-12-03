//! Test doubles: a fake serial line (and radio) behind `SerialLine`. No test opens a real port.
#![allow(dead_code)]
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use hfrig::pmr171::{frame, parse_frames};
use hfrig::{SerialLine, SerialOpener};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub struct FakeState {
    pub port: String,
    pub baud: u32,
    /// (name, level) for every "rts"/"dtr" write after open.
    pub history: Vec<(&'static str, bool)>,
    pub states_at_open: Option<(bool, bool)>,
    pub rts: bool,
    pub dtr: bool,
    pub closed: bool,
    pub fail_set_after_open: bool,
    /// Every frame-sized write the rig made.
    pub sent: Vec<Vec<u8>>,
    pub out: VecDeque<u8>,
    // radio model
    pub radio: bool,
    pub silent: bool,
    pub keyed: bool,
    pub fa: u32,
    pub fb: u32,
    pub vfo_b: bool,
    pub mode_a: u8,
    pub mode_b: u8,
    /// Bytes to hand out instead of any radio reply (garbage-input tests).
    pub inject: Option<Vec<u8>>,
}

pub type Fake = Arc<Mutex<FakeState>>;

pub fn status_data(tx: u8, mode_a: u8, mode_b: u8, fa: u32, fb: u32, vfo_b: u8, full: bool) -> Vec<u8> {
    let mut d = vec![tx, mode_a, mode_b];
    d.extend_from_slice(&fa.to_be_bytes());
    d.extend_from_slice(&fb.to_be_bytes());
    d.push(vfo_b);
    if full {
        d.extend_from_slice(&[0u8; 12]);
    }
    d
}

pub struct FakeLine(pub Fake);

impl FakeLine {
    fn check(&self) -> io::Result<()> {
        let s = lock(&self.0);
        if s.fail_set_after_open {
            return Err(io::Error::new(io::ErrorKind::Other, "set failed"));
        }
        Ok(())
    }
}

impl SerialLine for FakeLine {
    fn set_rts(&mut self, level: bool) -> io::Result<()> {
        self.check()?;
        let mut s = lock(&self.0);
        s.rts = level;
        s.history.push(("rts", level));
        Ok(())
    }

    fn set_dtr(&mut self, level: bool) -> io::Result<()> {
        self.check()?;
        let mut s = lock(&self.0);
        s.dtr = level;
        s.history.push(("dtr", level));
        Ok(())
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut s = lock(&self.0);
        s.sent.push(data.to_vec());
        if !s.radio || s.silent {
            return Ok(());
        }
        if let Some(bytes) = s.inject.clone() {
            s.out.extend(bytes);
            return Ok(());
        }
        let mut buf = data.to_vec();
        for (cmd, payload) in parse_frames(&mut buf) {
            match cmd {
                0x07 => {
                    s.keyed = payload == [0x00];
                    s.out.extend(frame(0x07, &payload));
                }
                0x09 if payload.len() >= 8 => {
                    s.fa = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    s.fb = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                    s.out.extend(frame(0x09, &payload));
                }
                0x0B => {
                    let d = status_data(s.keyed as u8, s.mode_a, s.mode_b, s.fa, s.fb, s.vfo_b as u8, true);
                    s.out.extend(frame(0x0B, &d));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut s = lock(&self.0);
        let n = buf.len().min(s.out.len());
        for b in buf.iter_mut().take(n) {
            *b = s.out.pop_front().unwrap_or(0);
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

/// Opener handing out `FakeLine`s; `instances` keeps a handle to each for inspection.
pub struct FakeOpener {
    pub instances: Arc<Mutex<Vec<Fake>>>,
    pub fail_open: bool,
    pub radio: bool,
    pub silent: bool,
    pub fail_set_after_open: bool,
    pub inject: Option<Vec<u8>>,
}

impl FakeOpener {
    pub fn new() -> Self {
        FakeOpener {
            instances: Arc::default(),
            fail_open: false,
            radio: false,
            silent: false,
            fail_set_after_open: false,
            inject: None,
        }
    }

    /// A fake PMR-171 radio on the line.
    pub fn radio() -> Self {
        FakeOpener { radio: true, ..FakeOpener::new() }
    }

    pub fn first(&self) -> Fake {
        lock(&self.instances)[0].clone()
    }
}

impl SerialOpener for FakeOpener {
    fn open(&self, port: &str, baud: u32, rts: bool, dtr: bool) -> io::Result<Box<dyn SerialLine>> {
        if self.fail_open {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such port"));
        }
        let st = FakeState {
            port: port.to_string(),
            baud,
            states_at_open: Some((rts, dtr)),
            rts,
            dtr,
            fail_set_after_open: self.fail_set_after_open,
            radio: self.radio,
            silent: self.silent,
            fa: 14_074_000,
            fb: 7_074_000,
            mode_a: 0,
            mode_b: 1,
            inject: self.inject.clone(),
            ..FakeState::default()
        };
        let h: Fake = Arc::new(Mutex::new(st));
        lock(&self.instances).push(h.clone());
        Ok(Box::new(FakeLine(h)))
    }
}
