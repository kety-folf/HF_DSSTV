//! Pick the transfer profile from a measured SNR (port of `hf_dsstv/session/profile_select.py`).
//!
//! Families: A = ROBUST -> STANDARD -> PSK8 (32-byte symbols), B = FAST -> HYPER -> QAM32
//! (48-byte symbols). A picture never leaves its family. The CONNECT's `max_profile_id` byte
//! carries the operator's offer (the top rung of its family), from which the family is decoded.
//! The receiver picks the family from its connect SNR, capped at the offered one, then the
//! highest rung of that family its SNR supports, never above the offer.
use crate::modem::params::{profile_by_id, profile_by_name, Profile};

/// Measured thresholds (receiver-reported dB, dense layout). ROBUST has no threshold.
pub const DEFAULT_THRESHOLDS: [(&str, f64); 6] = [
    ("ROBUST", f64::NEG_INFINITY),
    ("STANDARD", 2.0),
    ("PSK8", 6.0),
    ("FAST", 10.0),
    ("HYPER", 15.0),
    ("QAM32", 18.0),
];

/// Modes the automatic choice never picks. They stay available when chosen by hand.
pub const MANUAL_ONLY: [&str; 2] = ["PSK8", "QAM32"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    A,
    B,
}

pub const DEFAULT_FAMILY: Family = Family::B;

const FAMILY_A_LADDER: [&str; 3] = ["ROBUST", "STANDARD", "PSK8"];
const FAMILY_B_LADDER: [&str; 3] = ["FAST", "HYPER", "QAM32"];

/// Ladder of a family, slow to fast.
pub fn ladder(f: Family) -> &'static [&'static str; 3] {
    match f {
        Family::A => &FAMILY_A_LADDER,
        Family::B => &FAMILY_B_LADDER,
    }
}

/// Family of a profile name, or `None` for an unknown name.
pub fn family_name_of(profile: &str) -> Option<Family> {
    [Family::A, Family::B]
        .into_iter()
        .find(|f| ladder(*f).contains(&profile))
}

/// CONNECT `max_profile_id` for an operator's family choice: the top rung of the family.
pub fn offer_max_profile_id(f: Family) -> u8 {
    profile_by_name(ladder(f)[2]).expect("ladder profile").id
}

/// Family decoded from a CONNECT's `max_profile_id`. A known id gives its family; an id above
/// every known profile is the widest offer (B); a negative value is the narrowest (A).
pub fn offered_family(max_profile_id: i32) -> Family {
    match u8::try_from(max_profile_id).ok().and_then(profile_by_id) {
        Some(p) => family_name_of(p.name).expect("every profile has a family"),
        None if max_profile_id > 5 => Family::B,
        None => Family::A,
    }
}

/// Per family (slow to fast), the rungs an offer allows, in ladder order. Families above the
/// offered one are excluded, and a rung is allowed only if its id is <= the offer and it is not
/// manual-only.
pub fn allowed_profiles(max_profile_id: i32) -> Vec<(Family, Vec<&'static Profile>)> {
    let top = offered_family(max_profile_id);
    [Family::A, Family::B]
        .into_iter()
        .take_while(|f| *f <= top)
        .map(|f| {
            let rungs = ladder(f)
                .iter()
                .filter(|n| !MANUAL_ONLY.contains(n))
                .map(|n| profile_by_name(n).expect("ladder profile"))
                .filter(|p| i32::from(p.id) <= max_profile_id)
                .collect();
            (f, rungs)
        })
        .collect()
}

/// Threshold of a profile name in `thresholds`, if it has one.
fn threshold_of(thresholds: &[(&str, f64)], name: &str) -> Option<f64> {
    thresholds.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// The profile a receiver accepts for an offer of `max_profile_id`: the fastest allowed family
/// with a rung whose threshold is <= `snr_db`, then the highest such rung. ROBUST is the
/// fallback. Never panics.
pub fn choose_profile(snr_db: f64, thresholds: &[(&str, f64)], max_profile_id: i32) -> &'static Profile {
    let robust = profile_by_name("ROBUST").expect("ROBUST profile");
    if snr_db.is_nan() {
        return robust;
    }
    let allowed = allowed_profiles(max_profile_id);
    for f in [Family::B, Family::A] {
        let Some((_, rungs)) = allowed.iter().find(|(fam, _)| *fam == f) else {
            continue;
        };
        let ok: Vec<&'static Profile> = rungs
            .iter()
            .copied()
            .filter(|p| threshold_of(thresholds, p.name).is_some_and(|t| t <= snr_db))
            .collect();
        if let Some(best) = ok.last() {
            return best;
        }
    }
    robust
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_and_offers() {
        assert_eq!(family_name_of("PSK8"), Some(Family::A));
        assert_eq!(family_name_of("FAST"), Some(Family::B));
        assert_eq!(family_name_of("NOPE"), None);
        assert_eq!(offer_max_profile_id(Family::A), 4);
        assert_eq!(offer_max_profile_id(Family::B), 5);
        assert_eq!(offered_family(-1), Family::A);
        assert_eq!(offered_family(3), Family::B);
        assert_eq!(offered_family(200), Family::B);
    }

    #[test]
    fn manual_only_never_chosen_automatically() {
        let p = choose_profile(40.0, &DEFAULT_THRESHOLDS, 5);
        assert_eq!(p.name, "HYPER");
        assert_eq!(choose_profile(-99.0, &DEFAULT_THRESHOLDS, 5).name, "ROBUST");
    }
}
