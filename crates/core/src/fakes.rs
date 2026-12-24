//! Deterministic in-memory backends: a two-monitor desktop with a negative-origin
//! display and one sign-in window. Clone a fake before boxing it to keep a handle on
//! its state.

use crate::coords::{DisplayRect, GlobalRect};
use crate::os::*;
use crate::safety::Permit;
use crate::screen_graph::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

pub const APP: ProcessRef = ProcessRef {
    pid: 4242,
    start_time: 1000,
};
pub const EMAIL: &str = "a2";
pub const PASSWORD: &str = "a3";
pub const SAVE: &str = "a4";
pub const DELETE: &str = "a5";
/// What the fake password field really holds. It must never leave the backend.
pub const FAKE_SECRET: &str = "correct-horse";

pub fn displays() -> Vec<DisplayRect> {
    let display = |name: &str, x, y, focused| DisplayRect {
        name: name.into(),
        rect: GlobalRect::new(x, y, 1920.0, 1080.0),
        scale: 1.0,
        focused,
    };
    vec![
        display("eDP-1", 0.0, 0.0, false),
        display("DP-1", 1920.0, -210.0, true),
    ]
}

pub fn window() -> WindowIdentity {
    WindowIdentity {
        process: APP,
        address: "0xfake".into(),
        title: "Account settings".into(),
        class: "fake.app".into(),
        bounds: GlobalRect::new(2000.0, -150.0, 800.0, 600.0),
    }
}

/// The window's tree before redaction.
fn raw_nodes() -> Vec<AxNode> {
    let node = |id: &str, parent: Option<&str>, role: &str, name: &str, y: f64| AxNode {
        id: id.into(),
        parent: parent.map(Into::into),
        role: role.into(),
        name: name.into(),
        bounds: Some(GlobalRect::new(2040.0, y, 200.0, 32.0)),
        ..AxNode::default()
    };
    let button = |id, name, y| AxNode {
        actions: vec!["click".into()],
        ..node(id, Some("a1"), "button", name, y)
    };
    vec![
        AxNode {
            bounds: Some(window().bounds),
            ..node("a1", None, "frame", "Account settings", 0.0)
        },
        AxNode {
            value: Some("me@example.com".into()),
            focused: true,
            editable: true,
            ..node(EMAIL, Some("a1"), "entry", "Email", -100.0)
        },
        AxNode {
            value: Some(FAKE_SECRET.into()),
            editable: true,
            ..node(PASSWORD, Some("a1"), "password text", "Password", 0.0)
        },
        button(SAVE, "Save", 100.0),
        button(DELETE, "Delete account", 200.0),
        AxNode {
            bounds: Some(GlobalRect::new(2100.0, 206.0, 80.0, 20.0)),
            ..node("a6", Some(DELETE), "label", "", 0.0)
        },
    ]
}

fn blank_frame() -> Frame {
    Frame::new(1920, 1080, vec![32; 1920 * 1080 * 3]).expect("dimensions match")
}

/// A snapshot of the fake desktop.
pub fn snapshot(tiles: &mut TileGrid) -> ScreenSnapshot {
    let all = displays();
    let display = all[1].clone();
    let tree = AxTree::new(raw_nodes(), false);
    ScreenSnapshot::new(all, display, Some(window()), tree, blank_frame(), tiles)
}

pub struct ScreenState {
    pub displays: Vec<DisplayRect>,
    pub window: Option<WindowIdentity>,
    pub frame: Frame,
}

#[derive(Clone)]
pub struct FakeScreenCapture(pub Rc<RefCell<ScreenState>>);

impl Default for FakeScreenCapture {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(ScreenState {
            displays: displays(),
            window: Some(window()),
            frame: blank_frame(),
        })))
    }
}

impl ScreenCapture for FakeScreenCapture {
    fn displays(&mut self) -> Result<Vec<DisplayRect>> {
        Ok(self.0.borrow().displays.clone())
    }

