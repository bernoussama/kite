//! Real injection and real AT-SPI against a GTK window in a private headless
//! compositor. Run it with `scripts/live-wayland-test.sh`, never on a live desktop.
#![cfg(target_os = "linux")]

use kite_core::action::{AgentAction, Modifier, MouseButton, Target};
use kite_core::coords::{DisplayRect, GlobalPt};
use kite_core::fakes::FakeStopMonitor;
use kite_core::os::{PlatformError, Result, ScreenCapture, WindowQuery};
use kite_core::safety::{Ask, Refusal, SafetyGate};
use kite_core::screen_graph::{Frame, ScreenSnapshot, WindowIdentity};
use kite_core::session::{Outcome, Session};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// Real capture, plus the window identity only Hyprland would provide.
struct Pinned {
    capture: Box<dyn ScreenCapture>,
    window: WindowIdentity,
}

impl ScreenCapture for Pinned {
    fn displays(&mut self) -> Result<Vec<DisplayRect>> {
        self.capture.displays()
    }
    fn capture(&mut self, display: &DisplayRect) -> Result<Frame> {
        self.capture.capture(display)
    }
    fn window(&mut self, _: WindowQuery) -> Result<Option<WindowIdentity>> {
        Ok(Some(self.window.clone()))
    }
    fn covered(&mut self, _: &WindowIdentity, _: GlobalPt) -> Result<bool> {
        Ok(false)
    }
}

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn eventually<T>(what: &str, mut attempt: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(found) = attempt() {
            return found;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn session(gate: SafetyGate, app: &App) -> (Session, DisplayRect) {
    let mut platform = kite_platform::detect_platform();
    assert_eq!(
        platform.capabilities.backend, "wlroots",
        "not an isolated compositor"
    );
    let displays = platform.capabilities.displays.clone();
    let display = displays
        .into_iter()
        .find(|d| d.rect.x < 0.0 && d.rect.y < 0.0)
        .unwrap();
    let window = WindowIdentity {
        process: platform.accessibility.process(app.0.id()).unwrap(),
        address: String::new(),
        title: "Kite fixture".into(),
        class: String::new(),
        bounds: display.rect,
    };
    platform.capture = Box::new(Pinned {
        capture: platform.capture,
        window,
    });
    // The real monitor watches the developer's own keyboard and mouse.
    platform.stop = Box::new(FakeStopMonitor::default());
    (Session::new(platform, gate), display)
}

fn id(snap: &ScreenSnapshot, name: &str) -> Option<String> {
    let named = |n: &&kite_core::screen_graph::AxNode| n.name == name;
    snap.tree.nodes().iter().find(named).map(|n| n.id.clone())
}

/// Observe and act, again if an animation made the target stale in between.
fn act(session: &mut Session, action: impl Fn(&ScreenSnapshot) -> AgentAction) -> Outcome {
    eventually("a steady target", || {
        let seen = session.observe().unwrap();
        match session.step(&action(&seen), &seen) {
            Ok(Outcome::Refused(Refusal::Stale(_))) | Err(PlatformError::Stopped(_)) => None,
            Ok(outcome) => Some(outcome),
            Err(e) => panic!("{e}"),
        }
    })
}

#[test]
#[ignore = "needs scripts/live-wayland-test.sh"]
fn drives_a_real_window_on_a_negative_origin_display() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("events");
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture.py");
    let app = App(Command::new("python3")
        .arg(fixture)
        .arg(&log)
        .spawn()
        .unwrap());
    let events = || std::fs::read_to_string(&log).unwrap_or_default();
    let logged = |line: &str| {
        eventually(line, || events().lines().any(|l| l == line).then_some(()));
    };

    let (mut drive, display) = session(SafetyGate::drive(), &app);
    let seen = eventually("the fixture's tree", || {
        let seen = drive.observe().unwrap();
        id(&seen, "Save").is_some().then_some(seen)
    });
    assert_eq!(seen.tree.nodes().iter().filter(|n| n.sensitive).count(), 1);
    assert!(!format!("{:?}", seen.tree).contains("correct-horse"));
    let save_node = seen
        .tree
        .nodes()
        .iter()
        .find(|n| n.name == "Save")
        .expect("Save node");
    assert!(
        save_node.actions.iter().any(|a| a == "click"),
        "expected real action name 'click', got {:?}",
        save_node.actions
    );

    let click = |target| AgentAction::Click {
        target,
        button: MouseButton::Left,
        count: kite_core::action::ClickCount::ONE,
    };
    let on = |snap: &ScreenSnapshot, name: &str| Target::AxId(id(snap, name).unwrap());
    assert_eq!(act(&mut drive, |s| click(on(s, "Save"))), Outcome::Executed);
    logged("clicked Save");
    let outcome = act(&mut drive, |s| click(on(s, "Delete account")));
    match outcome {
        Outcome::NeedsConfirmation { ticket, .. } => assert_eq!(ticket.ask(), Ask::Yes),
        other => panic!("{other:?}"),
    }

    let at = |x: f64, y: f64| {
        Target::Global(GlobalPt {
            x: display.rect.x + x,
            y: display.rect.y + y,
        })
    };
    // An empty margin corner of the window has no named control: unknown target -> countdown.
    match act(&mut drive, |_| click(at(10.0, 10.0))) {
        Outcome::NeedsConfirmation { ticket, .. } => assert_eq!(ticket.ask(), Ask::Countdown),
        other => panic!("{other:?}"),
    }

    // A named label with no GdkWindow, so raw clicks/drags/scrolls reach `window`.
    let area = seen
        .tree
        .nodes()
        .iter()
        .find(|n| n.name == "Open area")
        .and_then(|n| n.bounds)
        .expect("Open area bounds");
    let (dx, dy) = (
        (area.center().x - display.rect.x).round(),
        (area.center().y - display.rect.y).round(),
    );
    assert_eq!(act(&mut drive, |_| click(at(dx, dy))), Outcome::Executed);
    logged(&format!("press {dx:.0} {dy:.0}"));
    // Longer than a double click may take. GTK would report one as a press without a release.
    std::thread::sleep(Duration::from_millis(600));
    let count = |line: &str| events().lines().filter(|l| *l == line).count();
    let release_line = format!("release {dx:.0} {dy:.0}");
    let press_line = format!("press {dx:.0} {dy:.0}");
    let first = count(&release_line);
    assert_eq!(act(&mut drive, |_| click(at(dx, dy))), Outcome::Executed);
    eventually("the second click", || {
        (count(&release_line) == 2 * first).then_some(())
    });
    assert_eq!(count(&press_line), 2 * first, "not a double click");
    let (fx, fy, tx, ty) = (dx - 100.0, dy - 50.0, dx + 100.0, dy + 50.0);
    let drag = |_: &ScreenSnapshot| AgentAction::Drag {
        from: at(fx, fy),
        to: at(tx, ty),
    };
    assert_eq!(act(&mut drive, drag), Outcome::Executed);
    logged(&format!("press {fx:.0} {fy:.0}"));
    logged(&format!("release {tx:.0} {ty:.0}"));
    let scroll = |_: &ScreenSnapshot| AgentAction::Scroll {
        target: at(dx, dy),
        dx: kite_core::action::ScrollNotches::ZERO,
        dy: kite_core::action::ScrollNotches::new(2).unwrap(),
    };
    assert_eq!(act(&mut drive, scroll), Outcome::Executed);
    eventually("a downward scroll", || {
        let deltas: Vec<f64> = events()
            .lines()
            .filter_map(|l| l.strip_prefix("scroll ")?.parse().ok())
            .collect();
        (deltas.iter().sum::<f64>() > 0.0).then_some(())
    });

    // Keyval, modifier mask and hardware keycode (evdev + 8) as the window sees them.
    assert_eq!(
        act(&mut drive, |s| click(on(s, "Email"))),
        Outcome::Executed
    );
    let chords: [(&[Modifier], &str, &str); 4] = [
        (&[], "Home", "key Home 0 110"),
        (&[Modifier::Shift], "End", "key End 1 115"),
        (&[Modifier::Ctrl], "C", "key c 4 54"),
        (&[Modifier::Alt], "F10", "key F10 8 76"),
    ];
    for (mods, key, received) in chords {
        let chord = AgentAction::KeyChord {
            mods: mods.to_vec(),
            key: key.into(),
        };
        assert_eq!(act(&mut drive, |_| chord.clone()), Outcome::Executed);
        logged(received);
    }
    // ASCII goes through Kite's own keyboard, the rest through wtype.
    let set = |value: &str| {
        let value = value.to_owned();
        move |s: &ScreenSnapshot| AgentAction::AxSetValue {
            id: id(s, "Email").unwrap(),
            value: value.clone(),
        }
    };
    assert_eq!(act(&mut drive, set("")), Outcome::Executed);
    let mut typed = String::new();
    for text in [
        "{a_b} ~ \"C\" | 100%",
        " héllo ✓ longer than one chunk",
        " end",
    ] {
        typed.push_str(text);
        let typing = AgentAction::TypeText { text: text.into() };
        assert_eq!(act(&mut drive, |_| typing.clone()), Outcome::Executed);
        logged(&format!("email {typed}"));
    }

    let process = seen.window.unwrap().process;
    let (mut background, _) = session(SafetyGate::background(process), &app);
    assert_eq!(act(&mut background, set("set quietly")), Outcome::Executed);
    logged("email set quietly");
    let clicks = || events().lines().filter(|l| *l == "clicked Save").count();
    assert_eq!(clicks(), 1);
    let invoke = |s: &ScreenSnapshot| click(on(s, "Save"));
    assert_eq!(act(&mut background, invoke), Outcome::Executed);
    eventually("the invoked button", || (clicks() == 2).then_some(()));
    assert!(!events().contains("clicked Delete"));
}
