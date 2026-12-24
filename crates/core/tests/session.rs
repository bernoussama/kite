//! End to end over the fake seams: observe, gate, dispatch.

use kite_core::action::{AgentAction, MouseButton, Target};
use kite_core::fakes::*;
use kite_core::os::{AxOp, InputOp, StopChannel};
use kite_core::safety::{Refusal, SafetyGate};
use kite_core::screen_graph::Stale;
use kite_core::session::{Outcome, Session};
use std::time::{Duration, Instant};

struct Rig {
    session: Session,
    screen: FakeScreenCapture,
    ax: FakeAccessibility,
    input: FakeInputInjector,
    stop: FakeStopMonitor,
}

fn rig(gate: SafetyGate) -> Rig {
    let (screen, ax) = (FakeScreenCapture::default(), FakeAccessibility::default());
    let (input, stop) = (FakeInputInjector::default(), FakeStopMonitor::default());
    let mut platform = platform();
    platform.capture = Box::new(screen.clone());
    platform.accessibility = Box::new(ax.clone());
    platform.input = Box::new(input.clone());
    platform.stop = Box::new(stop.clone());
    Rig {
        session: Session::new(platform, gate),
        screen,
        ax,
        input,
        stop,
    }
}

fn click(id: &str) -> AgentAction {
    AgentAction::Click {
        target: Target::AxId(id.into()),
        button: MouseButton::Left,
        count: 1,
    }
}

#[test]
fn drive_clicks_the_resolved_point_on_a_negative_origin_display() {
    let mut rig = rig(SafetyGate::drive());
    let seen = rig.session.observe().unwrap();
    assert!(rig.input.0.borrow().is_empty());
    assert_eq!(
        rig.session.step(&click(SAVE), &seen).unwrap(),
        Outcome::Executed
    );
    let ops = rig.input.0.borrow();
    let [InputOp::Click { at, .. }] = ops.as_slice() else {
        panic!("{ops:?}")
    };
    assert_eq!((at.x, at.y), (2140.0, 116.0));
}

#[test]
fn drive_refuses_when_the_window_changed_after_the_model_looked() {
    let mut rig = rig(SafetyGate::drive());
    let seen = rig.session.observe().unwrap();
    rig.screen.0.borrow_mut().window.as_mut().unwrap().address = "0xpopup".into();
    let outcome = rig.session.step(&click(SAVE), &seen).unwrap();
    assert_eq!(outcome, Outcome::Refused(Refusal::Stale(Stale::Window)));
    assert!(rig.input.0.borrow().is_empty());
}

#[test]
fn stopping_a_countdown_cancels_it_at_once() {
    let mut rig = rig(SafetyGate::drive());
    let seen = rig.session.observe().unwrap();
    let outcome = rig.session.step(&click(DELETE), &seen).unwrap();
    let Outcome::NeedsConfirmation { ticket, .. } = outcome else {
        panic!("{outcome:?}")
    };

    rig.stop.0.borrow_mut().fired = Some(StopChannel::StopFile);
    let start = Instant::now();
    let outcome = rig.session.confirm(ticket, &seen).unwrap();
    assert_eq!(
        outcome,
        Outcome::Refused(Refusal::Stopped(StopChannel::StopFile))
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(rig.input.0.borrow().is_empty());
}

#[test]
fn background_writes_through_accessibility_without_touching_input() {
    let mut rig = rig(SafetyGate::background(APP));
    let seen = rig.session.observe().unwrap();
    assert_eq!(
        seen.tree.get(EMAIL).unwrap().value.as_deref(),
        Some("me@example.com")
    );
    let set = AgentAction::AxSetValue {
        id: EMAIL.into(),
        value: "new@example.com".into(),
    };
    assert_eq!(rig.session.step(&set, &seen).unwrap(), Outcome::Executed);
    let after = rig.session.observe().unwrap();
    assert_eq!(
        after.tree.get(EMAIL).unwrap().value.as_deref(),
        Some("new@example.com")
    );
    assert!(matches!(
        rig.ax.0.borrow().performed[..],
        [AxOp::SetValue { .. }]
    ));

    let refused = rig.session.step(&click(SAVE), &after).unwrap();
    assert!(matches!(refused, Outcome::Refused(Refusal::Mode(_))));
    assert!(rig.input.0.borrow().is_empty());
}

#[test]
fn dry_run_has_no_side_effects_and_never_exposes_the_password() {
    let mut rig = rig(SafetyGate::dry_run());
    let seen = rig.session.observe().unwrap();
    assert!(!format!("{seen:?}").contains(FAKE_SECRET));
    for action in [
        click(SAVE),
        AgentAction::AxInvoke {
            id: SAVE.into(),
            action: None,
        },
    ] {
        assert!(matches!(
            rig.session.step(&action, &seen).unwrap(),
            Outcome::Planned(_)
        ));
    }
    assert!(rig.input.0.borrow().is_empty() && rig.ax.0.borrow().performed.is_empty());
}

#[test]
fn a_chosen_display_is_captured_while_it_is_connected() {
    let shown = |name: &str| {
        let mut session =
            Session::new(platform(), SafetyGate::guide()).on_display(Some(name.into()));
        session.observe().unwrap().display.name
    };
    assert_eq!(shown("eDP-1"), "eDP-1");
    assert_eq!(shown("unplugged"), "DP-1", "the window's own");
}
