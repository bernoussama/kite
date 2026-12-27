//! End to end over the fake seams: observe, gate, dispatch.

use kite_core::action::{AgentAction, MouseButton, Target};
use kite_core::coords::{DisplayRect, GlobalPt};
use kite_core::fakes::*;
use kite_core::os::{AxOp, InputOp, Result, ScreenCapture, StopChannel, WindowQuery};
use kite_core::safety::{Answer, Refusal, SafetyGate, TOO_SOON};
use kite_core::screen_graph::{Frame, Stale, WindowIdentity};
use kite_core::session::{Outcome, Session};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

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
    let outcome = rig.session.confirm(ticket, &seen, &mut || None).unwrap();
    assert_eq!(
        outcome,
        Outcome::Refused(Refusal::Stopped(StopChannel::StopFile))
    );
    assert!(rig.stop.0.borrow().ignored < 5, "it waited on");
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

/// Click delete and answer the question with `answer`.
fn delete(rig: &mut Rig, answer: &mut dyn FnMut() -> Option<Answer>) -> Outcome {
    let seen = rig.session.observe().unwrap();
    let outcome = rig.session.step(&click(DELETE), &seen).unwrap();
    let Outcome::NeedsConfirmation { ticket, .. } = outcome else {
        panic!("{outcome:?}")
    };
    rig.session.confirm(ticket, &seen, answer).unwrap()
}

#[test]
fn using_the_computer_during_a_question_is_neither_a_yes_nor_a_stop() {
    for said in [Answer::No, Answer::Yes(Instant::now() + 2 * TOO_SOON)] {
        let mut rig = rig(SafetyGate::drive());
        let stop = rig.stop.clone();
        let mut asked = 0;
        let outcome = delete(&mut rig, &mut || {
            stop.touch();
            asked += 1;
            (asked > 5).then_some(said)
        });
        assert_eq!(asked, 6);
        let yes = said != Answer::No;
        let expected = if yes {
            Outcome::Executed
        } else {
            Outcome::Refused(Refusal::NotApproved)
        };
        assert_eq!(outcome, expected);
        assert_eq!(rig.input.0.borrow().len(), usize::from(yes));
        // From here on it is a takeover again, whatever the answer was.
        rig.stop.touch();
        assert!(rig.stop.0.borrow().fired.is_some());
    }
}

/// The user moves the mouse whenever Kite looks at the screen after they answered.
struct Restless(FakeScreenCapture, FakeStopMonitor, Rc<Cell<bool>>);

