//! What a model may ask for. These are requests: nothing here can run until
//! [`crate::safety::SafetyGate`] turns it into a permit.
//!
//! Action JSON schemas, variant lists, and unit bounds are all generated from
//! the Rust types here so prompts and validation cannot drift apart.

use crate::coords::{GlobalPt, NormPt};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ActionRangeError(pub String);

/// Number of clicks to perform (`1..=3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ClickCount(u8);

impl ClickCount {
    pub const MIN: u8 = 1;
    pub const MAX: u8 = 3;
    pub const ONE: Self = Self(1);
    pub const TWO: Self = Self(2);

    pub fn new(n: u8) -> Result<Self, ActionRangeError> {
        (Self::MIN..=Self::MAX)
            .contains(&n)
            .then_some(Self(n))
            .ok_or_else(|| {
                ActionRangeError(format!(
                    "click count {n} is outside {}..={}",
                    Self::MIN,
                    Self::MAX
                ))
            })
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl Default for ClickCount {
    fn default() -> Self {
        Self::ONE
    }
}

impl From<ClickCount> for u8 {
    fn from(c: ClickCount) -> Self {
        c.0
    }
}

impl TryFrom<u8> for ClickCount {
    type Error = ActionRangeError;
    fn try_from(n: u8) -> Result<Self, Self::Error> {
        Self::new(n)
    }
}

impl JsonSchema for ClickCount {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ClickCount")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "minimum": Self::MIN,
            "maximum": Self::MAX,
            "default": Self::ONE.get(),
            "description": "Number of clicks (1 single, 2 double, 3 triple)."
        })
    }
}

/// Mouse-wheel notches to scroll (`-25..=25`). Notches are discrete wheel steps, NOT pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "i32", into = "i32")]
pub struct ScrollNotches(i32);

impl ScrollNotches {
    pub const MIN: i32 = -25;
    pub const MAX: i32 = 25;
    pub const ZERO: Self = Self(0);

    pub fn new(n: i32) -> Result<Self, ActionRangeError> {
        (Self::MIN..=Self::MAX)
            .contains(&n)
            .then_some(Self(n))
            .ok_or_else(|| {
                ActionRangeError(format!(
                    "scroll delta {n} is outside {}..={} wheel notches",
                    Self::MIN,
                    Self::MAX
                ))
            })
    }

    pub fn get(self) -> i32 {
        self.0
    }
}

impl Default for ScrollNotches {
    fn default() -> Self {
        Self::ZERO
    }
}

impl From<ScrollNotches> for i32 {
    fn from(s: ScrollNotches) -> Self {
        s.0
    }
}

impl TryFrom<i32> for ScrollNotches {
    type Error = ActionRangeError;
    fn try_from(n: i32) -> Result<Self, Self::Error> {
        Self::new(n)
    }
}

impl JsonSchema for ScrollNotches {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ScrollNotches")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "minimum": Self::MIN,
            "maximum": Self::MAX,
            "default": Self::ZERO.get(),
            "description": "Mouse-wheel notches (NOT pixels); positive dy scrolls down, positive dx scrolls right."
        })
    }
}

/// Duration to pause in milliseconds (`0..=30000`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct WaitMs(u64);

impl WaitMs {
    pub const MAX: u64 = 30_000;

    pub fn new(ms: u64) -> Result<Self, ActionRangeError> {
        (ms <= Self::MAX).then_some(Self(ms)).ok_or_else(|| {
            ActionRangeError(format!(
                "wait duration {ms} ms exceeds maximum {} ms",
                Self::MAX
            ))
        })
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn as_duration(self) -> Duration {
        Duration::from_millis(self.0)
    }
}

impl From<WaitMs> for u64 {
    fn from(w: WaitMs) -> Self {
        w.0
    }
}

impl TryFrom<u64> for WaitMs {
    type Error = ActionRangeError;
    fn try_from(ms: u64) -> Result<Self, Self::Error> {
        Self::new(ms)
    }
}

impl JsonSchema for WaitMs {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("WaitMs")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "minimum": 0,
            "maximum": Self::MAX,
            "description": "Milliseconds to wait (0..=30000)."
        })
    }
}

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// An accessibility node id from the summary, such as `a12`.
    AxId(String),
    /// A normalised point on the captured display (`0.0..=1.0`).
    Norm(NormPt),
    /// A point in global logical pixels.
    Global(GlobalPt),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Super,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "draw", rename_all = "snake_case")]
