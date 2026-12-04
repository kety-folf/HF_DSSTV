//! `ArqDriver` over an in-memory air: two drivers, a simulated clock and the real modem. Each
//! played over is decoded by the other driver's `FrameReceiver` when its airtime ends.
use hfcore::link::control;
use hfcore::link::packets;
use hfcore::modem::frames::{DecodedFrame, FrameReceiver};
use hfcore::session::actions::SessionEvent;
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::driver::{ArqDriver, DriverCommand, DriverConfig, PLAY_SLACK_S};
use hfcore::session::profile_select::Family;

const CENTER: f64 = 1500.0;
const RATE: u32 = 8000;
const TICK_S: f64 = 0.1;

fn cfg(call: &str, auto_accept: bool) -> DriverConfig {
    DriverConfig {
        my_call: call.into(),
        auto_accept,
        cw_id: false,
        cw_wpm: 20,
        tx_level: 0.5,
        center_hz: CENTER,
        rate: RATE,
        arq: ArqConfig::default(),
    }
}

fn picture(n: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * 37) % 251) as u8).collect()
}

enum Ev {
    Frames(usize, Vec<DecodedFrame>),
    Played(usize, u64),
    Rx(usize, Vec<f64>),
}

struct Air {
    d: [ArqDriver; 2],
    rx: [FrameReceiver; 2],
    events: Vec<(f64, Ev)>,
    now: f64,
    /// Commands the drivers returned from `poll`, with the driver index.
    log: Vec<(usize, DriverCommand)>,
    /// Played overs: (driver, over id).
    plays: Vec<(usize, u64)>,
    /// Do not report `on_played` for overs of this driver (simulates a stuck radio).
    withhold_played: Option<usize>,
    /// Drop the first frame carrying this control kind on its way to this driver.
    drop_first: Option<(usize, &'static str)>,
    dropped: bool,
}

fn kinds(fr: &DecodedFrame) -> Vec<&'static str> {
    let mut out = Vec::new();
    for raw in fr.payloads.iter().flatten() {
        if let Some(pkt) = packets::unpack(raw) {
            if let Some(msg) = control::from_packet(&pkt) {
                out.push(msg.kind());
            }
        }
    }
    out
}

impl Air {
    fn new(a: ArqDriver, b: ArqDriver) -> Self {
        Air {
            d: [a, b],
            rx: [FrameReceiver::new(CENTER), FrameReceiver::new(CENTER)],
            events: Vec::new(),
            now: 0.0,
            log: Vec::new(),
            plays: Vec::new(),
            withhold_played: None,
            drop_first: None,
            dropped: false,
        }
    }

    fn filter(&mut self, to: usize, frames: Vec<DecodedFrame>) -> Vec<DecodedFrame> {
        let Some((who, kind)) = self.drop_first else { return frames };
        if who != to || self.dropped {
            return frames;
        }
        let mut out = Vec::new();
        for f in frames {
            if !self.dropped && kinds(&f).contains(&kind) {
                self.dropped = true;
            } else {
                out.push(f);
            }
        }
        out
    }

    fn deliver_due(&mut self) {
        loop {
            let Some(i) = self.events.iter().position(|e| e.0 <= self.now + 1e-9) else { break };
            let (t, ev) = self.events.remove(i);
            match ev {
                Ev::Frames(to, frames) => {
                    let frames = self.filter(to, frames);
                    self.d[to].on_frames(&frames, t);
                }
                Ev::Played(who, id) => self.d[who].on_played(id, t),
                Ev::Rx(to, x) => self.d[to].on_rx_audio(&x),
            }
        }
    }

    fn tick(&mut self) {
        self.now += TICK_S;
        self.deliver_due();
        for i in 0..2 {
            let now = self.now;
            for cmd in self.d[i].poll(now) {
                match cmd {
                    DriverCommand::Play { over_id, pcm, rate, .. } => {
                        self.plays.push((i, over_id));
                        let mut x: Vec<f64> = pcm.iter().map(|&s| f64::from(s) / 32767.0).collect();
                        let dur = pcm.len() as f64 / f64::from(rate);
                        let end = now + dur;
                        let other = 1 - i;
                        // one second of tail so the decoder can finish its last frame
                        let mut tail = x.clone();
                        tail.extend(std::iter::repeat_n(0.0, RATE as usize));
                        let frames = self.rx[other].feed(&tail);
                        self.events.push((end, Ev::Frames(other, frames)));
                        self.events.push((end, Ev::Rx(other, std::mem::take(&mut x))));
                        if self.withhold_played != Some(i) {
                            self.events.push((end, Ev::Played(i, over_id)));
                        }
                    }
                    other => self.log.push((i, other)),
                }
            }
        }
    }

    fn run_until(&mut self, until: f64, mut done: impl FnMut(&Air) -> bool) {
        while self.now < until && !done(self) {
            self.tick();
        }
    }

    fn got_picture(&self, driver: usize) -> Option<Vec<u8>> {
        self.log.iter().find_map(|(i, c)| match c {
            DriverCommand::Received { webp, .. } if *i == driver => Some(webp.clone()),
            _ => None,
        })
    }

    fn saw_incoming(&self, driver: usize) -> bool {
        self.log.iter().any(|(i, c)| *i == driver && matches!(c, DriverCommand::Incoming { .. }))
    }

    fn saw_failed(&self, driver: usize) -> bool {
        self.log.iter().any(|(i, c)| {
            *i == driver && matches!(c, DriverCommand::Event(SessionEvent::Failed { .. }))
        })
    }

    fn idle(&self, driver: usize) -> bool {
        self.d[driver].state().is_none()
    }
}

