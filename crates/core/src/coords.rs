//! Desktop coordinates. Global space is signed: a monitor placed left of or above
//! the primary one has a negative origin.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// A point in global logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GlobalPt {
    /// Horizontal position in global logical pixels.
    pub x: f64,
    /// Vertical position in global logical pixels.
    pub y: f64,
}

/// A rectangle in global logical pixels, half-open on its right and bottom edges.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl GlobalRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, p: GlobalPt) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.w && p.y < self.y + self.h
    }

    pub fn center(&self) -> GlobalPt {
        GlobalPt {
            x: self.x + self.w / 2.0,
            y: self.y + self.h / 2.0,
        }
    }

    pub fn area(&self) -> f64 {
        self.w * self.h
    }

    /// Positive-area intersection of two rectangles, or `None` if they do not overlap.
    pub fn intersect(&self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        (x1 > x0 && y1 > y0).then_some(Self::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// One monitor: its compositor name, logical rectangle and pixel scale.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayRect {
    pub name: String,
    pub rect: GlobalRect,
    pub scale: f64,
    pub focused: bool,
}

/// A point normalised to one display. Both axes are always within `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawPt", into = "RawPt")]
pub struct NormPt {
    x: f64,
    y: f64,
}

#[derive(Serialize, Deserialize)]
struct RawPt {
    x: f64,
    y: f64,
}

#[derive(Debug, thiserror::Error)]
#[error("normalised point ({x}, {y}) is outside 0.0..=1.0")]
pub struct NormRangeError {
    x: f64,
    y: f64,
}

impl NormPt {
    pub fn new(x: f64, y: f64) -> Result<Self, NormRangeError> {
        let unit = 0.0..=1.0;
        if unit.contains(&x) && unit.contains(&y) {
            Ok(Self { x, y })
        } else {
            Err(NormRangeError { x, y })
        }
    }

    pub fn x(self) -> f64 {
        self.x
    }

    pub fn y(self) -> f64 {
        self.y
    }
}

impl TryFrom<RawPt> for NormPt {
    type Error = NormRangeError;
    fn try_from(p: RawPt) -> Result<Self, Self::Error> {
        Self::new(p.x, p.y)
    }
}

impl From<NormPt> for RawPt {
    fn from(p: NormPt) -> Self {
        Self { x: p.x, y: p.y }
    }
}

impl JsonSchema for NormPt {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("NormPt")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "description": "Normalised point on the captured display; both axes are within 0.0..=1.0.",
            "properties": {
                "x": {
                    "type": "number",
                    "minimum": 0.0,
                    "maximum": 1.0,
                    "description": "Horizontal fraction across the captured display (0.0 left, 1.0 right)."
                },
                "y": {
                    "type": "number",
                    "minimum": 0.0,
                    "maximum": 1.0,
                    "description": "Vertical fraction down the captured display (0.0 top, 1.0 bottom)."
                }
            },
            "required": ["x", "y"],
            "additionalProperties": false
        })
    }
}

/// Map a normalised point into global space. `1.0` lands on the display's last
/// logical pixel, never on the neighbouring monitor.
pub fn norm_to_global(p: NormPt, display: &GlobalRect) -> GlobalPt {
    let axis = |n: f64, origin: f64, len: f64| origin + (n * len).min((len - 1.0).max(0.0));
    GlobalPt {
        x: axis(p.x, display.x, display.w),
        y: axis(p.y, display.y, display.h),
    }
}

/// Map a global point into a display's normalised space, or `None` if it is off that display.
pub fn global_to_norm(p: GlobalPt, display: &GlobalRect) -> Option<NormPt> {
    if !display.contains(p) {
        return None;
    }
    NormPt::new((p.x - display.x) / display.w, (p.y - display.y) / display.h).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DP1: GlobalRect = GlobalRect {
        x: 1920.0,
        y: -210.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn negative_origin_round_trips() {
        let p = norm_to_global(NormPt::new(0.25, 0.1).unwrap(), &DP1);
        assert_eq!(
            p,
            GlobalPt {
                x: 2400.0,
                y: -102.0
            }
        );
        let back = global_to_norm(p, &DP1).unwrap();
        assert!((back.x() - 0.25).abs() < 1e-12 && (back.y() - 0.1).abs() < 1e-12);

        let left = GlobalRect::new(-2560.0, -1440.0, 2560.0, 1440.0);
        let origin = norm_to_global(NormPt::new(0.0, 0.0).unwrap(), &left);
        assert_eq!(
            origin,
            GlobalPt {
                x: -2560.0,
                y: -1440.0
            }
        );
    }

    #[test]
    fn far_edge_stays_on_its_own_display() {
        let left = GlobalRect::new(0.0, 0.0, 1920.0, 1080.0);
        let p = norm_to_global(NormPt::new(1.0, 1.0).unwrap(), &left);
        assert_eq!(
            p,
            GlobalPt {
                x: 1919.0,
                y: 1079.0
            }
        );
        assert!(!DP1.contains(p));
        assert!(global_to_norm(GlobalPt { x: 1920.0, y: 0.0 }, &left).is_none());
    }

    #[test]
    fn out_of_range_points_are_unrepresentable() {
        assert!(NormPt::new(f64::NAN, 0.5).is_err());
        assert!(serde_json::from_str::<NormPt>(r#"{"x":1.2,"y":0.5}"#).is_err());
        assert!(serde_json::from_str::<NormPt>(r#"{"x":1.0,"y":0.5}"#).is_ok());
    }
}
