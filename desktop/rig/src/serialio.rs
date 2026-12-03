//! The serial-port seam: backends talk to a [`SerialLine`], tests plug in a fake.
//!
//! [`SystemSerial`] is the real implementation over the `serialport` crate. It is compiled
//! but exercised by no test (tests must never open a real port).
use std::io;
use std::time::Duration;

/// One open serial port. Reads never block for long: `read` returns `Ok(0)` when nothing
/// arrived within the line's short read timeout.
pub trait SerialLine: Send {
    fn set_rts(&mut self, level: bool) -> io::Result<()>;
    fn set_dtr(&mut self, level: bool) -> io::Result<()>;
    /// Write all bytes and flush.
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
    /// Read up to `buf.len()` bytes; `Ok(0)` on timeout.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn clear_input(&mut self) -> io::Result<()>;
    fn close(&mut self) -> io::Result<()>;
}

/// Opens serial ports with the control lines preset (Python opens the port unopened-then-
/// configured so that RTS/DTR are not asserted at open).
pub trait SerialOpener: Send + Sync {
    fn open(&self, port: &str, baud: u32, rts: bool, dtr: bool) -> io::Result<Box<dyn SerialLine>>;
}

const READ_TIMEOUT: Duration = Duration::from_millis(50);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// The real serial ports (`serialport` crate).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSerial;

struct RealLine {
    port: Option<Box<dyn serialport::SerialPort>>,
}

fn io_err(e: serialport::Error) -> io::Error {
    io::Error::new(io::ErrorKind::Other, e.to_string())
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "port is closed")
}

impl RealLine {
    fn port(&mut self) -> io::Result<&mut Box<dyn serialport::SerialPort>> {
        self.port.as_mut().ok_or_else(closed)
    }
}

impl SerialLine for RealLine {
    fn set_rts(&mut self, level: bool) -> io::Result<()> {
        self.port()?.write_request_to_send(level).map_err(io_err)
    }

    fn set_dtr(&mut self, level: bool) -> io::Result<()> {
        self.port()?.write_data_terminal_ready(level).map_err(io_err)
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let p = self.port()?;
        p.set_timeout(WRITE_TIMEOUT).map_err(io_err)?;
        let r = p.write_all(data).and_then(|_| p.flush());
        p.set_timeout(READ_TIMEOUT).map_err(io_err)?;
        r
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::io::Read;
        match self.port()?.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        self.port()?.clear(serialport::ClearBuffer::Input).map_err(io_err)
    }

    fn close(&mut self) -> io::Result<()> {
        self.port = None; // dropping the handle closes the port
        Ok(())
    }
}

impl SerialOpener for SystemSerial {
    fn open(&self, port: &str, baud: u32, rts: bool, dtr: bool) -> io::Result<Box<dyn SerialLine>> {
        // serialport cannot preset the lines before the open call, so set them again at once.
        let p = serialport::new(port, baud)
            .flow_control(serialport::FlowControl::None)
            .timeout(READ_TIMEOUT)
            .open()
            .map_err(io_err)?;
        let mut line = RealLine { port: Some(p) };
        line.set_rts(rts)?;
        line.set_dtr(dtr)?;
        Ok(Box::new(line))
    }
}
