//! Traits that answer every call with an explicit "not supported yet".

use kite_core::coords::DisplayRect;
use kite_core::os::*;
use kite_core::safety::Permit;
use kite_core::screen_graph::{AxTree, Frame, ProcessRef, WindowIdentity};

/// The name of the system that lacks a backend.
pub struct Unsupported(pub &'static str);

impl Unsupported {
    fn err<T>(&self, feature: &'static str) -> Result<T> {
        Err(PlatformError::Unsupported {
            os: self.0,
            feature,
        })
    }
}

impl ScreenCapture for Unsupported {
    fn displays(&mut self) -> Result<Vec<DisplayRect>> {
        self.err("display enumeration")
    }
    fn capture(&mut self, _: &DisplayRect) -> Result<Frame> {
        self.err("screen capture")
    }
    fn window(&mut self, _: WindowQuery) -> Result<Option<WindowIdentity>> {
        self.err("window lookup")
    }
}

impl Accessibility for Unsupported {
    fn snapshot(&mut self, _: &WindowIdentity) -> Result<AxTree> {
        self.err("accessibility")
    }
    fn perform(&mut self, _: Permit<AxOp>, _: ProcessRef) -> Result<()> {
        self.err("accessibility")
    }
    fn process(&mut self, _: u32) -> Option<ProcessRef> {
        None
    }
}

impl InputInjector for Unsupported {
    fn inject(&mut self, _: Permit<InputOp>, _: &mut dyn StopMonitor) -> Result<()> {
        self.err("input injection")
    }
}

/// Never armed, so the gate refuses Drive.
impl StopMonitor for Unsupported {
    fn armed(&self) -> Vec<StopChannel> {
        Vec::new()
    }
    fn poll(&mut self) -> Option<StopChannel> {
        None
    }
}

#[cfg(not(target_os = "linux"))]
pub fn platform(os: &'static str) -> Platform {
    let missing = |name: &str| Check {
        name: name.into(),
        status: Status::Missing,
        detail: format!("not supported on {os} yet"),
    };
    Platform {
        capture: Box::new(Unsupported(os)),
        accessibility: Box::new(Unsupported(os)),
        input: Box::new(Unsupported(os)),
        stop: Box::new(Unsupported(os)),
        stt: Box::new(crate::stt::HexStt),
        capabilities: PlatformCapabilities {
            os: os.into(),
            backend: "none".into(),
            compositor: "none".into(),
            displays: Vec::new(),
            protocols: Default::default(),
            checks: ["capture", "accessibility", "input", "stop"]
                .map(missing)
                .into_iter()
                .chain([crate::stt::check()])
                .collect(),
        },
    }
}