pub enum OverlayCmd {
    /// Draw an outline around `target`.
    Highlight { target: Target },
    /// Draw an arrow from `from` to `to`.
    Arrow { from: Target, to: Target },
    /// Place a short text label at `at`.
    Label { at: Target, text: String },
    /// Place a callout bubble at `at`.
    Callout { at: Target, text: String },
    /// Clear all overlay marks.
    Clear,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentAction {
    /// Set the text value of an editable accessibility node by id.
    AxSetValue {
        /// Accessibility node id from the summary, such as `a12`.
        id: String,
        /// Replacement text value.
        value: String,
    },
    /// Click a control or point. In Background mode, only left single-clicks on `ax_id` are
    /// allowed and execute through accessibility without moving the pointer.
    Click {
        /// Where to click; prefer `ax_id` over coordinates.
        target: Target,
        /// Mouse button (`left`, `right`, `middle`).
        #[serde(default)]
        button: MouseButton,
        /// Number of clicks (`1..=3`).
        #[serde(default)]
        count: ClickCount,
    },
    /// Press and drag from `from` to `to`.
    Drag {
        /// Starting target.
        from: Target,
        /// Ending target.
        to: Target,
    },
    /// Scroll at `target` in mouse-wheel notches (`-25..=25`, NOT pixels).
    /// Positive `dy` scrolls down; positive `dx` scrolls right.
    Scroll {
        /// Target to scroll at.
        target: Target,
        /// Horizontal wheel notches (`-25..=25`, NOT pixels).
        #[serde(default)]
        dx: ScrollNotches,
        /// Vertical wheel notches (`-25..=25`, NOT pixels).
        #[serde(default)]
        dy: ScrollNotches,
    },
    /// Type text into the currently focused control.
    TypeText {
        /// Text to type.
        text: String,
    },
    /// Press a key or modifier chord on the focused control.
    KeyChord {
        /// Modifier keys held during `key`.
        #[serde(default)]
        mods: Vec<Modifier>,
        /// A single character or an XKB key name such as `Return`.
        key: String,
    },
    /// Draw guidance overlays without touching desktop input.
    GuideDraw {
        /// Ordered overlay drawing commands.
        commands: Vec<OverlayCmd>,
    },
    /// Wait for `ms` milliseconds (`0..=30000`).
    Wait {
        /// Milliseconds to wait (`0..=30000`).
        ms: WaitMs,
    },
    /// Finish the task once an observation confirms it is fulfilled.
    Done {
        /// Brief summary of the completed outcome for the user.
        summary: String,
    },
}

/// Top-level payload accepted from the `emit_actions` tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActionBatch {
    /// Ordered actions for this turn. Finish the task with a `done` action.
    #[schemars(length(min = 1))]
    pub actions: Vec<AgentAction>,
}

fn close_objects(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("properties") && !map.contains_key("additionalProperties") {
                map.insert("additionalProperties".into(), Value::Bool(false));
            }
            for child in map.values_mut() {
                close_objects(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                close_objects(item);
            }
        }
        _ => {}
    }
}

fn variant_type(variant: &Value) -> Option<&str> {
    let ty = variant.get("properties")?.get("type")?;
    ty.get("const")
        .and_then(Value::as_str)
        .or_else(|| ty.get("enum")?.as_array()?.first()?.as_str())
}

fn variants_mut(schema: &mut Value) -> Option<&mut Vec<Value>> {
    let items = schema
        .get_mut("properties")?
        .get_mut("actions")?
        .get_mut("items")?;
    if items.get("oneOf").is_some() {
        items.get_mut("oneOf")?.as_array_mut()
    } else {
        items.get_mut("anyOf")?.as_array_mut()
    }
}

fn variants(schema: &Value) -> Option<&[Value]> {
    let items = schema.get("properties")?.get("actions")?.get("items")?;
    items
        .get("oneOf")
        .or_else(|| items.get("anyOf"))?
        .as_array()
        .map(Vec::as_slice)
}

fn allowed_actions(mode: RunMode) -> Option<&'static [&'static str]> {
    match mode {
        RunMode::Guide => Some(&["guide_draw", "wait", "done"]),
        RunMode::Background => Some(&["click", "ax_set_value", "wait", "done"]),
        RunMode::Drive | RunMode::DryRun => None,
    }
}

/// Full JSON Schema (Draft-07 shape, no `$schema`/`$defs`/`$ref`) for [`ActionBatch`].
pub fn action_schema() -> Value {
    let settings = SchemaSettings::draft07().with(|s| {
        s.meta_schema = None;
        s.inline_subschemas = true;
    });
    let schema = settings
        .into_generator()
        .into_root_schema_for::<ActionBatch>();
    let mut value = serde_json::to_value(schema).expect("generated schema is valid JSON");
    close_objects(&mut value);
    if let Value::Object(map) = &mut value {
        for key in ["definitions", "$defs"] {
            if map
                .get(key)
                .and_then(Value::as_object)
                .is_some_and(serde_json::Map::is_empty)
            {
                map.remove(key);
            }
        }
    }
    value
}

