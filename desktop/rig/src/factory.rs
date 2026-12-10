//! Rig factory (Python `hf_dsstv/rig/__init__.py`).
//!
//! `make_rig` takes the station's `RigConfig` (`hfstation::config::RigConfig`). The backend is
//! an enum there, so Python's "unknown rig backend" error cannot occur here (config parsing
//! rejects it first), and `serial_line` is an enum, so a bad line cannot occur either.
use hfstation::config::{Backend, RigConfig};
use hfstation::ports::{Rig, RigError};

use crate::civ::CivRig;
use crate::flrig::FlrigRig;
use crate::hamlib::HamlibRig;
use crate::pmr171::Pmr171Rig;
use crate::serial_ptt::SerialPttRig;
use crate::serialio::{SerialOpener, SystemSerial};
use crate::vox::VoxRig;

/// Default TCP ports (flrig 12345, rigctld 4532).
pub const DEFAULT_PORTS: [(&str, u16); 2] = [("flrig", 12345), ("hamlib", 4532)];

/// The TCP port for a network backend: the configured one, else (also for 0) the default.
/// Backends without a port get 0.
pub fn rig_port(c: &RigConfig) -> u16 {
    let default = match c.backend {
        Backend::Flrig => DEFAULT_PORTS[0].1,
        Backend::Hamlib => DEFAULT_PORTS[1].1,
        _ => return 0,
    };
    match c.port {
        Some(p) if p != 0 => p,
        _ => default,
    }
}

pub fn make_rig(c: &RigConfig) -> Result<Box<dyn Rig>, RigError> {
    make_rig_with(c, &SystemSerial)
}

/// [`make_rig`] with an injected serial opener (tests use a fake).
pub fn make_rig_with(c: &RigConfig, opener: &dyn SerialOpener) -> Result<Box<dyn Rig>, RigError> {
    Ok(match c.backend {
        Backend::Flrig => Box::new(FlrigRig::new(&c.host, rig_port(c))),
        Backend::Hamlib => Box::new(HamlibRig::new(&c.host, rig_port(c))),
        Backend::Serial => Box::new(SerialPttRig::open_with(opener, &c.serial_port, c.serial_line, c.serial_invert)?),
        Backend::Pmr171 => {
            if c.serial_port.is_empty() {
                return Err(RigError("PMR-171: set the serial port (the radio's USB COM port)".into()));
            }
            Box::new(Pmr171Rig::open_with(opener, &c.serial_port, c.serial_baud)?)
        }
        Backend::Civ => {
            if c.serial_port.is_empty() {
                return Err(RigError("CI-V: set the serial port (the radio's USB COM port or CI-V cable)".into()));
            }
            Box::new(CivRig::open_with(opener, &c.serial_port, c.serial_baud, c.civ_addr)?)
        }
        Backend::Vox => Box::new(VoxRig),
    })
}
