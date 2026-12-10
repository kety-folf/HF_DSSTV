//! Icom CI-V CAT backend: the Xiegu radios (X6100, X6200, G90, X5105, X108G) and Icom rigs,
//! over the radio's USB virtual COM port or a CI-V interface.
//!
//! Frames (Icom CI-V; Hamlib's `rigs/icom/xiegu.c` for the Xiegu details):
//!
//! ```text
//! FE FE | to | from | command | data ... | FD
//! ```
//!
//! The controller (this app) is 0xE0; the radio's address is set in its menu (defaults in
//! [`RADIOS`]). Commands used: 0x03 read frequency, 0x04 read mode, 0x05 set frequency, 0x1C 0x00
//! PTT (data 01 keys, 00 releases). Frequencies are 5 bytes of BCD, least significant first.
//! A set command answers FB (OK) or FA (refused); the Xiegu X108G family answers PTT with its own
//! 1C frame instead of FB, which counts as OK. On a one-wire CI-V bus (G90, X5105 through a
//! CI-V cable) the radio's port also hands back what we sent: frames addressed to the radio and
//! transceive broadcasts (to 0x00) are skipped.
//!
//! Not verified on a real radio yet.
use std::time::Instant;

use hfstation::ports::{Rig, RigError};

use crate::serialio::{SerialLine, SerialOpener, SystemSerial};

pub const PREAMBLE: u8 = 0xFE;
pub const END: u8 = 0xFD;
/// The controller's address (the usual PC address, also Hamlib's).
pub const CONTROLLER: u8 = 0xE0;
pub const CMD_READ_FREQ: u8 = 0x03;
pub const CMD_READ_MODE: u8 = 0x04;
pub const CMD_SET_FREQ: u8 = 0x05;
pub const CMD_PTT: u8 = 0x1C;
pub const SUB_PTT: u8 = 0x00;
pub const ACK_OK: u8 = 0xFB;
pub const ACK_NG: u8 = 0xFA;
pub const DEFAULT_BAUD: u32 = 19200;
pub const DEFAULT_ADDR: u8 = 0xA4;
pub const REPLY_TIMEOUT_S: f64 = 1.0;
/// Longest frame kept while waiting for its end byte: anything longer is noise.
const MAX_FRAME: usize = 64;

/// Radio presets for the settings pickers: (label, default CI-V address, baud).
pub const RADIOS: [(&str, u8, u32); 3] = [
    ("Xiegu X6100 / X6200", 0xA4, 19200),
    ("Xiegu G90", 0x88, 19200),
    ("Xiegu X5105 / X108G", 0x70, 19200),
];

/// The preset whose address is `addr`, if any.
pub fn radio_label(addr: u8) -> Option<&'static str> {
    RADIOS.iter().find(|r| r.1 == addr).map(|r| r.0)
}

/// Build a frame from the controller to `to`.
pub fn frame(to: u8, cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![PREAMBLE, PREAMBLE, to, CONTROLLER, cmd];
    out.extend_from_slice(data);
    out.push(END);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub to: u8,
    pub from: u8,
    /// The command byte and its data (for a reply: FB, FA, or the command echoed with data).
    pub payload: Vec<u8>,
}

/// Take every complete frame off the front of `buf`. Bytes before a preamble, empty frames
/// and frames that run past [`MAX_FRAME`] without an end byte are dropped; an incomplete
/// frame at the end stays in `buf`. Never panics.
pub fn parse_frames(buf: &mut Vec<u8>) -> Vec<Frame> {
    let mut out = Vec::new();
    loop {
        let Some(i) = buf.windows(2).position(|w| w == [PREAMBLE, PREAMBLE]) else {
            // keep a lone trailing FE: it may be the first half of a preamble
            let keep = usize::from(buf.last() == Some(&PREAMBLE));
            buf.drain(..buf.len() - keep);
            return out;
        };
        buf.drain(..i);
        // some radios send more than two FE
        let start = buf.iter().position(|&b| b != PREAMBLE).unwrap_or(buf.len());
        let Some(end) = buf[start..].iter().position(|&b| b == END).map(|e| start + e) else {
            if buf.len() > MAX_FRAME {
                buf.drain(..2); // no end in sight: resync on the next preamble
                continue;
            }
            return out;
        };
        let body = &buf[start..end];
        // a preamble inside the body means the first frame was cut short: start again there
        if let Some(p) = body.windows(2).position(|w| w == [PREAMBLE, PREAMBLE]) {
            buf.drain(..start + p);
            continue;
        }
        if body.len() >= 3 {
            out.push(Frame { to: body[0], from: body[1], payload: body[2..].to_vec() });
        }
        buf.drain(..=end);
    }
}

