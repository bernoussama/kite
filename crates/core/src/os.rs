//! The seams between Kite and an operating system. Backends live in `kite-platform`;
//! deterministic in-memory ones live in [`crate::fakes`].

use crate::action::{Modifier, MouseButton};
use crate::coords::{DisplayRect, GlobalPt};
use crate::desktop::DesktopOp;
use crate::safety::Permit;
use crate::screen_graph::{AxTree, Frame, ProcessRef, WindowIdentity};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("{feature} is not supported on {os} yet")]
    Unsupported {
        os: &'static str,
        feature: &'static str,
    },
    #[error("{0}")]
    Unavailable(String),
    #[error("{0} timed out")]
    Timeout(String),
    #[error("stopped by {0}")]
    Stopped(StopChannel),
    #[error("refused: {0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = PlatformError> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowQuery {
    Focused,
    /// The frontmost window of one process, focused or not.
    Of(ProcessRef),
}

pub trait ScreenCapture {
    fn displays(&mut self) -> Result<Vec<DisplayRect>>;
    fn capture(&mut self, display: &DisplayRect) -> Result<Frame>;
    fn window(&mut self, query: WindowQuery) -> Result<Option<WindowIdentity>>;
    /// Whether another window is on top of this one at a point, as far as can be told.
    fn covered(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<bool>;
    /// Put keyboard focus back on `window` if it is still shown on screen and unobstructed,
    /// so moving the mouse to answer a question does not cancel an approved action under
    /// focus-follows-mouse. Never switches workspaces or raises over another window.
    fn focus(&mut self, _window: &WindowIdentity) -> Result<()> {
        Ok(())
    }
    /// Whether `window` is the terminal Kite was started from. Keys sent there reach Kite
    /// itself, and Ctrl+C ends it.
    fn runs_kite(&mut self, _window: &WindowIdentity) -> bool {
        false
    }
    /// The open windows, most recently used first. Empty where Kite cannot list them.
    fn windows(&mut self) -> Result<Vec<WindowIdentity>> {
        Ok(Vec::new())
    }
    /// Bring an approved window to the front and focus it.
    fn switch_to(&mut self, _permit: Permit<WindowOp>) -> Result<()> {
        Err(PlatformError::Unavailable(
            "switching windows is not supported here".into(),
        ))
    }
    /// Run an approved desktop command and say what came of it. A command that fails is
    /// part of that report; an error ends the run.
    fn run(&mut self, _permit: Permit<DesktopOp>, _stop: &mut dyn StopMonitor) -> Result<String> {
        Ok("it failed: desktop commands are not supported here".into())
    }
}

/// An approved change of the focused window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowOp(pub WindowIdentity);

/// An approved accessibility write.
#[derive(Clone, Debug, PartialEq)]
pub enum AxOp {
    Invoke { id: String, action: String },
    SetValue { id: String, value: String },
}

pub trait Accessibility {
    /// Walk one window's tree. Implementations must bound the walk, never read a
    /// password field's text, and keep ids stable for the same element.
    fn snapshot(&mut self, window: &WindowIdentity) -> Result<AxTree>;
    /// Ask the app itself what is on top at a point of its window: that element, then
    /// each one around it up to the window. Ids are those of the latest snapshot where it
    /// has them. Reads nothing [`Self::snapshot`] would not.
    fn hit(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<AxTree>;
    fn perform(&mut self, permit: Permit<AxOp>, process: ProcessRef) -> Result<()>;
    /// The process currently holding `pid`, if any.
    fn process(&mut self, pid: u32) -> Option<ProcessRef>;
}

/// Approved pointer or keyboard input, with every target already resolved.
#[derive(Clone, Debug, PartialEq)]
pub enum InputOp {
    Click {
        at: GlobalPt,
        button: MouseButton,
        count: u8,
    },
    Drag {
        from: GlobalPt,
        to: GlobalPt,
    },
    Scroll {
        at: GlobalPt,
        dx: i32,
        dy: i32,
    },
    TypeText(String),
    KeyChord {
        mods: Vec<Modifier>,
        key: String,
    },
}

pub trait InputInjector {
    /// Inject one operation. Long operations must poll `stop` and, when it fires,
    /// release everything they hold and return [`PlatformError::Stopped`].
    fn inject(&mut self, permit: Permit<InputOp>, stop: &mut dyn StopMonitor) -> Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopChannel {
    StopFile,
    Signal,
    PhysicalInput,
    /// Kite's own Stop and Cancel controls.
    User,
}

impl std::fmt::Display for StopChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::StopFile => "stop file",
            Self::Signal => "SIGUSR1",
            Self::PhysicalInput => "physical input",
            Self::User => "you",
        })
    }
}

pub trait StopMonitor {
    /// Channels that would actually fire right now.
    fn armed(&self) -> Vec<StopChannel>;
    /// The channel that fired. Latched: once stopped, always stopped.
    fn poll(&mut self) -> Option<StopChannel>;
    /// Whether anything the user presses or moves stops the run right now.
    fn any_input_stops(&self) -> bool {
        false
    }
    /// The user has a question to answer, so using the mouse and keyboard is no takeover
    /// until [`Self::end_question`]. Everything else still stops.
    fn begin_question(&mut self) {}
    /// The question is over. True once any input stops the run again: the hand that answered
    /// may still be on the mouse, so this is asked until it is.
    fn end_question(&mut self) -> bool {
        true
    }
}

pub trait SttProvider {
    fn transcribe(&self, audio: &Path) -> Result<String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Works, with something lost.
    Degraded,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
}

/// What this machine can do, as probed at startup.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlatformCapabilities {
    pub os: String,
    pub backend: String,
    pub compositor: String,
    pub displays: Vec<DisplayRect>,
    /// Display-server protocols Kite can use, with the advertised version.
    pub protocols: BTreeMap<String, Option<u32>>,
    pub checks: Vec<Check>,
}

pub struct Platform {
    pub capture: Box<dyn ScreenCapture>,
    pub accessibility: Box<dyn Accessibility>,
    pub input: Box<dyn InputInjector>,
    pub stop: Box<dyn StopMonitor>,
    pub stt: Box<dyn SttProvider>,
    pub capabilities: PlatformCapabilities,
}
