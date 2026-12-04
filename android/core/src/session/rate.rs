//! Dynamic speed selector for connected (ARQ) transfers (port of `hf_dsstv/session/rate.py`).
//!
//! Walks a ladder one rung at a time from the SNR the receiver reports on each ACK/NACK.
//!   * Up one rung after `up_confirmations` consecutive feedbacks at or above the next rung's
//!     threshold plus `up_margin_db`.
//!   * Down one rung as soon as the SNR is below the current rung's threshold minus
//!     `down_margin_db`.
//!   * Never more than one rung per feedback. Non-finite feedback keeps the current rate.
//! A connected transfer runs on its family's three rungs (`family_of`), so the rate never leaves
//! the family the picture was accepted into.
use super::profile_select::{self, DEFAULT_THRESHOLDS};
use crate::modem::params::{profile_by_name, Profile};

/// Four-rung ladder kept for the selector's default (not used by transfers).
pub const LADDER: [&str; 4] = ["ROBUST", "STANDARD", "FAST", "HYPER"];

#[derive(Clone, Debug)]
pub struct RateSelector {
    ladder: &'static [&'static str],
    thresholds: &'static [(&'static str, f64)],
    up_margin: f64,
    down_margin: f64,
    up_needed: u32,
    index: usize,
    up_count: u32,
}

/// The family ladder (slow to fast) a profile name belongs to.
pub fn family_of(profile: &str) -> Option<&'static [&'static str]> {
    profile_select::family_name_of(profile).map(|f| &profile_select::ladder(f)[..])
}

impl RateSelector {
    /// Selector with the shared thresholds, margins of 1 dB and two confirmations.
    pub fn new(start: &str, ladder: &'static [&'static str]) -> Result<Self, String> {
        Self::with_params(start, ladder, &DEFAULT_THRESHOLDS, 1.0, 1.0, 2)
    }

    pub fn with_params(
        start: &str,
        ladder: &'static [&'static str],
        thresholds: &'static [(&'static str, f64)],
        up_margin: f64,
        down_margin: f64,
        up_confirmations: u32,
    ) -> Result<Self, String> {
        let index = ladder
            .iter()
            .position(|n| *n == start)
            .ok_or_else(|| format!("start must be on the ladder {ladder:?}, got {start:?}"))?;
        Ok(RateSelector {
            ladder,
            thresholds,
            up_margin,
            down_margin,
            up_needed: up_confirmations,
            index,
            up_count: 0,
        })
    }

    fn threshold(&self, name: &str) -> f64 {
        self.thresholds
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| *t)
            .expect("threshold for every ladder rung")
    }

    pub fn current(&self) -> &'static Profile {
        profile_by_name(self.ladder[self.index]).expect("ladder profile")
    }

    /// Feed one ACK/NACK SNR and return the profile to use next.
    pub fn on_feedback(&mut self, snr_db: f64) -> &'static Profile {
        if !snr_db.is_finite() {
            return self.current();
        }
        if self.index + 1 < self.ladder.len() {
            let up_t = self.threshold(self.ladder[self.index + 1]) + self.up_margin;
            if snr_db >= up_t {
                self.up_count += 1;
                if self.up_count >= self.up_needed {
                    self.index += 1;
                    self.up_count = 0;
                }
                return self.current();
            }
        }
        self.up_count = 0;
        if self.index > 0 && snr_db < self.threshold(self.ladder[self.index]) - self.down_margin {
            self.index -= 1;
        }
        self.current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn climbs_one_rung_after_two_confirmations() {
        let mut sel = RateSelector::new("STANDARD", &LADDER).unwrap();
        assert_eq!(sel.on_feedback(20.0).name, "STANDARD");
        assert_eq!(sel.on_feedback(20.0).name, "FAST");
    }

    #[test]
    fn nan_keeps_rate_and_bad_start_is_an_error() {
        let mut sel = RateSelector::new("FAST", &LADDER).unwrap();
        assert_eq!(sel.on_feedback(f64::NAN).name, "FAST");
        assert_eq!(sel.on_feedback(f64::INFINITY).name, "FAST");
        assert!(RateSelector::new("PSK8", &LADDER).is_err());
    }

    #[test]
    fn family_of_returns_three_rungs() {
        assert_eq!(family_of("PSK8"), Some(&["ROBUST", "STANDARD", "PSK8"][..]));
        assert_eq!(family_of("HYPER"), Some(&["FAST", "HYPER", "QAM32"][..]));
        assert_eq!(family_of("NOPE"), None);
    }
}