/// A frequency as CI-V BCD: 5 bytes, least significant first.
pub fn freq_to_bcd(hz: u64) -> Result<[u8; 5], RigError> {
    if hz > 9_999_999_999 {
        return Err(RigError(format!("CI-V: frequency {hz} Hz out of range")));
    }
    let mut out = [0u8; 5];
    let mut n = hz;
    for b in &mut out {
        let lo = (n % 10) as u8;
        n /= 10;
        let hi = (n % 10) as u8;
        n /= 10;
        *b = (hi << 4) | lo;
    }
    Ok(out)
}

/// CI-V BCD (least significant byte first, any length up to 8 bytes) to Hz.
pub fn bcd_to_freq(data: &[u8]) -> Result<u64, RigError> {
    if data.is_empty() || data.len() > 8 {
        return Err(RigError(format!("CI-V: frequency reply has {} bytes", data.len())));
    }
    let mut hz: u64 = 0;
    for &b in data.iter().rev() {
        let (hi, lo) = (b >> 4, b & 0x0F);
        if hi > 9 || lo > 9 {
            return Err(RigError(format!("CI-V: frequency reply is not BCD ({b:02X})")));
        }
        hz = hz * 100 + u64::from(hi) * 10 + u64::from(lo);
    }
    Ok(hz)
}

pub fn mode_name(code: u8) -> String {
    match code {
        0x00 => "LSB".into(),
        0x01 => "USB".into(),
        0x02 => "AM".into(),
        0x03 => "CW".into(),
        0x04 => "RTTY".into(),
        0x05 => "FM".into(),
        0x06 => "WFM".into(),
        0x07 => "CW-R".into(),
        0x08 => "RTTY-R".into(),
        0x17 => "DV".into(),
        c => format!("mode {c:02X}"),
    }
}

/// PTT, frequency and mode over CI-V.
pub struct CivRig {
    port: String,
    addr: u8,
    timeout_s: f64,
    clock: Box<dyn FnMut() -> f64 + Send>,
    ser: Box<dyn SerialLine>,
    buf: Vec<u8>,
    closed: bool,
}

impl CivRig {
    pub fn open(port: &str, baud: u32, addr: u8) -> Result<Self, RigError> {
        Self::open_with(&SystemSerial, port, baud, addr)
    }

    pub fn open_with(opener: &dyn SerialOpener, port: &str, baud: u32, addr: u8) -> Result<Self, RigError> {
        let t0 = Instant::now();
        Self::open_full(opener, port, baud, addr, REPLY_TIMEOUT_S, Box::new(move || t0.elapsed().as_secs_f64()))
    }

    /// Like [`open_with`](Self::open_with) with an injected reply timeout and clock (tests).
    pub fn open_full(
        opener: &dyn SerialOpener,
        port: &str,
        baud: u32,
        addr: u8,
        timeout_s: f64,
        clock: Box<dyn FnMut() -> f64 + Send>,
    ) -> Result<Self, RigError> {
        if addr == CONTROLLER || addr == 0x00 || addr >= PREAMBLE {
            return Err(RigError(format!("CI-V: address {addr:02X}h cannot be a radio's address")));
        }
        // Open with RTS and DTR low: the X6100's second port and many CI-V cables key on them.
        let ser = opener
            .open(port, baud, false, false)
            .map_err(|e| RigError(format!("CI-V: cannot open {port}: {e}")))?;
        let mut rig = CivRig { port: port.to_string(), addr, timeout_s, clock, ser, buf: Vec::new(), closed: false };
        let init = rig.read_freq().and_then(|_| rig.ptt(false)); // the radio answers; never start keyed
        if let Err(e) = init {
            let _ = rig.ser.close();
            rig.closed = true;
            return Err(e);
        }
        Ok(rig)
    }

