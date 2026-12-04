//! Connected-mode (ARQ) sessions for the desktop station: the hfcore sender and receiver behind
//! the engine's [`Session`] trait, and the factory that answers incoming CONNECTs.
use hfcore::link::control::{Connect, ControlMessage};
use hfcore::modem::frames::DecodedFrame;
use hfcore::picture::transfer::ImageHeader;
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_receiver::{ArqReceiver, ReceiverState};
use hfcore::session::arq_sender::ArqSender;
use hfcore::session::profile_select::Family;

use crate::actions::Action;
use crate::config::StationConfig;
use crate::session::{Session, SessionFactory};

/// The caller's side of a connected transfer.
pub struct ArqSenderSession {
    inner: ArqSender,
    session_id: u8,
    peer: String,
}

impl ArqSenderSession {
    pub fn new(inner: ArqSender, session_id: u8, peer: String) -> Self {
        ArqSenderSession { inner, session_id, peer }
    }
}

impl Session for ArqSenderSession {
    fn start(&mut self) -> Vec<Action> {
        self.inner.start()
    }
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        self.inner.on_tx_done(tx_id)
    }
    fn abort(&mut self) -> Vec<Action> {
        self.inner.abort()
    }
    fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action> {
        self.inner.on_control(msg, snr_db)
    }
    fn session_id(&self) -> Option<u8> {
        Some(self.session_id)
    }
    fn transfer_timeout_s(&self) -> Option<f64> {
        Some(self.inner.transfer_timeout_s())
    }
    fn profile_name(&self) -> Option<String> {
        self.inner.profile().map(|p| p.name.to_string())
    }
    fn on_timer(&mut self, name: &str) -> Vec<Action> {
        self.inner.on_timer(name)
    }
    fn state(&self) -> &str {
        self.inner.state().name()
    }
    fn peer(&self) -> &str {
        &self.peer
    }
    fn is_terminal(&self) -> bool {
        self.inner.is_terminal()
    }
    fn pending_tx_id(&self) -> Option<u32> {
        self.inner.pending_tx_id()
    }
}

/// The callee's side of a connected transfer.
pub struct ArqReceiverSession {
    inner: ArqReceiver,
    session_id: u8,
}

impl Session for ArqReceiverSession {
    fn start(&mut self) -> Vec<Action> {
        self.inner.start()
    }
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        self.inner.on_tx_done(tx_id)
    }
    fn abort(&mut self) -> Vec<Action> {
        self.inner.abort()
    }
    fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action> {
        self.inner.on_control(msg, snr_db)
    }
    fn on_data_frame(&mut self, frame: &DecodedFrame) -> Vec<Action> {
        self.inner.on_data_frame(frame)
    }
    fn session_id(&self) -> Option<u8> {
        Some(self.session_id)
    }
    fn profile_name(&self) -> Option<String> {
        Some(self.inner.profile().name.to_string())
    }
    fn accept(&mut self) -> Vec<Action> {
        self.inner.accept()
    }
    fn decline(&mut self) -> Vec<Action> {
        self.inner.decline()
    }
    fn received_picture(&self) -> Option<(&ImageHeader, &[u8])> {
        match (self.inner.header(), self.inner.image()) {
            (Some(h), Some(img)) => Some((h, img)),
            _ => None,
        }
    }
    fn on_timer(&mut self, name: &str) -> Vec<Action> {
        self.inner.on_timer(name)
    }
    fn state(&self) -> &str {
        self.inner.state().name()
    }
    fn peer(&self) -> &str {
        self.inner.peer()
    }
    fn is_terminal(&self) -> bool {
        matches!(self.inner.state(), ReceiverState::Done | ReceiverState::Failed)
    }
    fn pending_tx_id(&self) -> Option<u32> {
        self.inner.pending_tx_id()
    }
}

/// Builds the caller session for an outgoing connect (Python `ArqSender` in `Station.connect`).
pub fn new_sender(
    my_call: &str,
    their_call: &str,
    session_id: u8,
    image: &[u8],
    header: ImageHeader,
    cfg: ArqConfig,
    family: Family,
) -> Result<Box<dyn Session>, String> {
    let inner = ArqSender::new(my_call, their_call, session_id, image, header, cfg, family)?;
    let peer = hfcore::link::callsign::normalize(their_call)?;
    Ok(Box::new(ArqSenderSession::new(inner, session_id, peer)))
}

impl ArqFactory {
    /// The factory for a station: its callsign and auto-accept setting, default ARQ timers.
    pub fn for_station(cfg: &StationConfig) -> Self {
        ArqFactory { my_call: cfg.callsign.clone(), auto_accept: cfg.auto_accept, cfg: ArqConfig::default() }
    }
}

/// Builds the callee session for an incoming CONNECT (Python `ArqReceiver` in `_incoming`).
#[derive(Clone, Debug)]
pub struct ArqFactory {
    pub my_call: String,
    pub auto_accept: bool,
    pub cfg: ArqConfig,
}

impl SessionFactory for ArqFactory {
    fn on_connect(&mut self, msg: &Connect, snr_db: f64) -> Result<Option<Box<dyn Session>>, String> {
        let inner = ArqReceiver::new(&self.my_call, msg, snr_db, self.auto_accept, self.cfg.clone())?;
        Ok(Some(Box::new(ArqReceiverSession { inner, session_id: msg.session_id })))
    }
}
