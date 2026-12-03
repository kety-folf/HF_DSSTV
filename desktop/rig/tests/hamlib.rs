use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hfrig::{release_ptt, HamlibRig, Rig};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// In-test mock rigctld on 127.0.0.1:0.
struct FakeRigctld {
    port: u16,
    commands: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    client: Arc<Mutex<Option<TcpStream>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    /// Accept, read commands, never answer.
    Mute,
    /// Normal for the first connection, mute for later ones.
    MuteReconnects,
}

impl FakeRigctld {
    fn new() -> Self {
        Self::with(Mode::Normal, "RPRT 0")
    }

    fn with(mode: Mode, ptt_reply: &'static str) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let client = Arc::new(Mutex::new(None));
        let (c2, n2, cl2) = (commands.clone(), connections.clone(), client.clone());
        thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(conn) = conn else { return };
                let n = n2.fetch_add(1, Ordering::SeqCst) + 1;
                *lock(&cl2) = conn.try_clone().ok();
                let mute = mode == Mode::Mute || (mode == Mode::MuteReconnects && n > 1);
                let c3 = c2.clone();
                thread::spawn(move || handle(conn, c3, mute, ptt_reply));
            }
        });
        FakeRigctld { port, commands, connections, client }
    }

    fn kill_client(&self) {
        if let Some(c) = lock(&self.client).take() {
            let _ = c.shutdown(Shutdown::Both);
        }
        thread::sleep(Duration::from_millis(50));
    }

    fn commands(&self) -> Vec<String> {
        lock(&self.commands).clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn handle(conn: TcpStream, commands: Arc<Mutex<Vec<String>>>, mute: bool, ptt_reply: &str) {
    let mut w = match conn.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    for line in BufReader::new(conn).lines() {
        let Ok(cmd) = line else { return };
        let cmd = cmd.trim().to_string();
        lock(&commands).push(cmd.clone());
        if mute {
            continue;
        }
        let out = if cmd.starts_with("T ") {
            format!("{ptt_reply}\n")
        } else if cmd == "f" {
            "14071000\n".to_string()
        } else if cmd.starts_with("F ") {
            "RPRT 0\n".to_string()
        } else if cmd == "m" {
            "USB\n2400\n".to_string()
        } else {
            "RPRT -11\n".to_string()
        };
        if w.write_all(out.as_bytes()).is_err() {
            return;
        }
    }
}

/// A server that answers every command with the given raw bytes, then keeps the socket open.
fn raw_server(reply: Vec<u8>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { return };
            let reply = reply.clone();
            thread::spawn(move || {
                let mut b = [0u8; 256];
                while let Ok(n) = c.read(&mut b) {
                    if n == 0 || c.write_all(&reply).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[test]
fn test_commands() {
    let srv = FakeRigctld::new();
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    rig.ptt(true).unwrap();
    rig.ptt(false).unwrap();
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
    rig.set_freq(7071000.0).unwrap();
    assert_eq!(rig.get_mode().unwrap().as_deref(), Some("USB"));
    // passband line consumed: the next query still parses correctly
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
    assert_eq!(srv.commands()[..4], ["T 1", "T 0", "f", "F 7071000"]);
    assert_eq!(rig.name(), "hamlib");
    rig.close();
}

#[test]
fn lazy_connect() {
    let srv = FakeRigctld::new();
    let _rig = HamlibRig::new("127.0.0.1", srv.port);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(srv.connections(), 0);
}

#[test]
fn test_rprt_error_raises() {
    let srv = FakeRigctld::with(Mode::Normal, "RPRT -1");
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    let e = rig.ptt(true).unwrap_err();
    assert!(e.0.contains("hamlib") && e.0.contains("RPRT -1"), "{e}");
}

#[test]
fn test_connection_refused_fast() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let t0 = Instant::now();
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let e = rig.get_freq().unwrap_err();
    assert!(e.0.contains("rigctld"), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(3));
}

#[test]
fn test_reconnects_once_after_broken_connection() {
    let srv = FakeRigctld::new();
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
    srv.kill_client(); // server drops the connection
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
    assert_eq!(srv.connections(), 2);
}

#[test]
fn test_drop_between_key_and_unkey_release_gets_through() {
    let srv = FakeRigctld::new();
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    rig.ptt(true).unwrap();
    srv.kill_client();
    let t0 = Instant::now();
    release_ptt(&mut rig).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(srv.connections(), 2);
    assert_eq!(srv.commands().last().unwrap(), "T 0");
}

#[test]
fn test_reconnect_that_never_answers_raises_rigerror() {
    let srv = FakeRigctld::with(Mode::MuteReconnects, "RPRT 0");
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    rig.ptt(true).unwrap();
    srv.kill_client();
    let t0 = Instant::now();
    let e = release_ptt(&mut rig).unwrap_err();
    assert!(e.0.contains("hamlib"), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert!(!rig.is_connected(), "socket closed, no pending reply left behind");
}

#[test]
fn server_that_never_answers_times_out() {
    let srv = FakeRigctld::with(Mode::Mute, "RPRT 0");
    let mut rig = HamlibRig::new("127.0.0.1", srv.port);
    let t0 = Instant::now();
    assert!(rig.ptt(true).is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500), "ptt took {:?}", t0.elapsed());
    assert!(!rig.is_connected());
    let t0 = Instant::now();
    assert!(rig.get_freq().is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500), "get_freq took {:?}", t0.elapsed());
    let t0 = Instant::now();
    assert!(rig.get_mode().is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500));
    let t0 = Instant::now();
    assert!(rig.set_freq(7.0e6).is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500));
}

#[test]
fn slow_drip_reply_is_still_bounded() {
    // one byte every 300 ms without a newline: the whole reply must still end by ~2 s
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { return };
            thread::spawn(move || {
                let mut b = [0u8; 64];
                let _ = c.read(&mut b);
                for _ in 0..30 {
                    if c.write_all(b"1").is_err() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(300));
                }
            });
        }
    });
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let t0 = Instant::now();
    assert!(rig.get_freq().is_err());
    assert!(t0.elapsed() < Duration::from_millis(2600), "took {:?}", t0.elapsed());
}