fn pair(auto_accept_b: bool) -> Air {
    Air::new(ArqDriver::new(cfg("K1ABC", true)), ArqDriver::new(cfg("K2DEF", auto_accept_b)))
}

#[test]
fn clean_transfer_delivers_the_picture() {
    let mut air = pair(true);
    let img = picture(600);
    let now = air.now;
    air.d[0].connect("K2DEF", img.clone(), 8, 8, Family::B, now).unwrap();
    air.run_until(900.0, |a| a.got_picture(1).is_some());
    let got = air.got_picture(1).expect("the receiver saved the picture");
    assert_eq!(got, img);
    air.run_until(air.now + 120.0, |a| a.idle(0) && a.idle(1));
    assert!(air.idle(0), "the caller's session closed");
    assert!(air.idle(1), "the callee's session closed");
}

#[test]
fn ask_mode_accept_starts_the_transfer() {
    let mut air = pair(false);
    let img = picture(600);
    let now = air.now;
    air.d[0].connect("K2DEF", img.clone(), 8, 8, Family::B, now).unwrap();
    air.run_until(300.0, |a| a.saw_incoming(1));
    assert!(air.saw_incoming(1), "the callee was asked");
    assert!(air.got_picture(1).is_none(), "nothing is saved before accept");
    let now = air.now;
    air.d[1].accept(now);
    air.run_until(air.now + 900.0, |a| a.got_picture(1).is_some());
    assert_eq!(air.got_picture(1).expect("saved after accept"), img);
}

#[test]
fn ask_mode_decline_ends_both_sides() {
    let mut air = pair(false);
    let now = air.now;
    air.d[0].connect("K2DEF", picture(600), 8, 8, Family::B, now).unwrap();
    air.run_until(300.0, |a| a.saw_incoming(1));
    let now = air.now;
    air.d[1].decline(now);
    air.run_until(air.now + 600.0, |a| a.idle(0) && a.idle(1));
    assert!(air.got_picture(1).is_none(), "a declined call saves nothing");
    assert!(air.idle(0) && air.idle(1), "both sides ended");
    assert!(air.saw_failed(0), "the caller is told it failed");
}

#[test]
fn no_callee_fails_the_call() {
    let mut air = pair(true);
    let now = air.now;
    air.d[0].connect("K9ZZZ", picture(600), 8, 8, Family::B, now).unwrap();
    air.run_until(3000.0, |a| a.saw_failed(0));
    assert!(air.saw_failed(0), "the caller gives up when nobody answers");
    assert!(air.idle(0), "the caller is idle again");
}

#[test]
fn stale_on_played_is_ignored() {
    let mut air = pair(true);
    let now = air.now;
    air.d[0].connect("K2DEF", picture(600), 8, 8, Family::B, now).unwrap();
    air.run_until(300.0, |a| !a.plays.is_empty());
    let (who, id) = *air.plays.first().expect("an over was played");
    assert_eq!(who, 0);
    let now = air.now;
    air.d[0].on_played(id + 1000, now);
    let cmds = air.d[0].poll(now);
    assert!(
        !cmds.iter().any(|c| matches!(c, DriverCommand::StopTx)),
        "a stale on_played does not stop the over"
    );
    assert!(air.d[0].state().is_some(), "the session is still running");
}

#[test]
fn play_without_on_played_is_stopped_after_slack() {
    let mut air = pair(true);
    air.withhold_played = Some(0);
    let now = air.now;
    air.d[0].connect("K2DEF", picture(600), 8, 8, Family::B, now).unwrap();
    air.run_until(300.0, |a| !a.plays.is_empty());
    assert!(!air.plays.is_empty(), "an over was played");
    air.run_until(air.now + 600.0, |a| a.idle(0));
    assert!(
        air.log.iter().any(|(i, c)| *i == 0
            && matches!(c, DriverCommand::Log(m) if m.contains("did not finish")))
            && air.log.iter().any(|(i, c)| *i == 0 && matches!(c, DriverCommand::StopTx)),
        "a missing on_played is stopped after the slack"
    );
    assert!(air.idle(0), "the session is ended locally");
    assert!(PLAY_SLACK_S > 0.0);
}

#[test]
fn driver_never_plays_for_a_call_addressed_to_someone_else() {
    let mut air = pair(true);
    let now = air.now;
    // K1ABC calls a station that is not on the air; K2DEF hears the CONNECT and must stay quiet
    air.d[0].connect("K3GHI", picture(600), 8, 8, Family::B, now).unwrap();
    air.run_until(200.0, |a| a.saw_failed(0));
    assert!(!air.saw_incoming(1), "the bystander was not asked to answer");
    assert!(
        !air.plays.iter().any(|(i, _)| *i == 1),
        "the bystander never keyed up"
    );
}

#[test]
fn a_dropped_accept_is_recovered_by_the_retry() {
    let mut air = pair(true);
    air.drop_first = Some((0, "accept"));
    let img = picture(600);
    let now = air.now;
    air.d[0].connect("K2DEF", img.clone(), 8, 8, Family::B, now).unwrap();
    air.run_until(900.0, |a| a.got_picture(1).is_some());
    assert!(air.dropped, "the accept was dropped on the air");
    assert_eq!(air.got_picture(1).expect("the transfer still completed"), img);
}

#[test]
fn a_second_connect_while_active_is_refused() {
    let mut d = ArqDriver::new(cfg("K1ABC", true));
    d.connect("K2DEF", picture(600), 8, 8, Family::B, 0.0).unwrap();
    assert!(d.connect("K3GHI", picture(600), 8, 8, Family::B, 0.0).is_err());
}