/// JSON Schema filtered to only the action variants allowed in `mode`.
pub fn action_schema_for(mode: RunMode) -> Value {
    let mut value = action_schema();
    if let (Some(allowed), Some(list)) = (allowed_actions(mode), variants_mut(&mut value)) {
        list.retain(|v| variant_type(v).is_some_and(|name| allowed.contains(&name)));
    }
    value
}

/// Action `"type"` names allowed in `mode`, extracted from [`action_schema_for`].
pub fn action_names(mode: RunMode) -> Vec<String> {
    let schema = action_schema_for(mode);
    variants(&schema)
        .unwrap_or(&[])
        .iter()
        .filter_map(variant_type)
        .map(str::to_owned)
        .collect()
}

/// Human-readable summary of bounded units, generated from the constant bounds.
pub fn action_units_note() -> String {
    format!(
        "Units: scroll dx/dy are mouse-wheel notches ({}..={}, NOT pixels; positive dy scrolls down, positive dx scrolls right); click count is {}..={}; wait ms is 0..={}.",
        ScrollNotches::MIN,
        ScrollNotches::MAX,
        ClickCount::MIN,
        ClickCount::MAX,
        WaitMs::MAX
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_key(value: &Value, key: &str) -> bool {
        match value {
            Value::Object(map) => {
                map.contains_key(key) || map.values().any(|v| contains_key(v, key))
            }
            Value::Array(items) => items.iter().any(|v| contains_key(v, key)),
            _ => false,
        }
    }

    #[test]
    fn generated_schema_is_inline_bounded_and_mode_filtered() {
        let full = action_schema();
        assert!(!contains_key(&full, "$schema"), "{full}");
        assert!(!contains_key(&full, "$defs"), "{full}");
        assert!(!contains_key(&full, "definitions"), "{full}");
        assert!(!contains_key(&full, "$ref"), "{full}");

        let all = action_names(RunMode::Drive);
        assert_eq!(all.len(), 9, "{all:?}");
        assert!(!all.iter().any(|n| n == "ax_invoke"), "{all:?}");
        assert_eq!(action_names(RunMode::DryRun), all);
        assert_eq!(
            action_names(RunMode::Guide),
            vec!["guide_draw", "wait", "done"]
        );
        assert_eq!(
            action_names(RunMode::Background),
            vec!["ax_set_value", "click", "wait", "done"]
        );

        let scroll = variants(&full)
            .unwrap()
            .iter()
            .find(|v| variant_type(v) == Some("scroll"))
            .expect("scroll variant");
        let dy = &scroll["properties"]["dy"];
        assert_eq!(dy["minimum"], ScrollNotches::MIN);
        assert_eq!(dy["maximum"], ScrollNotches::MAX);
        assert!(
            dy["description"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("wheel notches")
        );

        let units = action_units_note();
        assert!(units.contains("-25..=25") && units.contains("wheel notches"));
        assert!(units.contains("1..=3") && units.contains("0..=30000"));

        // Every serialized AgentAction variant must appear in the generated schema.
        let samples = [
            AgentAction::AxSetValue {
                id: "a1".into(),
                value: "v".into(),
            },
            AgentAction::Click {
                target: Target::AxId("a1".into()),
                button: MouseButton::Left,
                count: ClickCount::ONE,
            },
            AgentAction::Drag {
                from: Target::AxId("a1".into()),
                to: Target::AxId("a2".into()),
            },
            AgentAction::Scroll {
                target: Target::AxId("a1".into()),
                dx: ScrollNotches::ZERO,
                dy: ScrollNotches::new(3).unwrap(),
            },
            AgentAction::TypeText { text: "hi".into() },
            AgentAction::KeyChord {
                mods: vec![Modifier::Ctrl],
                key: "c".into(),
            },
            AgentAction::GuideDraw {
                commands: vec![OverlayCmd::Clear],
            },
            AgentAction::Wait {
                ms: WaitMs::new(10).unwrap(),
            },
            AgentAction::Done {
                summary: "ok".into(),
            },
        ];
        for sample in samples {
            let ty = serde_json::to_value(sample).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(all.contains(&ty), "missing {ty} in {all:?}");
        }
    }

    #[test]
    fn bounded_units_reject_out_of_range_json() {
        assert!(
            serde_json::from_str::<AgentAction>(
                r#"{"type":"scroll","target":{"ax_id":"a1"},"dy":600}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<AgentAction>(
                r#"{"type":"click","target":{"ax_id":"a1"},"count":0}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<AgentAction>(
                r#"{"type":"click","target":{"ax_id":"a1"},"count":4}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<AgentAction>(r#"{"type":"wait","ms":30001}"#).is_err());
    }
}
