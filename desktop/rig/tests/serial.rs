mod common;

use common::{lock, FakeOpener};
use hfrig::{Rig, SerialPttRig};
use hfstation::config::Line;

#[test]
fn test_rts() {
    let op = FakeOpener::new();
    let mut rig = SerialPttRig::open_with(&op, "COM9", Line::Rts, false).unwrap();
    let h = op.first();
    assert_eq!(lock(&h).port, "COM9");
    assert!(!lock(&h).rts, "forced inactive on open");
    rig.ptt(true).unwrap();
    assert!(lock(&h).rts);
    rig.ptt(false).unwrap();
    assert!(!lock(&h).rts);
    assert_eq!(rig.get_freq().unwrap(), None);
    assert_eq!(rig.get_mode().unwrap(), None);
    assert!(rig.set_freq(1.0).is_ok());
    assert_eq!(rig.name(), "serial");
    rig.close();
    let s = lock(&h);
    assert!(s.closed && !s.rts);
}

#[test]
fn test_dtr_does_not_touch_rts_on_ptt() {
    let op = FakeOpener::new();
    let mut rig = SerialPttRig::open_with(&op, "COM9", Line::Dtr, false).unwrap();
    let h = op.first();
    assert!(!lock(&h).dtr);
    let n = lock(&h).history.iter().filter(|x| x.0 == "rts").count();
    rig.ptt(true).unwrap();
    assert!(lock(&h).dtr);
    assert_eq!(lock(&h).history.iter().filter(|x| x.0 == "rts").count(), n);
    rig.ptt(false).unwrap();
    assert!(!lock(&h).dtr);
}

#[test]
fn test_invert() {
    let op = FakeOpener::new();
    let mut rig = SerialPttRig::open_with(&op, "COM9", Line::Rts, true).unwrap();
    let h = op.first();
    assert!(lock(&h).rts, "inactive level when inverted");
    rig.ptt(true).unwrap();
    assert!(!lock(&h).rts);
    rig.ptt(false).unwrap();
    assert!(lock(&h).rts);
}

#[test]
fn test_open_failure_is_rigerror() {
    let mut op = FakeOpener::new();
    op.fail_open = true;
    let e = SerialPttRig::open_with(&op, "COM9", Line::Rts, false).err().unwrap();
    assert!(e.0.contains("COM9"), "{e}");
    assert!(e.0.contains("serial PTT"), "{e}");
}

#[test]
fn test_never_keyed_at_or_before_open() {
    for line in [Line::Rts, Line::Dtr] {
        for invert in [false, true] {
            let op = FakeOpener::new();
            let _rig = SerialPttRig::open_with(&op, "COM9", line, invert).unwrap();
            let h = op.first();
            let (rts, dtr) = lock(&h).states_at_open.expect("opened with the lines preset");
            // PTT line at its inactive level at the moment of open, the other line low
            match line {
                Line::Rts => assert_eq!((rts, dtr), (invert, false)),
                Line::Dtr => assert_eq!((rts, dtr), (false, invert)),
            }
            // and the re-assert right after open is also the inactive level
            let want = ("rts", invert);
            let want = if line == Line::Dtr { ("dtr", invert) } else { want };
            assert_eq!(lock(&h).history.first().copied(), Some(want));
        }
    }
}

#[test]
fn test_setup_failure_after_open_closes_port() {
    let mut op = FakeOpener::new();
    op.fail_set_after_open = true;
    assert!(SerialPttRig::open_with(&op, "COM9", Line::Rts, false).is_err());
    assert!(lock(&op.first()).closed);
}

#[test]
fn set_failure_is_rigerror_naming_line_and_port() {
    let op = FakeOpener::new();
    let mut rig = SerialPttRig::open_with(&op, "COM9", Line::Dtr, false).unwrap();
    lock(&op.first()).fail_set_after_open = true;
    let e = rig.ptt(true).unwrap_err();
    assert!(e.0.contains("DTR") && e.0.contains("COM9"), "{e}");
}

#[test]
fn drop_unkeys_and_closes() {
    let op = FakeOpener::new();
    {
        let mut rig = SerialPttRig::open_with(&op, "COM9", Line::Rts, false).unwrap();
        rig.ptt(true).unwrap();
        assert!(lock(&op.first()).rts);
    }
    let h = op.first();
    let s = lock(&h);
    assert!(!s.rts && s.closed);
}
