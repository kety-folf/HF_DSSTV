//! Guohe PMR-171 CAT backend: binary frames over the radio's USB virtual COM port.
//!
//! Protocol (manual Appendix 2, Control Protocol V1.5, cross-checked with Hamlib's guohetec
//! driver):
//!
//! ```text
//! A5 A5 A5 A5 | length | command | data ... | CRC hi | CRC lo
//! ```
//!
//! `length` counts the bytes after it (command + data + 2 CRC bytes). The CRC is
//! CRC-16/CCITT-FALSE over the length byte up to the last data byte. Numbers are big-endian.
//!
//! Commands: 0x07 PTT (data 00 keys, 01 releases: inverted; echoed), 0x09 set freq (VFO A Hz
//! u32 + VFO B Hz u32, always both; echoed), 0x0B status (no data; reply: TX/RX, mode A,
//! mode B, freq A, freq B, active VFO, ...).
//!
//! Not verified on a real radio yet: the baud rate and the mode table order.
use std::time::Instant;

use hfstation::ports::{Rig, RigError};

use crate::serialio::{SerialLine, SerialOpener, SystemSerial};

pub const HEADER: [u8; 4] = [0xA5; 4];
pub const CMD_PTT: u8 = 0x07;
pub const CMD_SET_FREQ: u8 = 0x09;
pub const CMD_STATUS: u8 = 0x0B;
pub const PTT_KEY: u8 = 0x00;
pub const PTT_RELEASE: u8 = 0x01;
/// Index 7 is printed "DIGI" in the manual but is the radio's DMR mode, not a data/SSB mode:
/// HF_DSSTV must run in USB (0) or LSB (1).
pub const MODES: [&str; 9] = ["USB", "LSB", "CWR", "CWL", "AM", "WFM", "NFM", "DMR", "PKT"];
pub const DEFAULT_BAUD: u32 = 115200;
pub const REPLY_TIMEOUT_S: f64 = 1.0;

/// CRC-16/CCITT-FALSE: poly 0x1021, init 0xFFFF, no reflection, no final XOR.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// Build a frame. `data` is at most 252 bytes (a caller bug otherwise; never received data).
pub fn frame(cmd: u8, data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= 252, "PMR-171 frame data too long");
    let mut body = vec![(data.len() + 3) as u8, cmd];
    body.extend_from_slice(data);
    let c = crc16(&body);
    let mut out = HEADER.to_vec();
    out.extend_from_slice(&body);
    out.push((c >> 8) as u8);
    out.push((c & 0xFF) as u8);
    out
}

fn find_header(buf: &[u8]) -> Option<usize> {
    buf.windows(HEADER.len()).position(|w| w == HEADER)
}

/// Take every complete frame off the front of `buf` as (command, data).
///
/// Frames with a bad CRC or length are skipped (the parser re-syncs on the next header).
/// An incomplete frame at the end stays in `buf` for the next read. Never panics.
pub fn parse_frames(buf: &mut Vec<u8>) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    loop {
        let Some(i) = find_header(buf) else {
            let keep = HEADER.len() - 1; // a possible partial header
            if buf.len() > keep {
                buf.drain(..buf.len() - keep);
            }
            return out;
        };
        if i > 0 {
            buf.drain(..i);
        }
        if buf.len() < 5 {
            return out;
        }
        let n = buf[4] as usize;
        if n < 3 {
            buf.drain(..1);
            continue;
        }
        let total = 5 + n;
        if buf.len() < total {
            return out;
        }
        let got = ((buf[total - 2] as u16) << 8) | buf[total - 1] as u16;
        if crc16(&buf[4..total - 2]) != got {
            buf.drain(..1);
            continue;
        }
        out.push((buf[5], buf[6..total - 2].to_vec()));
        buf.drain(..total);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub transmitting: bool,
    pub mode_a: u8,
    pub mode_b: u8,
    pub freq_a: u32,
    pub freq_b: u32,
    /// True when VFO B is the active VFO.
    pub vfo_b: bool,
}

impl Status {
    pub fn freq(&self) -> u32 {
        if self.vfo_b {
            self.freq_b
        } else {
            self.freq_a
        }
    }

    pub fn mode(&self) -> u8 {
        if self.vfo_b {
            self.mode_b
        } else {
            self.mode_a
        }
    }
}

/// Status reply data (the bytes after command 0x0B). Only the first 12 bytes are used
/// (frame offsets 6-17, as Hamlib does), so shorter firmware replies still work.
pub fn parse_status(data: &[u8]) -> Result<Status, RigError> {
    if data.len() < 12 {
        return Err(RigError(format!("PMR-171 status reply too short ({} data bytes)", data.len())));
    }
    let be = |s: &[u8]| u32::from_be_bytes([s[0], s[1], s[2], s[3]]);
    Ok(Status {
        transmitting: data[0] != 0,
        mode_a: data[1],
        mode_b: data[2],
        freq_a: be(&data[3..7]),
        freq_b: be(&data[7..11]),
        vfo_b: data[11] != 0,
    })
}

