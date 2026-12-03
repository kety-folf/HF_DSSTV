mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

use common::{lock, FakeOpener};
use hfrig::{make_rig, make_rig_with, rig_port, DEFAULT_PORTS};
use hfstation::config::{Backend, Line, RigConfig};

fn cfg(backend: Backend) -> RigConfig {
    RigConfig { backend, ..RigConfig::default() }
}

#[test]
fn default_ports() {
    assert_eq!(DEFAULT_PORTS, [("flrig", 12345), ("hamlib", 4532)]);
    assert_eq!(rig_port(&cfg(Backend::Flrig)), 12345);
    assert_eq!(rig_port(&cfg(Backend::Hamlib)), 4532);
    let c = RigConfig { port: Some(4999), ..cfg(Backend::Hamlib) };
    assert_eq!(rig_port(&c), 4999);
    let c = RigConfig { port: Some(0), ..cfg(Backend::Hamlib) }; // Python `cfg.port or default`
    assert_eq!(rig_port(&c), 4532);
}

#[test]
fn test_make_rig_defaults() {
    assert_eq!(make_rig(&cfg(Backend::Flrig)).unwrap().name(), "flrig");
    assert_eq!(rig_port(&cfg(Backend::Flrig)), 12345);
    let h = RigConfig { host: "10.0.0.2".into(), port: None, ..cfg(Backend::Hamlib) };
    assert_eq!(make_rig(&h).unwrap().name(), "hamlib"); // lazy: no connection made
    assert_eq!(rig_port(&h), 4532);
    let h = RigConfig { port: Some(4999), ..cfg(Backend::Hamlib) };
    assert_eq!(rig_port(&h), 4999);
    assert_eq!(make_rig(&RigConfig::default()).unwrap().name(), "vox");
    // the serial case of the Python test is make_serial_rig_with_fake_port below
}

#[test]
fn test_vox_noops() {
    let mut v = make_rig(&RigConfig::default()).unwrap();
    assert_eq!(v.name(), "vox");
    v.ptt(true).unwrap();
    v.ptt(false).unwrap();
    v.set_freq(1.0).unwrap();
    assert_eq!(v.get_freq().unwrap(), None);
    assert_eq!(v.get_mode().unwrap(), None);
    v.close();
}

#[test]
fn configured_port_reaches_the_rig() {
    // a mock rigctld on an ephemeral port: ptt through make_rig proves the port is plumbed
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let t = thread::spawn(move || {
        let (c, _) = l.accept().unwrap();
        let mut w = c.try_clone().unwrap();
        let mut line = String::new();
        BufReader::new(c).read_line(&mut line).unwrap();
        w.write_all(b"RPRT 0\n").unwrap();
        line
    });
    let c = RigConfig { port: Some(port), ..cfg(Backend::Hamlib) };
    let mut r = make_rig(&c).unwrap();
    r.ptt(true).unwrap();
    assert_eq!(t.join().unwrap().trim(), "T 1");
}

#[test]
fn make_serial_rig_with_fake_port() {
    let op = FakeOpener::new();
    let c = RigConfig {
        backend: Backend::Serial,
        serial_port: "COM3".into(),
        serial_line: Line::Dtr,
        serial_invert: true,
        ..RigConfig::default()
    };
    let mut r = make_rig_with(&c, &op).unwrap();
    assert_eq!(r.name(), "serial");
    let h = op.first();
    assert_eq!(lock(&h).port, "COM3");
    assert!(lock(&h).dtr, "DTR line inactive level when inverted");
    r.ptt(true).unwrap();
    assert!(!lock(&h).dtr);
}

#[test]
fn serial_open_failure_is_rigerror() {
    let mut op = FakeOpener::new();
    op.fail_open = true;
    let c = RigConfig { backend: Backend::Serial, serial_port: "COM3".into(), ..RigConfig::default() };
    assert!(make_rig_with(&c, &op).err().unwrap().0.contains("COM3"));
}

#[test]
fn pmr171_needs_a_port() {
    let op = FakeOpener::radio();
    let e = make_rig_with(&cfg(Backend::Pmr171), &op).err().unwrap();
    assert!(e.0.contains("serial port"), "{e}");
    assert!(lock(&op.instances).is_empty(), "no port opened");
}
