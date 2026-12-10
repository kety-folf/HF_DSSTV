//! hfrig: rig-control backends (serial RTS/DTR PTT, PMR-171 CAT, Icom/Xiegu CI-V, hamlib rigctld, flrig
//! XML-RPC, VOX) behind the station's [`hfstation::ports::Rig`] trait, plus [`make_rig`].
//!
//! Every network or serial I/O call is bounded by a timeout and no backend panics on
//! malformed replies: failures come back as [`RigError`].

pub mod civ;
pub mod factory;
pub mod flrig;
pub mod hamlib;
pub mod pmr171;
pub mod serial_ptt;
pub mod serialio;
pub mod vox;

pub use civ::CivRig;
pub use factory::{make_rig, make_rig_with, rig_port, DEFAULT_PORTS};
pub use flrig::FlrigRig;
pub use hamlib::HamlibRig;
pub use hfstation::ports::{release_ptt, Rig, RigError};
pub use pmr171::Pmr171Rig;
pub use serial_ptt::SerialPttRig;
pub use serialio::{SerialLine, SerialOpener, SystemSerial};
pub use vox::VoxRig;

/// Network timeout for hamlib and flrig calls (Python `NET_TIMEOUT_S`).
pub const NET_TIMEOUT_S: f64 = 2.0;
