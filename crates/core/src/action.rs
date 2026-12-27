//! What a model may ask for. These are requests: nothing here can run until
//! [`crate::safety::SafetyGate`] turns it into a permit.

use crate::coords::{GlobalPt, NormPt};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// Plan and log only.
    DryRun,
    /// Draw on screen, never touch input.
    Guide,
    /// Accessibility actions on one bound app, never the pointer or keyboard.
    Background,
    /// Live pointer and keyboard control behind an armed kill switch.
    Drive,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// An accessibility node from the snapshot, such as `a12`.
    AxId(String),
    /// A point on the captured display.
    Norm(NormPt),
    Global(GlobalPt),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Super,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "draw", rename_all = "snake_case")]
pub enum OverlayCmd {
    Highlight { target: Target },
    Arrow { from: Target, to: Target },
    Label { at: Target, text: String },
    Callout { at: Target, text: String },
    Clear,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentAction {
    AxInvoke {
        id: String,
        /// One of the node's advertised actions; its default action when absent.
        #[serde(default)]
        action: Option<String>,
    },
    AxSetValue {
        id: String,
        value: String,
    },
    Click {
        target: Target,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
    },
    Drag {
        from: Target,
        to: Target,
    },
    /// Wheel notches; positive `dy` scrolls down, positive `dx` scrolls right.
    Scroll {
        target: Target,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    TypeText {
        text: String,
    },
    KeyChord {
        #[serde(default)]
        mods: Vec<Modifier>,
        /// A single character or an XKB key name such as `Return`.
        key: String,
    },
    /// Focus another open window, named by the id the observation lists it under.
    SwitchWindow {
        window: String,
    },
    /// A desktop command from the list in [`crate::desktop`], as a program and its words.
    Run {
        command: Vec<String>,
    },
    GuideDraw {
        commands: Vec<OverlayCmd>,
    },
    Wait {
        ms: u64,
    },
    Done {
        summary: String,
    },
}

fn one() -> u8 {
    1
}