    pub fn addr(&self) -> u8 {
        self.addr
    }

    /// Send a command and return the radio's reply payload (FB / FA / the command with data).
    fn request(&mut self, cmd: u8, data: &[u8]) -> Result<Vec<u8>, RigError> {
        let port = self.port.clone();
        let wfail = |e: std::io::Error| RigError(format!("CI-V: writing command {cmd:02X}h to {port} failed: {e}"));
        self.ser.clear_input().map_err(wfail)?;
        self.buf.clear();
        self.ser.write_all(&frame(self.addr, cmd, data)).map_err(wfail)?;
        let deadline = (self.clock)() + self.timeout_s;
        let mut chunk = [0u8; 64];
        loop {
            let n = self
                .ser
                .read(&mut chunk)
                .map_err(|e| RigError(format!("CI-V: reading from {} failed: {e}", self.port)))?;
            if n > 0 {
                self.buf.extend_from_slice(&chunk[..n.min(chunk.len())]);
                for f in parse_frames(&mut self.buf) {
                    // skip our own echo and broadcasts: only the radio talking to us
                    if f.to != CONTROLLER || f.from != self.addr {
                        continue;
                    }
                    match f.payload.first() {
                        Some(&b) if b == ACK_OK || b == ACK_NG || b == cmd => return Ok(f.payload),
                        _ => {}
                    }
                }
            }
            if (self.clock)() >= deadline {
                return Err(RigError(format!(
                    "CI-V: no reply from address {:02X}h to command {cmd:02X}h on {} within {} s \
                     (check the port, the baud rate, the radio's CI-V address, and that it is on)",
                    self.addr, self.port, self.timeout_s
                )));
            }
        }
    }

    /// A set command: FB, or the command echoed back (Xiegu PTT), is OK; FA is refused.
    fn set(&mut self, cmd: u8, data: &[u8], what: &str) -> Result<(), RigError> {
        let r = self.request(cmd, data)?;
        match r.first() {
            Some(&ACK_NG) => Err(RigError(format!("CI-V: the radio refused {what}"))),
            _ => Ok(()),
        }
    }

    /// A read command: the reply's data after the command byte.
    fn read(&mut self, cmd: u8, what: &str) -> Result<Vec<u8>, RigError> {
        let r = self.request(cmd, &[])?;
        match r.first() {
            Some(&b) if b == cmd => Ok(r[1..].to_vec()),
            _ => Err(RigError(format!("CI-V: the radio refused to report {what}"))),
        }
    }

    pub fn read_freq(&mut self) -> Result<u64, RigError> {
        let data = self.read(CMD_READ_FREQ, "the frequency")?;
        bcd_to_freq(&data)
    }

    /// Un-key and close the port, reporting failures (the trait `close` cannot).
    pub fn close_checked(&mut self) -> Result<(), RigError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let unkey = self.ptt(false); // always release on exit
        let close = self.ser.close().map_err(|e| RigError(format!("CI-V: closing {} failed: {e}", self.port)));
        close.and(unkey)
    }
}

impl Rig for CivRig {
    fn name(&self) -> &str {
        "civ"
    }

    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        let what = if on { "to key" } else { "to unkey" };
        self.set(CMD_PTT, &[SUB_PTT, u8::from(on)], what)
    }

    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        Ok(Some(self.read_freq()? as f64))
    }

    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        let r = hz.round_ties_even();
        if !(0.0..=9_999_999_999.0).contains(&r) {
            return Err(RigError(format!("CI-V: frequency {hz} Hz out of range")));
        }
        let bcd = freq_to_bcd(r as u64)?;
        self.set(CMD_SET_FREQ, &bcd, "the frequency")
    }

    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        let data = self.read(CMD_READ_MODE, "the mode")?;
        match data.first() {
            Some(&m) => Ok(Some(mode_name(m))),
            None => Err(RigError("CI-V: empty mode reply".into())),
        }
    }

    fn close(&mut self) {
        let _ = self.close_checked();
    }
}

impl Drop for CivRig {
    fn drop(&mut self) {
        let _ = self.close_checked(); // never leave the radio keyed
    }
}