pub fn mode_name(code: u8) -> String {
    match MODES.get(code as usize) {
        Some(m) => (*m).to_string(),
        None => format!("mode {code}"),
    }
}

/// PTT, frequency and mode over the PMR-171's own CAT port (no Digirig needed).
pub struct Pmr171Rig {
    port: String,
    baud: u32,
    timeout_s: f64,
    clock: Box<dyn FnMut() -> f64 + Send>,
    ser: Box<dyn SerialLine>,
    buf: Vec<u8>,
    closed: bool,
}

impl Pmr171Rig {
    pub fn open(port: &str, baud: u32) -> Result<Self, RigError> {
        Self::open_with(&SystemSerial, port, baud)
    }

    pub fn open_with(opener: &dyn SerialOpener, port: &str, baud: u32) -> Result<Self, RigError> {
        let t0 = Instant::now();
        Self::open_full(opener, port, baud, REPLY_TIMEOUT_S, Box::new(move || t0.elapsed().as_secs_f64()))
    }

    /// Like [`open_with`](Self::open_with) with an injected reply timeout and clock (tests).
    pub fn open_full(
        opener: &dyn SerialOpener,
        port: &str,
        baud: u32,
        timeout_s: f64,
        clock: Box<dyn FnMut() -> f64 + Send>,
    ) -> Result<Self, RigError> {
        // Open with RTS and DTR low: some CAT ports also key on a control line.
        let ser = opener
            .open(port, baud, false, false)
            .map_err(|e| RigError(format!("PMR-171: cannot open {port}: {e}")))?;
        let mut rig =
            Pmr171Rig { port: port.to_string(), baud, timeout_s, clock, ser, buf: Vec::new(), closed: false };
        let init = rig.status().and_then(|_| rig.ptt(false)); // the radio answers; never start keyed
        if let Err(e) = init {
            let _ = rig.ser.close();
            rig.closed = true;
            return Err(e);
        }
        Ok(rig)
    }

    pub fn baud(&self) -> u32 {
        self.baud
    }

    fn request(&mut self, cmd: u8, data: &[u8]) -> Result<Vec<u8>, RigError> {
        let port = self.port.clone();
        let wfail = |e: std::io::Error| {
            RigError(format!("PMR-171: writing command 0x{cmd:02X} to {port} failed: {e}"))
        };
        self.ser.clear_input().map_err(wfail)?;
        self.buf.clear();
        self.ser.write_all(&frame(cmd, data)).map_err(wfail)?;
        let deadline = (self.clock)() + self.timeout_s;
        let mut chunk = [0u8; 64];
        loop {
            let n = self
                .ser
                .read(&mut chunk)
                .map_err(|e| RigError(format!("PMR-171: reading from {} failed: {e}", self.port)))?;
            if n > 0 {
                self.buf.extend_from_slice(&chunk[..n.min(chunk.len())]);
                for (got, payload) in parse_frames(&mut self.buf) {
                    if got == cmd {
                        return Ok(payload);
                    }
                }
            }
            if (self.clock)() >= deadline {
                return Err(RigError(format!(
                    "PMR-171: no reply to command 0x{cmd:02X} on {} within {} s (check the port and that the radio is on)",
                    self.port, self.timeout_s
                )));
            }
        }
    }

    pub fn status(&mut self) -> Result<Status, RigError> {
        let data = self.request(CMD_STATUS, &[])?;
        parse_status(&data)
    }

    /// Un-key and close the port, reporting failures (the trait `close` cannot).
    pub fn close_checked(&mut self) -> Result<(), RigError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let unkey = self.ptt(false); // always release on exit
        let close = self
            .ser
            .close()
            .map_err(|e| RigError(format!("PMR-171: closing {} failed: {e}", self.port)));
        close.and(unkey)
    }
}

impl Rig for Pmr171Rig {
    fn name(&self) -> &str {
        "pmr171"
    }

    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        // inverted on this radio: 00 keys, 01 releases
        self.request(CMD_PTT, &[if on { PTT_KEY } else { PTT_RELEASE }]).map(|_| ())
    }

    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        Ok(Some(self.status()?.freq() as f64))
    }

    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        // 0x09 always sets both VFOs: keep the one we are not changing
        let st = self.status()?;
        let r = hz.round_ties_even();
        if !(0.0..=u32::MAX as f64).contains(&r) {
            return Err(RigError(format!("PMR-171: frequency {hz} Hz out of range")));
        }
        let hz = r as u32;
        let (a, b) = if st.vfo_b { (st.freq_a, hz) } else { (hz, st.freq_b) };
        let mut data = a.to_be_bytes().to_vec();
        data.extend_from_slice(&b.to_be_bytes());
        self.request(CMD_SET_FREQ, &data).map(|_| ())
    }

    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        Ok(Some(mode_name(self.status()?.mode())))
    }

    fn close(&mut self) {
        let _ = self.close_checked();
    }
}

impl Drop for Pmr171Rig {
    fn drop(&mut self) {
        let _ = self.close_checked(); // never leave the radio keyed
    }
}