    fn capture(&mut self, _: &DisplayRect) -> Result<Frame> {
        Ok(self.0.borrow().frame.clone())
    }

    fn window(&mut self, query: WindowQuery) -> Result<Option<WindowIdentity>> {
        let window = self.0.borrow().window.clone();
        Ok(window.filter(|w| match query {
            WindowQuery::Focused => true,
            WindowQuery::Of(process) => w.process == process,
        }))
    }
}

pub struct AxState {
    /// Unredacted, as an app would report them.
    pub nodes: Vec<AxNode>,
    pub process: Option<ProcessRef>,
    pub performed: Vec<AxOp>,
}

#[derive(Clone)]
pub struct FakeAccessibility(pub Rc<RefCell<AxState>>);

impl Default for FakeAccessibility {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(AxState {
            nodes: raw_nodes(),
            process: Some(APP),
            performed: Vec::new(),
        })))
    }
}

impl Accessibility for FakeAccessibility {
    fn snapshot(&mut self, _: &WindowIdentity) -> Result<AxTree> {
        Ok(AxTree::new(self.0.borrow().nodes.clone(), false))
    }

    fn perform(&mut self, permit: Permit<AxOp>, _: ProcessRef) -> Result<()> {
        let op = permit.into_op();
        let mut state = self.0.borrow_mut();
        if let AxOp::SetValue { id, value } = &op {
            let node = state.nodes.iter_mut().find(|n| n.id == *id);
            node.ok_or_else(|| PlatformError::Unavailable(format!("no element {id}")))?
                .value = Some(value.clone());
        }
        state.performed.push(op);
        Ok(())
    }

    fn process(&mut self, pid: u32) -> Option<ProcessRef> {
        self.0.borrow().process.filter(|p| p.pid == pid)
    }
}

/// Records what would have been injected.
#[derive(Clone, Default)]
pub struct FakeInputInjector(pub Rc<RefCell<Vec<InputOp>>>);

impl InputInjector for FakeInputInjector {
    fn inject(&mut self, permit: Permit<InputOp>, stop: &mut dyn StopMonitor) -> Result<()> {
        if let Some(channel) = stop.poll() {
            return Err(PlatformError::Stopped(channel));
        }
        self.0.borrow_mut().push(permit.into_op());
        Ok(())
    }
}

pub struct StopState {
    pub armed: Vec<StopChannel>,
    pub fired: Option<StopChannel>,
}

#[derive(Clone)]
pub struct FakeStopMonitor(pub Rc<RefCell<StopState>>);

impl Default for FakeStopMonitor {
    fn default() -> Self {
        let armed = vec![StopChannel::StopFile];
        Self(Rc::new(RefCell::new(StopState { armed, fired: None })))
    }
}

impl StopMonitor for FakeStopMonitor {
    fn armed(&self) -> Vec<StopChannel> {
        self.0.borrow().armed.clone()
    }

    fn poll(&mut self) -> Option<StopChannel> {
        self.0.borrow().fired
    }
}

#[derive(Clone)]
pub struct FakeSttProvider(pub String);

impl SttProvider for FakeSttProvider {
    fn transcribe(&self, _: &Path) -> Result<String> {
        Ok(self.0.clone())
    }
}

/// Every fake, wired together.
pub fn platform() -> Platform {
    Platform {
        capture: Box::new(FakeScreenCapture::default()),
        accessibility: Box::new(FakeAccessibility::default()),
        input: Box::new(FakeInputInjector::default()),
        stop: Box::new(FakeStopMonitor::default()),
        stt: Box::new(FakeSttProvider("click save".into())),
        capabilities: PlatformCapabilities {
            os: "fake".into(),
            backend: "fake".into(),
            compositor: "fake".into(),
            displays: displays(),
            protocols: BTreeMap::new(),
            checks: Vec::new(),
        },
    }
}
