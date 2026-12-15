//! Pure geometry and isolated helper transport. No test requests a Quartz write.
use super::*;
use crate::arrangement::NativeDisplay;
use oink_foundation::{Point, Rect};
use std::cell::Cell;

fn fixture() -> Request {
    Request {
        expected: NativeConfiguration {
            displays: vec![
                NativeDisplay {
                    key: "primary".into(),
                    bounds: Rect::new(0., 0., 1440., 900.),
                    primary: true,
                    mirror_of: None,
                    mode: "mac:2880:1800:0".into(),
                },
                NativeDisplay {
                    key: "virtual".into(),
                    bounds: Rect::new(1440., 0., 1600., 900.),
                    primary: false,
                    mirror_of: None,
                    mode: "extension:3200:1800:0".into(),
                },
            ],
        },
        origins: vec![
            NativeOrigin {
                key: "primary".into(),
                origin: Point::default(),
            },
            NativeOrigin {
                key: "virtual".into(),
                origin: Point::new(-1600., 100.),
            },
        ],
    }
}

#[test]
fn accepts_only_the_observed_result_in_native_points_after_callback_lag() {
    let Request { expected, origins } = fixture();
    let target = expected.with_origins(&origins).unwrap();
    let reads = Cell::new(0);
    let observed = apply_with(
        &expected,
        &origins,
        |request| {
            assert_eq!(request.expected, expected);
            assert_eq!(request.origins, origins);
            Ok(())
        },
        || {
            reads.set(reads.get() + 1);
            Ok(if reads.get() == 1 {
                expected.clone()
            } else {
                target.clone()
            })
        },
    )
    .unwrap();
    assert_eq!(observed, target);
    assert_eq!(reads.get(), 2);
}

#[test]
fn normalized_position_mode_change_or_removal_cannot_report_success() {
    let Request { expected, origins } = fixture();
    for change in 0..3 {
        let mut actual = expected.with_origins(&origins).unwrap();
        match change {
            0 => actual.displays[1].bounds.y += 1.,
            1 => actual.displays[1].mode = "new-mode".into(),
            _ => {
                actual.displays.pop();
            }
        }
        assert!(matches!(
            apply_with(&expected, &origins, |_| Ok(()), || Ok(actual.clone())),
            Err(DisplayError::Arrangement(ArrangementError::Changed))
        ));
    }
}

#[test]
fn failed_or_timed_out_write_still_observes_the_actual_desktop() {
    let Request { expected, origins } = fixture();
    let reads = Cell::new(0);
    let result = apply_with(
        &expected,
        &origins,
        |_| Err(DisplayError::Platform("timeout".into())),
        || {
            reads.set(reads.get() + 1);
            Ok(expected.clone())
        },
    );
    assert!(matches!(result, Err(DisplayError::Platform(_))));
    assert_eq!(reads.get(), 1);
}

#[test]
fn no_op_still_checks_the_baseline_and_invalid_edits_do_not_spawn() {
    let Request { expected, mut origins } = fixture();
    let never = |_: &Request| panic!("no helper expected");
    let current = || Ok(expected.clone());
    origins[1].origin = Point::new(1440., 0.);
    assert_eq!(apply_with(&expected, &origins, never, current).unwrap(), expected);
    let mut changed = expected.clone();
    changed.displays[1].mode = "changed".into();
    assert!(matches!(
        apply_with(&expected, &origins, never, || Ok(changed.clone())),
        Err(DisplayError::Arrangement(ArrangementError::Changed))
    ));
    origins[1].origin = Point::new(100., 200.);
    assert!(matches!(
        apply_with(&expected, &origins, never, current),
        Err(DisplayError::Arrangement(ArrangementError::Overlap))
    ));
    origins[0].origin = Point::new(5., 0.);
    assert!(matches!(
        apply_with(&expected, &origins, never, current),
        Err(DisplayError::Arrangement(ArrangementError::Invalid))
    ));
    assert!(apply_with(&expected, &origins[1..], never, current).is_err());
    assert!(crate::macos_display_key(0).is_none());
}

const TEST_MODE: &str = "MELDOW_TEST_ORIGIN_IPC";

/// The test harness runs this function in a fresh process. It exercises the
/// production socket reader and checks the payload without invoking Quartz.
#[test]
fn receive_fixture() {
    let Ok(mode) = env::var(TEST_MODE) else { return };
    if mode == "stall" {
        thread::sleep(TIMEOUT);
        return;
    }
    let request = receive().unwrap();
    let sent = fixture();
    assert_eq!(request.expected, sent.expected);
    assert_eq!(request.origins, sent.origins);
}

fn test_command(mode: &str) -> Command {
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .env(TEST_MODE, mode)
        .args(["--exact", "macos::origin_helper::tests::receive_fixture", "--nocapture"]);
    child
}

#[test]
fn transport_requires_a_private_channel_from_the_same_executable() {
    let (a, _b) = UnixStream::pair().unwrap();
    assert!(!same_parent(&a), "this process cannot act as its own parent");
    let bytes = serde_json::to_vec(&fixture()).unwrap();
    assert!(invoke(test_command("read"), &bytes, TIMEOUT).unwrap().success());
    // A successful no-tests run would incorrectly pass the first assertion.
    assert!(!invoke(test_command("read"), b"{}", TIMEOUT).unwrap().success());
    let too_big = vec![0u8; MAX_BYTES + 1];
    assert_eq!(
        invoke(test_command("read"), &too_big, TIMEOUT).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn blocked_reader_is_terminated_and_reaped_before_return() {
    let err = invoke(test_command("stall"), b"{}", Duration::from_millis(100)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn child_entered_through_a_symbolic_link_accepts_its_real_parent() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("meldow-launch");
    std::os::unix::fs::symlink(executable().unwrap(), &link).unwrap();
    let mut command = Command::new(link);
    command
        .env(TEST_MODE, "read")
        .args(["--exact", "macos::origin_helper::tests::receive_fixture", "--nocapture"]);
    let bytes = serde_json::to_vec(&fixture()).unwrap();
    assert!(invoke(command, &bytes, TIMEOUT).unwrap().success());
}
