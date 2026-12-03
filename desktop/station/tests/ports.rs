use hfcore::modem::params::FS;
use hfstation::ports::{
    release_ptt, AudioPort, Clock, FakeRig, ManualClock, MemoryAudio, Rig, RigCall, WallClock,
};

#[test]
fn test_manual_clock_and_memory_audio() {
    let clock = ManualClock::new(5.0);
    assert_eq!(clock.now(), 5.0);
    clock.advance(0.5);
    assert_eq!(clock.now(), 5.5);
    let mut audio = MemoryAudio::new(clock.clone());
    assert!(audio.read().is_empty());
    audio.push(&[1.0; 10]);
    audio.push(&[0.0; 5]);
    assert_eq!(audio.read().len(), 15);
    assert!(audio.read().is_empty());
    audio.play(vec![0.25; FS]); // 1 s
    assert!(audio.is_playing());
    assert_eq!(audio.played[0].0, 5.5);
    assert_eq!(audio.played[0].1.len(), FS);
    clock.advance(0.5);
    assert!(audio.is_playing());
    let seg = audio.played_between(5.0, 6.5);
    assert_eq!(seg.len(), FS * 3 / 2);
    assert!(seg[..FS / 2].iter().all(|&v| v == 0.0));
    assert!(seg[FS / 2..].iter().all(|&v| v == 0.25));
    clock.advance(0.5);
    assert!(!audio.is_playing());
    audio.play(vec![0.25; FS]);
    clock.advance(0.25);
    audio.stop();
    assert!(!audio.is_playing());
    assert_eq!(audio.played[1].1.len(), FS / 4, "truncated to what actually played");
}

#[test]
fn played_between_handles_empty_and_reversed_windows() {
    let clock = ManualClock::default();
    let audio = MemoryAudio::new(clock);
    assert!(audio.played_between(1.0, 1.0).is_empty());
    assert!(audio.played_between(2.0, 1.0).is_empty());
}

#[test]
#[should_panic(expected = "backwards")]
fn manual_clock_cannot_go_backwards() {
    ManualClock::new(0.0).advance(-0.1);
}

#[test]
fn wall_clock_is_monotonic() {
    let c = WallClock::new();
    let a = c.now();
    assert!(c.now() >= a && a >= 0.0);
}

fn rig() -> (ManualClock, FakeRig) {
    let clock = ManualClock::new(0.0);
    (clock.clone(), FakeRig::new(clock, 14_100_000.0, "USB"))
}

#[test]
fn fake_rig_records_calls_and_state() {
    let (clock, handle) = rig();
    let mut r: Box<dyn Rig> = Box::new(handle.clone());
    assert_eq!(r.name(), "fake");
    clock.advance(2.0);
    r.ptt(true).unwrap();
    assert!(handle.keyed());
    clock.advance(1.0);
    r.ptt(false).unwrap();
    assert!(!handle.keyed());
    assert_eq!(handle.ptt_log(), vec![(2.0, true), (3.0, false)]);
    assert_eq!(handle.ptt_times(true), vec![2.0]);
    assert_eq!(r.get_freq().unwrap(), Some(14_100_000.0));
    r.set_freq(7_100_000.0).unwrap();
    assert_eq!(handle.dial(), 7_100_000.0);
    assert_eq!(r.get_mode().unwrap().as_deref(), Some("USB"));
    r.close();
    assert!(handle.closed());
    assert_eq!(
        handle.calls(),
        vec![
            RigCall::Ptt(true),
            RigCall::Ptt(false),
            RigCall::GetFreq,
            RigCall::SetFreq(7_100_000.0),
            RigCall::GetMode,
            RigCall::Close
        ]
    );
}

#[test]
fn fake_rig_readout_errors() {
    let (_c, handle) = rig();
    let mut r = handle.clone();
    handle.set_freq_error(true);
    handle.set_mode_error(true);
    assert!(r.get_freq().is_err());
    assert!(r.get_mode().is_err());
    handle.set_freq_error(false);
    assert_eq!(r.get_freq().unwrap(), Some(14_100_000.0));
}

