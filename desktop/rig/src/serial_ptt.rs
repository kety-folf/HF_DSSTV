//! Serial-port RTS/DTR PTT backend.
use hfstation::config::Line;
use hfstation::ports::{Rig, RigError};

use crate::serialio::{SerialLine, SerialOpener, SystemSerial};

/// Baud rate is irrelevant for control-line PTT.
const PTT_BAUD: u32 = 9600;

pub struct SerialPttRig {
    port: String,
    line: Line,
    invert: bool,
    ser: Box<dyn SerialLine>,
    closed: bool,
}

impl SerialPttRig {
    /// Open the real port with both lines preset inactive (the non-PTT line low).
    pub fn open(port: &str, line: Line, invert: bool) -> Result<Self, RigError> {
        Self::open_with(&SystemSerial, port, line, invert)
    }

    pub fn open_with(opener: &dyn SerialOpener, port: &str, line: Line, invert: bool) -> Result<Self, RigError> {
        let rts = if line == Line::Rts { invert } else { false };
        let dtr = if line == Line::Dtr { invert } else { false };
        let ser = opener
            .open(port, PTT_BAUD, rts, dtr)
            .map_err(|e| RigError(format!("serial PTT: cannot open {port}: {e}")))?;
        let mut rig = SerialPttRig { port: port.to_string(), line, invert, ser, closed: false };
        if let Err(e) = rig.set(false) {
            // re-assert inactive after open failed: do not leave the port open
            let _ = rig.ser.close();
            rig.closed = true;
            return Err(e);
        }
        Ok(rig)
    }

    pub fn line(&self) -> Line {
        self.line
    }

    pub fn invert(&self) -> bool {
        self.invert
    }

    fn set(&mut self, keyed: bool) -> Result<(), RigError> {
        let level = keyed != self.invert;
        let r = match self.line {
            Line::Rts => self.ser.set_rts(level),
            Line::Dtr => self.ser.set_dtr(level),
        };
        r.map_err(|e| {
            RigError(format!("serial PTT: setting {} on {} failed: {e}", self.line.as_str(), self.port))
        })
    }

    /// Un-key and close the port, reporting failures (the trait `close` cannot).
    pub fn close_checked(&mut self) -> Result<(), RigError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let unkey = self.set(false);
        let close = self
            .ser
            .close()
            .map_err(|e| RigError(format!("serial PTT: closing {} failed: {e}", self.port)));
        close.and(unkey)
    }
}

impl Rig for SerialPttRig {
    fn name(&self) -> &str {
        "serial"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        self.set(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        Ok(None)
    }
    fn set_freq(&mut self, _hz: f64) -> Result<(), RigError> {
        Ok(())
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        Ok(None)
    }
    fn close(&mut self) {
        let _ = self.close_checked();
    }
}

impl Drop for SerialPttRig {
    fn drop(&mut self) {
        let _ = self.close_checked(); // never leave the line keyed
    }
}
