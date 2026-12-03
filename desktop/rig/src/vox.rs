//! VOX backend: the radio keys itself from the audio; nothing to control.
use hfstation::ports::{Rig, RigError};

#[derive(Debug, Default, Clone, Copy)]
pub struct VoxRig;

impl Rig for VoxRig {
    fn name(&self) -> &str {
        "vox"
    }
    fn ptt(&mut self, _on: bool) -> Result<(), RigError> {
        Ok(())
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
    fn close(&mut self) {}
}