#[test]
fn garbage_replies_are_rigerror() {
    // not a number, NaN/inf, binary, whitespace only
    for reply in [&b"garbage\n"[..], b"nan\n", b"inf\n", b"\xff\xfe\x00\x01\n", b"   \n", b"1e999\n"] {
        let port = raw_server(reply.to_vec());
        let mut rig = HamlibRig::new("127.0.0.1", port);
        assert!(rig.get_freq().is_err(), "{reply:?}");
        let mut rig = HamlibRig::new("127.0.0.1", port);
        assert!(rig.ptt(true).is_err(), "{reply:?}");
        let mut rig = HamlibRig::new("127.0.0.1", port);
        assert!(rig.set_freq(7.0e6).is_err(), "{reply:?}");
    }
}

#[test]
fn overlong_reply_line_is_rigerror() {
    let mut junk = vec![b'x'; 20_000];
    junk.push(b'\n');
    let port = raw_server(junk);
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let t0 = Instant::now();
    assert!(rig.get_freq().is_err());
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert!(!rig.is_connected());
}

#[test]
fn mode_with_missing_passband_line_is_rigerror() {
    // 'm' answers one line and then nothing: second read is bounded by the timeout
    let port = raw_server(b"USB\n".to_vec());
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let t0 = Instant::now();
    let e = rig.get_mode().unwrap_err();
    assert!(e.0.contains("hamlib"), "{e}");
    assert!(t0.elapsed() < Duration::from_millis(2600));
    // and an RPRT error to 'm' is a single line: no wait for a second one
    let port = raw_server(b"RPRT -11\n".to_vec());
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let t0 = Instant::now();
    assert!(rig.get_mode().is_err());
    assert!(t0.elapsed() < Duration::from_millis(500));
}

#[test]
fn test_connection_dropped_mid_command_is_resent_once() {
    // first connection: reads `T 1`, closes without replying; later ones answer normally
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let c2 = commands.clone();
    thread::spawn(move || {
        for (i, conn) in l.incoming().enumerate() {
            let Ok(conn) = conn else { return };
            if i == 0 {
                let mut line = String::new();
                let _ = BufReader::new(&conn).read_line(&mut line);
                lock(&c2).push(line.trim().to_string());
                let _ = conn.shutdown(Shutdown::Both);
            } else {
                let c3 = c2.clone();
                thread::spawn(move || handle(conn, c3, false, "RPRT 0"));
            }
        }
    });
    let mut rig = HamlibRig::new("127.0.0.1", port);
    rig.ptt(true).unwrap();
    assert_eq!(*lock(&commands), ["T 1", "T 1"], "resent once on the new connection");
    assert!(rig.is_connected());
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
}

#[test]
fn test_connection_dropped_on_every_attempt_fails_after_one_reconnect() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(conn) = conn else { return };
            n2.fetch_add(1, Ordering::SeqCst);
            let mut line = String::new();
            let _ = BufReader::new(&conn).read_line(&mut line);
            let _ = conn.shutdown(Shutdown::Both);
        }
    });
    let mut rig = HamlibRig::new("127.0.0.1", port);
    let e = rig.ptt(true).unwrap_err();
    assert!(e.0.contains("hamlib") && e.0.contains("after reconnect"), "{e}");
    assert_eq!(n.load(Ordering::SeqCst), 2, "exactly one reconnect");
    assert!(!rig.is_connected());
}