use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hfrig::flrig::{parse_response, XmlValue};
use hfrig::{release_ptt, FlrigRig, Rig};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn ok_body(value: &str) -> String {
    format!("<?xml version=\"1.0\"?><methodResponse><params><param><value>{value}</value></param></params></methodResponse>")
}

/// Text of the first `<tag>..</tag>` in `s`.
fn inner(s: &str, tag: &str) -> Option<String> {
    let a = s.find(&format!("<{tag}>"))? + tag.len() + 2;
    let b = s[a..].find(&format!("</{tag}>"))? + a;
    Some(s[a..b].to_string())
}

type Handler = dyn Fn(&str, &str) -> (u16, String) + Send + Sync;

/// In-test HTTP XML-RPC server (one request per connection, `Connection: close`).
struct FakeHttp {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeHttp {
    fn start(port: u16, handler: Arc<Handler>) -> Self {
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let port = l.local_addr().unwrap().port();
        l.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = thread::spawn(move || {
            while !s2.load(Ordering::SeqCst) {
                match l.accept() {
                    Ok((c, _)) => serve(c, &*handler),
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        FakeHttp { port, stop, thread: Some(thread) }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join(); // listener dropped with the thread
        }
    }
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve(mut c: TcpStream, handler: &Handler) {
    let _ = c.set_nonblocking(false);
    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
    let mut req = Vec::new();
    let mut b = [0u8; 1024];
    let body = loop {
        let Ok(n) = c.read(&mut b) else { return };
        if n == 0 {
            return;
        }
        req.extend_from_slice(&b[..n]);
        let text = String::from_utf8_lossy(&req).to_string();
        if let Some(h) = text.find("\r\n\r\n") {
            let len = text[..h]
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                .unwrap_or(0);
            if text.len() >= h + 4 + len {
                break text[h + 4..].to_string();
            }
        }
    };
    let method = inner(&body, "methodName").unwrap_or_default();
    let (status, out) = handler(&method, &body);
    let _ = write!(
        c,
        "HTTP/1.1 {status} X\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
        out.len()
    );
}

#[derive(Default)]
struct Rec {
    ptt: Vec<String>,
    vfo: Vec<String>,
}

fn flrig_handler(rec: Arc<Mutex<Rec>>) -> Arc<Handler> {
    Arc::new(move |m, body| {
        let out = match m {
            "rig.set_ptt" => {
                lock(&rec).ptt.push(inner(body, "int").unwrap_or_default());
                ok_body("<int>0</int>")
            }
            "rig.get_vfo" => ok_body("<string>14071000</string>"),
            "rig.set_vfo" => {
                lock(&rec).vfo.push(inner(body, "double").unwrap_or_default());
                ok_body("<int>0</int>")
            }
            "rig.get_mode" => ok_body("<string>USB</string>"),
            _ => "<methodResponse><fault><value><struct><member><name>faultString</name><value><string>no such method</string></value></member></struct></value></fault></methodResponse>".to_string(),
        };
        (200, out)
    })
}

fn fake() -> (FakeHttp, Arc<Mutex<Rec>>) {
    let rec = Arc::new(Mutex::new(Rec::default()));
    (FakeHttp::start(0, flrig_handler(rec.clone())), rec)
}

#[test]
fn test_ptt_freq_mode() {
    let (srv, rec) = fake();
    let mut rig = FlrigRig::new("127.0.0.1", srv.port);
    rig.ptt(true).unwrap();
    rig.ptt(false).unwrap();
    assert_eq!(lock(&rec).ptt, ["1", "0"]);
    assert_eq!(rig.get_freq().unwrap(), Some(14071000.0));
    rig.set_freq(7071000.0).unwrap();
    assert_eq!(lock(&rec).vfo, ["7071000.0"]);
    assert_eq!(rig.get_mode().unwrap().as_deref(), Some("USB"));
    assert_eq!(rig.name(), "flrig");
    rig.close();
}

#[test]
fn test_stopped_server_raises_rigerror() {
    let (mut srv, _) = fake();
    let mut rig = FlrigRig::new("127.0.0.1", srv.port);
    srv.stop();
    let e = rig.get_freq().unwrap_err();
    assert!(e.0.contains("flrig"), "{e}");
}

/// A server answering every request with a fixed raw HTTP response.
fn raw_http(response: Vec<u8>) -> (u16, Arc<AtomicBool>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { return };
            let mut b = [0u8; 65536];
            let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = c.read(&mut b);
            let _ = c.write_all(&response);
            // drain the rest of the request so closing does not reset the connection
            let _ = c.set_read_timeout(Some(Duration::from_millis(100)));
            while matches!(c.read(&mut b), Ok(n) if n > 0) {}
        }
    });
    (port, stop)
}

fn http(status: &str, body: &[u8]) -> Vec<u8> {
    let mut v = format!("HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    v.extend_from_slice(body);
    v
}

#[test]
fn test_garbage_response_is_rigerror() {
    let (port, _s) = raw_http(http("200 OK", b"<<<not xml at all"));
    let mut rig = FlrigRig::new("127.0.0.1", port);
    assert!(rig.get_freq().unwrap_err().0.contains("flrig"));
    assert!(rig.ptt(false).unwrap_err().0.contains("flrig"));
}

#[test]
fn malformed_replies_are_rigerror_never_panic() {
    let bodies: Vec<&[u8]> = vec![
        b"",
        b"\xff\xfe\x00\x01 binary",
        b"<methodResponse>",
        b"<methodResponse><params><param><value><string>1407",
        b"<methodResponse><params></params></methodResponse>",
        b"<methodResponse><params><param><value><string>abc</string></value></param></params></methodResponse>",
        b"<methodResponse><params><param><value><int>notanint</int></value></param></params></methodResponse>",
        b"<methodResponse><params><param><value><nil/></value></param></params></methodResponse>",
        b"<methodResponse><params><param><value><array><data></data></array></value></param></params></methodResponse>",
        b"<html><body>hello</body></html>",
        b"<methodResponse><fault><value><struct><member><name>faultString</name><value><string>boom</string></value></member></struct></value></fault></methodResponse>",
        b"</a></b>",
    ];
    for body in bodies {
        let (port, _s) = raw_http(http("200 OK", body));
        let mut rig = FlrigRig::new("127.0.0.1", port);
        // get_freq needs a numeric scalar: every one of these is an error
        assert!(rig.get_freq().is_err(), "{:?}", String::from_utf8_lossy(body));
        let _ = rig.get_mode(); // must not panic
        let _ = rig.ptt(true);
        let _ = rig.set_freq(7.0e6);
    }
}

#[test]
fn http_error_status_is_rigerror() {
    let (port, _s) = raw_http(http("500 Internal Server Error", b"oops"));
    let mut rig = FlrigRig::new("127.0.0.1", port);
    let e = rig.ptt(true).unwrap_err();
    assert!(e.0.contains("flrig") && e.0.contains("500"), "{e}");
    let (port, _s) = raw_http(b"not http at all\r\n\r\n".to_vec());
    let mut rig = FlrigRig::new("127.0.0.1", port);
    assert!(rig.ptt(true).is_err());
}

#[test]
fn fault_response_is_rigerror_with_text() {
    let body = "<methodResponse><fault><value><struct><member><name>faultCode</name><value><int>-1</int></value></member><member><name>faultString</name><value><string>no rig</string></value></member></struct></value></fault></methodResponse>";
    let (port, _s) = raw_http(http("200 OK", body.as_bytes()));
    let mut rig = FlrigRig::new("127.0.0.1", port);
    let e = rig.ptt(true).unwrap_err();
    assert!(e.0.contains("flrig") && e.0.contains("no rig"), "{e}");
}

#[test]
fn server_that_never_answers_times_out() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let held: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
    let h2 = held.clone();
    thread::spawn(move || {
        for c in l.incoming() {
            if let Ok(c) = c {
                lock(&h2).push(c); // accept and say nothing
            }
        }
    });
    let mut rig = FlrigRig::new("127.0.0.1", port);
    let t0 = Instant::now();
    assert!(rig.ptt(true).is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500), "ptt took {:?}", t0.elapsed());
    let t0 = Instant::now();
    assert!(rig.get_freq().is_err());
    assert!(t0.elapsed() < Duration::from_millis(2500), "get_freq took {:?}", t0.elapsed());
}

#[test]
fn test_drop_between_key_and_unkey() {
    let (mut srv, rec) = fake();
    let mut rig = FlrigRig::new("127.0.0.1", srv.port);
    rig.ptt(true).unwrap();
    srv.stop();
    let t0 = Instant::now();
    let e = release_ptt(&mut rig).unwrap_err();
    assert!(e.0.contains("flrig"), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert_eq!(lock(&rec).ptt, ["1"]);
}

#[test]
fn test_unkey_gets_through_after_server_restart() {
    let (mut first, _) = fake();
    let mut rig = FlrigRig::new("127.0.0.1", first.port);
    rig.ptt(true).unwrap();
    let port = first.port;
    first.stop();
    let rec = Arc::new(Mutex::new(Rec::default()));
    let second = FakeHttp::start(port, flrig_handler(rec.clone()));
    release_ptt(&mut rig).unwrap();
    assert_eq!(lock(&rec).ptt, ["0"]);
    drop(second);
}

// ---- the XML-RPC response parser on its own
#[test]
fn parse_response_values() {
    let p = |v: &str| parse_response(&ok_body(v));
    assert_eq!(p("<string>USB</string>"), Ok(XmlValue::Str("USB".into())));
    assert_eq!(p("USB"), Ok(XmlValue::Str("USB".into())));
    assert_eq!(p(""), Ok(XmlValue::Str(String::new())));
    assert_eq!(p("<int>7</int>"), Ok(XmlValue::Int(7)));
    assert_eq!(p("<i4>-7</i4>"), Ok(XmlValue::Int(-7)));
    assert_eq!(p("<double>14.5</double>"), Ok(XmlValue::Double(14.5)));
    assert_eq!(p("<boolean>1</boolean>"), Ok(XmlValue::Bool(true)));
    assert_eq!(p("<nil/>"), Ok(XmlValue::Nil));
    assert_eq!(p("<string>a &amp; b</string>"), Ok(XmlValue::Str("a & b".into())));
    assert_eq!(p("<array><data><value><int>1</int></value></data></array>"), Ok(XmlValue::Other));
    assert!(p("<int>x</int>").is_err());
    assert!(parse_response("").is_err());
    assert!(parse_response("<a/>").is_err());
    assert!(parse_response("<methodResponse><params><param><value><string>x").is_err());
}

#[test]
fn parse_response_strips_whitespace_around_typed_values() {
    let pretty = "<?xml version=\"1.0\"?>\n<methodResponse>\n  <params>\n    <param>\n      <value>\n        <string>USB</string>\n      </value>\n    </param>\n  </params>\n</methodResponse>\n";
    assert_eq!(parse_response(pretty), Ok(XmlValue::Str("USB".into())));
    let pretty_int = pretty.replace("<string>USB</string>", "<int>7</int>");
    assert_eq!(parse_response(&pretty_int), Ok(XmlValue::Int(7)));
}

#[test]
fn pretty_printed_reply_gives_clean_mode() {
    let body = "<methodResponse>\n <params>\n  <param>\n   <value>\n    <string>USB</string>\n   </value>\n  </param>\n </params>\n</methodResponse>\n";
    let (port, _s) = raw_http(http("200 OK", body.as_bytes()));
    let mut rig = FlrigRig::new("127.0.0.1", port);
    assert_eq!(rig.get_mode().unwrap().as_deref(), Some("USB"));
}

#[test]
fn parse_response_boolean_accepts_only_0_and_1() {
    let p = |v: &str| parse_response(&ok_body(&format!("<boolean>{v}</boolean>")));
    assert_eq!(p("0"), Ok(XmlValue::Bool(false)));
    assert_eq!(p("1"), Ok(XmlValue::Bool(true)));
    for bad in ["2", "true", "", "-1", "01x"] {
        assert!(p(bad).is_err(), "{bad:?}");
    }
}