impl ScreenCapture for Restless {
    fn displays(&mut self) -> Result<Vec<DisplayRect>> {
        self.0.displays()
    }
    fn window(&mut self, query: WindowQuery) -> Result<Option<WindowIdentity>> {
        self.0.window(query)
    }
    fn covered(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<bool> {
        self.0.covered(window, at)
    }
    fn focus(&mut self, window: &WindowIdentity) -> Result<()> {
        self.0.focus(window)
    }
    fn capture(&mut self, display: &DisplayRect) -> Result<Frame> {
        if self.2.get() {
            self.1.touch();
        }
        self.0.capture(display)
    }
}

#[test]
fn input_between_the_yes_and_the_action_still_stops_the_run() {
    let mut rig = rig(SafetyGate::drive());
    let answered = Rc::new(Cell::new(false));
    let restless = Restless(rig.screen.clone(), rig.stop.clone(), answered.clone());
    rig.session.platform.capture = Box::new(restless);
    let outcome = delete(&mut rig, &mut || {
        answered.set(true);
        Some(Answer::Yes(Instant::now() + TOO_SOON))
    });
    let stopped = Refusal::Stopped(StopChannel::PhysicalInput);
    assert_eq!(outcome, Outcome::Refused(stopped));
    assert!(rig.input.0.borrow().is_empty());
}

#[test]
fn allowing_after_focus_follows_mouse_restores_the_target_window_and_never_hits_another() {
    let orig = window();
    let other = WindowIdentity {
        address: "0xother".into(),
        ..orig.clone()
    };

    // Case 1: focus moved to a sibling tiled window while answering; target is still shown.
    let mut restored = rig(SafetyGate::drive());
    let screen = restored.screen.clone();
    let outcome = delete(&mut restored, &mut || {
        let mut state = screen.0.borrow_mut();
        state.restore_window = Some(orig.clone());
        state.window = Some(other.clone());
        Some(Answer::Yes(Instant::now() + TOO_SOON))
    });
    assert_eq!(outcome, Outcome::Executed);
    assert_eq!(restored.input.0.borrow().len(), 1);
    assert_eq!(
        restored
            .screen
            .0
            .borrow()
            .window
            .as_ref()
            .map(|w| w.address.as_str()),
        Some(orig.address.as_str())
    );

    // Case 2: target window is no longer restorable; refuse instead of acting on `other`.
    let mut gone = rig(SafetyGate::drive());
    let screen = gone.screen.clone();
    let outcome = delete(&mut gone, &mut || {
        let mut state = screen.0.borrow_mut();
        state.restore_window = None;
        state.window = Some(other.clone());
        Some(Answer::Yes(Instant::now() + TOO_SOON))
    });
    assert_eq!(outcome, Outcome::Refused(Refusal::Stale(Stale::Window)));
    assert!(gone.input.0.borrow().is_empty());
}

#[test]
fn drive_switches_only_to_a_window_it_listed_that_is_still_open() {
    let mut rig = rig(SafetyGate::drive());
    let other = WindowIdentity {
        address: "0xother".into(),
        title: "Notes".into(),
        ..window()
    };
    rig.screen.0.borrow_mut().others = vec![window(), other.clone()];
    let seen = rig.session.observe().unwrap();
    // The focused window is not one of the others.
    assert_eq!(seen.others, vec![other.clone()]);
    let switch = |to: &str| AgentAction::SwitchWindow { window: to.into() };

    let outcome = rig.session.step(&switch("0xmade-up"), &seen).unwrap();
    assert!(matches!(outcome, Outcome::Refused(Refusal::Invalid(_))));

    rig.screen.0.borrow_mut().others.clear();
    let outcome = rig.session.step(&switch("0xother"), &seen).unwrap();
    assert_eq!(outcome, Outcome::Refused(Refusal::Stale(Stale::Window)));

    rig.screen.0.borrow_mut().others = vec![other];
    let outcome = rig.session.step(&switch("0xother"), &seen).unwrap();
    assert_eq!(outcome, Outcome::Executed);
    let focused = rig.screen.window(WindowQuery::Focused).unwrap().unwrap();
    assert_eq!(focused.address, "0xother");
}

#[test]
fn kite_keeps_its_hands_off_the_terminal_it_runs_in() {
    let mut rig = rig(SafetyGate::drive());
    let other = WindowIdentity {
        address: "0xother".into(),
        ..window()
    };
    let terminal = window().address;
    rig.screen.0.borrow_mut().others = vec![other.clone()];
    rig.screen.0.borrow_mut().host = Some(terminal.clone());
    let seen = rig.session.observe().unwrap();
    let outcome = rig.session.step(&click(SAVE), &seen).unwrap();
    assert_eq!(outcome, Outcome::Refused(Refusal::OwnTerminal));
    assert!(rig.input.0.borrow().is_empty());

    // It can still leave, and is not offered the way back.
    let switch = AgentAction::SwitchWindow {
        window: "0xother".into(),
    };
    let outcome = rig.session.step(&switch, &seen).unwrap();
    assert_eq!(outcome, Outcome::Executed);
    rig.screen.0.borrow_mut().others = vec![window()];
    assert_eq!(rig.session.observe().unwrap().others, Vec::new());
}

fn run(line: &str) -> AgentAction {
    AgentAction::Run {
        command: line.split(' ').map(Into::into).collect(),
    }
}

#[test]
fn listed_commands_run_and_only_risky_ones_wait_for_a_yes() {
    let mut rig = rig(SafetyGate::drive());
    // Opening an app is fine from Kite's own terminal; acting on that window is not.
    rig.screen.0.borrow_mut().host = Some(window().address);
    let seen = rig.session.observe().unwrap();
    let outcome = rig
        .session
        .step(&run("open gimp new-workspace"), &seen)
        .unwrap();
    assert_eq!(outcome, Outcome::Ran("done".into()));
    let outcome = rig.session.step(&run("window close"), &seen).unwrap();
    assert_eq!(outcome, Outcome::Refused(Refusal::OwnTerminal));

    let outcome = rig
        .session
        .step(&run("omarchy-system shutdown"), &seen)
        .unwrap();
    assert!(matches!(outcome, Outcome::NeedsConfirmation { .. }));
    let outcome = rig
        .session
        .step(&run("hyprctl dispatch exit"), &seen)
        .unwrap();
    assert!(matches!(outcome, Outcome::Refused(Refusal::Invalid(_))));
    assert_eq!(rig.screen.0.borrow().ran.len(), 1);
}
