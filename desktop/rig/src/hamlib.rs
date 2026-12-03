//! Hamlib rigctld TCP backend (newline protocol, persistent connection, lazy connect).
//!
//! Every connect, write and reply read is bounded by [`IO_TIMEOUT`] (a whole reply line must
//! arrive within it, however the peer drips bytes), so nothing here can block the engine.
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use hfstation::ports::{Rig, RigError};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// A reply line longer than this is garbage, not rigctld.
const MAX_LINE: usize = 4096;

struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
}

enum Fail {
    /// The peer closed or reset the connection: worth one reconnect.
    Broken,
    /// Timeout or other I/O failure: reported as is.
    Io(String),
}

fn classify(e: io::Error) -> Fail {
    use io::ErrorKind::*;
    match e.kind() {
        BrokenPipe | ConnectionReset | ConnectionAborted | UnexpectedEof | NotConnected => Fail::Broken,
        TimedOut | WouldBlock => Fail::Io("timed out after 2 s".to_string()),
        _ => Fail::Io(e.to_string()),
    }
}

impl Conn {
    fn read_line(&mut self, deadline: Instant) -> Result<String, Fail> {
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&line).trim().to_string());
            }
            if self.buf.len() > MAX_LINE {
                return Err(Fail::Io("reply line too long".to_string()));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Fail::Io("timed out after 2 s".to_string()));
            }
            self.stream.set_read_timeout(Some(deadline - now)).map_err(classify)?;
            let mut chunk = [0u8; 512];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    if self.buf.is_empty() {
                        return Err(Fail::Broken);
                    }
                    // a final line without newline is still a line (Python readline)
                    let line = std::mem::take(&mut self.buf);
                    return Ok(String::from_utf8_lossy(&line).trim().to_string());
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(classify(e)),
            }
        }
    }
}

pub struct HamlibRig {
    host: String,
    port: u16,
    conn: Option<Conn>,
}

impl HamlibRig {
    /// Lazy: nothing is connected until the first command.
    pub fn new(host: &str, port: u16) -> Self {
        HamlibRig { host: host.to_string(), port, conn: None }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// True while a connection is held (false after a failure dropped it).
    pub fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    fn where_(&self) -> String {
        format!("rigctld at {}:{}", self.host, self.port)
    }

    fn connect(&mut self) -> Result<(), RigError> {
        self.drop_conn();
        let w = self.where_();
        let unreachable =
            move |e: String| RigError(format!("hamlib: {w} not reachable — is rigctld running? ({e})"));
        let addrs = (self.host.as_str(), self.port).to_socket_addrs().map_err(|e| unreachable(e.to_string()))?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut last = "no address".to_string();
        for addr in addrs {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                last = "timed out".to_string();
                break;
            }
            match TcpStream::connect_timeout(&addr, left) {
                Ok(s) => {
                    s.set_write_timeout(Some(IO_TIMEOUT)).map_err(|e| unreachable(e.to_string()))?;
                    let _ = s.set_nodelay(true);
                    self.conn = Some(Conn { stream: s, buf: Vec::new() });
                    return Ok(());
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(unreachable(last))
    }

    fn drop_conn(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = c.stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn exchange(&mut self, cmd: &str, nlines: usize) -> Result<Vec<String>, Fail> {
        let conn = self.conn.as_mut().ok_or(Fail::Broken)?;
        conn.buf.clear();
        conn.stream.write_all(format!("{cmd}\n").as_bytes()).map_err(classify)?;
        conn.stream.flush().map_err(classify)?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut lines = Vec::with_capacity(nlines);
        for _ in 0..nlines {
            lines.push(conn.read_line(deadline)?);
        }
        Ok(lines)
    }

    fn cmd(&mut self, cmd: &str, nlines: usize) -> Result<Vec<String>, RigError> {
        if self.conn.is_none() {
            self.connect()?;
        }
        match self.exchange(cmd, nlines) {
            Ok(v) => return Ok(v),
            Err(Fail::Broken) => {}
            Err(Fail::Io(e)) => {
                // timeouts etc.: no pending reply may be left behind
                self.drop_conn();
                return Err(RigError(format!("hamlib: '{cmd}' to {} failed: {e}", self.where_())));
            }
        }
        // Reconnect once and resend. Resending any command (T 1 included) is acceptable: the
        // caller asked for that state anyway.
        self.connect()?;
        self.exchange(cmd, nlines).map_err(|f| {
            self.drop_conn();
            let e = match f {
                Fail::Broken => "connection closed".to_string(),
                Fail::Io(e) => e,
            };
            RigError(format!(
                "hamlib: connection to {} lost during '{cmd}' (after reconnect): {e}",
                self.where_()
            ))
        })
    }

    fn one(&mut self, cmd: &str) -> Result<String, RigError> {
        let mut v = self.cmd(cmd, 1)?;
        v.pop().ok_or_else(|| RigError(format!("hamlib: empty reply to '{cmd}' from {}", self.where_())))
    }

    fn expect_ok(&mut self, cmd: &str) -> Result<(), RigError> {
        let reply = self.one(cmd)?;
        if reply != "RPRT 0" {
            return Err(RigError(format!("hamlib: {} rejected '{cmd}' ({reply})", self.where_())));
        }
        Ok(())
    }

    /// Read the passband line that follows a mode reply, bounded by the same timeout.
    fn read_extra_line(&mut self, cmd: &str) -> Result<String, RigError> {
        let r = match self.conn.as_mut() {
            Some(c) => c.read_line(Instant::now() + IO_TIMEOUT),
            None => Err(Fail::Broken),
        };
        r.map_err(|f| {
            self.drop_conn();
            match f {
                Fail::Broken => RigError(format!("hamlib: connection to {} lost during '{cmd}'", self.where_())),
                Fail::Io(e) => RigError(format!("hamlib: '{cmd}' to {} failed: {e}", self.where_())),
            }
        })
    }
}

impl Rig for HamlibRig {
    fn name(&self) -> &str {
        "hamlib"
    }

    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        self.expect_ok(if on { "T 1" } else { "T 0" })
    }

    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        let line = self.one("f")?;
        if line.starts_with("RPRT") {
            return Err(RigError(format!("hamlib: {} rejected 'f' ({line})", self.where_())));
        }
        match line.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(Some(v)),
            _ => Err(RigError(format!("hamlib: bad frequency reply {line:?} from {}", self.where_()))),
        }
    }

    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        if !hz.is_finite() {
            return Err(RigError(format!("hamlib: cannot set frequency {hz}")));
        }
        self.expect_ok(&format!("F {}", hz.round_ties_even() as i64))
    }

    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        let line = self.one("m")?;
        if line.starts_with("RPRT") {
            return Err(RigError(format!("hamlib: {} rejected 'm' ({line})", self.where_())));
        }
        // Consume the passband line separately: an RPRT error to 'm' is a single line, so
        // reading two lines up front would block to timeout.
        self.read_extra_line("m")?;
        Ok(Some(line))
    }

    fn close(&mut self) {
        self.drop_conn();
    }
}

impl Drop for HamlibRig {
    fn drop(&mut self) {
        self.drop_conn();
    }
}
