use yalis_core::*;

const A: Input = Input::key(4);
const CTRL: Input = Input::key(224);
const F12: Input = Input::key(69);

#[test]
fn chord_switches_once_and_suppresses_boundary_holds() {
    let mut s = SwitchCapture::new([CTRL, F12]).unwrap();
    assert_eq!(s.transition(1, A, true).unwrap(), CaptureAction::Down(A));
    assert_eq!(
        s.transition(1, CTRL, true).unwrap(),
        CaptureAction::Down(CTRL)
    );
    assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Switch);
    for _ in 0..5 {
        assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Ignored);
    }
    assert_eq!(s.transition(1, A, false).unwrap(), CaptureAction::Ignored);
    assert_eq!(s.transition(1, F12, false).unwrap(), CaptureAction::Ignored);
    assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Ignored);
    // The chord remains latched until every trigger key is released.
    assert_eq!(s.transition(1, F12, false).unwrap(), CaptureAction::Ignored);
    assert_eq!(
        s.transition(1, CTRL, false).unwrap(),
        CaptureAction::Ignored
    );
    s.transition(1, CTRL, true).unwrap();
    assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Switch);
}

#[test]
fn multiple_keyboards_share_a_physical_lifetime_without_duplicate_downs() {
    let mut s = SwitchCapture::new([F12]).unwrap();
    assert_eq!(s.transition(1, A, true).unwrap(), CaptureAction::Down(A));
    assert_eq!(s.transition(2, A, true).unwrap(), CaptureAction::Ignored);
    assert_eq!(s.transition(1, A, false).unwrap(), CaptureAction::Ignored);
    assert_eq!(s.transition(2, A, false).unwrap(), CaptureAction::Up(A));
}

#[test]
fn single_key_can_switch_again_only_after_release() {
    let mut s = SwitchCapture::new([F12]).unwrap();
    for _ in 0..3 {
        assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Switch);
        assert_eq!(s.transition(1, F12, true).unwrap(), CaptureAction::Ignored);
        assert_eq!(s.transition(1, F12, false).unwrap(), CaptureAction::Ignored);
    }
}

#[test]
fn startup_reconnect_and_manual_stop_cannot_arm_remote_route() {
    for role in [Role::Host, Role::Client] {
        for auto_connect in [false, true] {
            let mut s = Lifecycle::start(role, auto_connect);
            assert_eq!(s.route, Route::Local);
            assert_eq!(s.connected(), auto_connect);
            s.disconnect();
            assert!(!s.connected());
            s.connect();
            assert!(s.connected());
            assert_eq!(s.route, Route::Local);
            s.stop();
            s.connect();
            assert!(!s.connected());
        }
    }
}

#[test]
fn late_commit_cannot_reopen_closed_epoch() {
    let mut s = Lifecycle::start(Role::Host, true);
    let first = s.prepare().unwrap();
    s.close(first).unwrap();
    assert_eq!(s.commit(first), Err(Fault::NotReady));
    s.recovered();
    let next = s.prepare().unwrap();
    assert!(next > first);
    assert_eq!(s.commit(first), Err(Fault::NotReady));
    s.commit(next).unwrap();
    s.connection_lost();
    assert_eq!(s.route, Route::Recovering(next));
    assert_eq!(s.commit(next), Err(Fault::NotReady));
    s.recovered();
    assert_eq!(s.route, Route::Local);
}

#[test]
fn extra_modifiers_do_not_match_a_plain_switch_binding() {
    let mut capture = SwitchCapture::new([F12]).unwrap();
    assert_eq!(
        capture.transition(1, CTRL, true).unwrap(),
        CaptureAction::Down(CTRL)
    );
    assert_eq!(
        capture.transition(1, F12, true).unwrap(),
        CaptureAction::Down(F12)
    );
    assert_eq!(
        capture.transition(1, F12, false).unwrap(),
        CaptureAction::Up(F12)
    );
    assert_eq!(
        capture.transition(1, CTRL, false).unwrap(),
        CaptureAction::Up(CTRL)
    );
    assert_eq!(
        capture.transition(1, F12, true).unwrap(),
        CaptureAction::Switch
    );
}
