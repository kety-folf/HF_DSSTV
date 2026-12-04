//! Connected-mode (ARQ) timer configuration shared by the sender and the receiver
//! (port of `hf_dsstv/session/arq_config.py`).
//!
//! Timers left at `None` are derived from the modem by `resolved()`. With F = ROBUST frame
//! seconds, L = rx_latency_s, T = turnaround_s, Ls = rx_latency_single_s:
//!
//!   connect_wait = max(8.0, F + 2Ls + T)
//!   silence      = 3F + 2.5
//!   ack_wait     = silence + 2L + T
//!   linger       = 2 * ack_wait + 2F
//!   idle         = max(60, max_missed_acks * (ack_wait + 2F + T))
//!
//! The transfer timeout scales with the transfer: see `transfer_timeout_for`.
use crate::modem::frames::frame_seconds;
use crate::modem::params::profile_by_name;
use crate::picture::transfer::{estimate_airtime_s, ImageHeader};

pub const SPEC_CONNECT_WAIT_S: f64 = 8.0;

/// Concrete timer values (seconds) derived from an `ArqConfig`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArqTimings {
    pub frame_s: f64,
    pub connect_wait_s: f64,
    pub silence_s: f64,
    pub ack_wait_s: f64,
    pub linger_s: f64,
    pub idle_s: f64,
    pub pending_s: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArqConfig {
    pub connect_attempts: u32,
    pub connect_wait_s: Option<f64>,
    pub burst_frames: u32,
    pub ack_wait_s: Option<f64>,
    pub silence_s: Option<f64>,
    pub max_missed_acks: u32,
    pub transfer_timeout_s: f64,
    pub margin_packets: u32,
    pub rx_latency_s: f64,
    pub rx_latency_single_s: f64,
    pub turnaround_s: f64,
    pub max_burst_frames: u32,
    pub pending_s: f64,
    pub linger_s: Option<f64>,
    pub idle_s: Option<f64>,
    pub timeout_airtime_factor: f64,
    pub timeout_margin_s: f64,
    pub timeout_redundancy: f64,
}

impl Default for ArqConfig {
    fn default() -> Self {
        ArqConfig {
            connect_attempts: 6,
            connect_wait_s: None,
            burst_frames: 8,
            ack_wait_s: None,
            silence_s: None,
            max_missed_acks: 3,
            transfer_timeout_s: 600.0,
            margin_packets: 4,
            rx_latency_s: 3.5,
            rx_latency_single_s: 2.5,
            turnaround_s: 1.0,
            max_burst_frames: 48,
            pending_s: 50.0,
            linger_s: None,
            idle_s: None,
            timeout_airtime_factor: 2.5,
            timeout_margin_s: 120.0,
            timeout_redundancy: 0.25,
        }
    }
}

fn positive_finite(name: &str, v: f64) -> Result<(), String> {
    if v > 0.0 && v.is_finite() {
        Ok(())
    } else {
        Err(format!("{name} must be positive and finite"))
    }
}

impl ArqConfig {
    /// Same checks as the Python constructor. Call before using a config built by hand.
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [
            ("connect_attempts", self.connect_attempts),
            ("burst_frames", self.burst_frames),
            ("max_missed_acks", self.max_missed_acks),
            ("max_burst_frames", self.max_burst_frames),
        ] {
            if v < 1 {
                return Err(format!("{name} must be at least 1"));
            }
        }
        positive_finite("transfer_timeout_s", self.transfer_timeout_s)?;
        // margin_packets >= 0 is guaranteed by its u32 type (the Python check).
        positive_finite("pending_s", self.pending_s)?;
        for (name, v) in [
            ("timeout_airtime_factor", self.timeout_airtime_factor),
            ("timeout_margin_s", self.timeout_margin_s),
        ] {
            if !(v >= 0.0 && v.is_finite()) {
                return Err(format!("{name} must be >= 0 and finite"));
            }
        }
        if !(0.0..=1.0).contains(&self.timeout_redundancy) {
            return Err("timeout_redundancy must be in [0, 1]".into());
        }
        for (name, v) in [
            ("rx_latency_s", self.rx_latency_s),
            ("rx_latency_single_s", self.rx_latency_single_s),
            ("turnaround_s", self.turnaround_s),
        ] {
            if !(v >= 0.0) {
                return Err(format!("{name} must be >= 0"));
            }
        }
        for (name, v) in [
            ("connect_wait_s", self.connect_wait_s),
            ("ack_wait_s", self.ack_wait_s),
            ("silence_s", self.silence_s),
            ("linger_s", self.linger_s),
            ("idle_s", self.idle_s),
        ] {
            if let Some(v) = v {
                positive_finite(name, v)?;
            }
        }
        Ok(())
    }

    /// Timer values, with derived ones filled in from the ROBUST frame length.
    pub fn resolved(&self) -> ArqTimings {
        let f = frame_seconds(profile_by_name("ROBUST").expect("ROBUST profile"));
        let lat = self.rx_latency_s;
        let turn = self.turnaround_s;
        let connect = self
            .connect_wait_s
            .unwrap_or_else(|| SPEC_CONNECT_WAIT_S.max(f + 2.0 * self.rx_latency_single_s + turn));
        let silence = self.silence_s.unwrap_or(3.0 * f + 2.5);
        let ack = self.ack_wait_s.unwrap_or(silence + 2.0 * lat + turn);
        let linger = self.linger_s.unwrap_or(2.0 * ack + 2.0 * f);
        let idle = self
            .idle_s
            .unwrap_or_else(|| 60.0f64.max(self.max_missed_acks as f64 * (ack + 2.0 * f + turn)));
        ArqTimings {
            frame_s: f,
            connect_wait_s: connect,
            silence_s: silence,
            ack_wait_s: ack,
            linger_s: linger,
            idle_s: idle,
            pending_s: self.pending_s,
        }
    }

    /// Effective transfer timeout for a picture of `n_bytes` sent with `header.profile_id`:
    /// max(transfer_timeout_s, factor * airtime + margin). An unusable header gives
    /// `transfer_timeout_s`.
    pub fn transfer_timeout_for(&self, n_bytes: usize, header: &ImageHeader) -> f64 {
        let base = self.transfer_timeout_s;
        let Ok(est) = estimate_airtime_s(n_bytes, header, self.timeout_redundancy) else {
            return base;
        };
        let v = self.timeout_airtime_factor * est + self.timeout_margin_s;
        if v.is_finite() { base.max(v) } else { base }
    }
}