#[test]
fn ptt_on_fails_n_times_then_succeeds_and_failed_calls_are_logged() {
    let (_c, handle) = rig();
    let mut r = handle.clone();
    handle.fail_ptt_on(2);
    assert!(r.ptt(true).is_err());
    assert!(!handle.keyed());
    assert!(r.ptt(true).is_err());
    assert!(r.ptt(true).is_ok());
    assert!(handle.keyed());
    assert_eq!(handle.ptt_times(true).len(), 3);
}

#[test]
fn release_ptt_retries_once() {
    let (_c, handle) = rig();
    let mut r = handle.clone();
    r.ptt(true).unwrap();
    handle.fail_ptt_off(1);
    assert!(release_ptt(&mut r).is_ok(), "one failure is retried");
    assert!(!handle.keyed());
    assert_eq!(handle.ptt_times(false).len(), 2);
}

#[test]
fn release_ptt_gives_up_after_one_retry() {
    let (_c, handle) = rig();
    let mut r = handle.clone();
    r.ptt(true).unwrap();
    handle.fail_ptt_off(2);
    let e = release_ptt(&mut r).unwrap_err();
    assert!(e.0.contains("un-key failed"));
    assert!(handle.keyed(), "still keyed: the caller must report it");
    assert_eq!(handle.ptt_times(false).len(), 2, "exactly one retry");
}

#[test]
fn rig_trait_object_is_send() {
    fn needs_send<T: Send>(_: &T) {}
    let (_c, handle) = rig();
    let b: Box<dyn Rig> = Box::new(handle);
    needs_send(&b);
    let a: Box<dyn AudioPort> = Box::new(MemoryAudio::new(ManualClock::default()));
    needs_send(&a);
    let f: Box<dyn hfstation::session::SessionFactory> = Box::new(hfstation::session::IgnoreConnects);
    needs_send(&f);
}

// ---- PttGuard (Python `ptt_guard`, tests/rig/test_factory.py test_guard_*)
mod guard {
    use hfstation::ports::{PttGuard, Rig, RigError};
    use std::sync::{Arc, Mutex};

    /// Python `_RecRig`: records every ptt() call; un-keying fails `fail_off` times;
    /// `fail_key` makes keying fail after recording.
    struct RecRig {
        calls: Arc<Mutex<Vec<bool>>>,
        fail_off: u32,
        fail_key: bool,
    }

    fn rec(fail_off: u32, fail_key: bool) -> (RecRig, Arc<Mutex<Vec<bool>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (RecRig { calls: calls.clone(), fail_off, fail_key }, calls)
    }

    fn calls(c: &Arc<Mutex<Vec<bool>>>) -> Vec<bool> {
        c.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    impl Rig for RecRig {
        fn name(&self) -> &str {
            "rec"
        }
        fn ptt(&mut self, on: bool) -> Result<(), RigError> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(on);
            if !on && self.fail_off > 0 {
                self.fail_off -= 1;
                return Err(RigError("rec: un-key failed".into()));
            }
            if on && self.fail_key {
                return Err(RigError("rec: key failed".into()));
            }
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

    #[test]
    fn test_guard_releases_on_exception() {
        let (mut r, c) = rec(0, false);
        let c2 = c.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = PttGuard::new(&mut r).unwrap();
            assert_eq!(calls(&c2), [true]);
            panic!("boom");
        }));
        assert!(res.is_err());
        assert_eq!(calls(&c), [true, false]);
    }

    #[test]
    fn test_guard_normal_exit() {
        let (mut r, c) = rec(0, false);
        {
            let _g = PttGuard::new(&mut r).unwrap();
        }
        assert_eq!(calls(&c), [true, false]);
        let (mut r, c) = rec(0, false);
        PttGuard::new(&mut r).unwrap().release().unwrap();
        assert_eq!(calls(&c), [true, false], "explicit release un-keys once, not again on drop");
    }

    #[test]
    fn test_guard_unkey_failure_reraises() {
        let (mut r, c) = rec(5, false);
        let g = PttGuard::new(&mut r).unwrap();
        assert!(g.release().is_err());
        assert_eq!(calls(&c), [true, false, false]);
    }

    #[test]
    fn test_guard_releases_when_keying_fails() {
        let (mut r, c) = rec(0, true);
        let e = PttGuard::new(&mut r).err().unwrap();
        assert!(e.0.contains("key failed"), "{e}");
        assert_eq!(calls(&c), [true, false]);
    }
}