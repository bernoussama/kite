//! Reader and writer for Hex Annotate's `.hexannotation` v1 packages.
//!
//! A package is a directory whose `annotation.json` is
//! `{"formatVersion":1,"annotation":{…}}`. Kite types only the fields it uses and
//! round-trips every other one untouched.

use crate::coords::{DisplayRect, NormPt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

pub const FORMAT_VERSION: u32 = 1;
const MANIFEST: &str = "annotation.json";
const MAX_MANIFEST_BYTES: u64 = 64 << 20;
/// Hex stores stroke coordinates as integers in `0..=10_000`.
const STROKE_SCALE: f64 = 10_000.0;

#[derive(Debug, thiserror::Error)]
pub enum AnnotationError {
    #[error("annotation I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid annotation manifest: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported annotation format version {0}")]
    Version(u32),
    #[error("annotation manifest is larger than 64 MiB")]
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stroke {
    /// Start and end, in milliseconds on the capture clock.
    pub t0: u64,
    pub t1: u64,
    /// Size of the frame the stroke was drawn on.
    pub fw: u32,
    pub fh: u32,
    /// Flat `[x, y, dt_ms, …]` triples.
    pub pts: Vec<i32>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Stroke {
    pub fn points(&self) -> impl Iterator<Item = NormPt> + '_ {
        let unit = |v: i32| (f64::from(v) / STROKE_SCALE).clamp(0.0, 1.0);
        self.pts
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(move |p| NormPt::new(unit(p[0]), unit(p[1])).ok())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotation {
    pub id: String,
    pub created_at_ms: u64,
    pub duration_ms: u64,
    pub strokes: Vec<Stroke>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationBundle {
    pub format_version: u32,
    pub annotation: Annotation,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AnnotationBundle {
    /// A display capture carrying every field Hex's own v1 reader requires.
    pub fn new(
        id: impl Into<String>,
        created_at_ms: u64,
        duration_ms: u64,
        display: &DisplayRect,
        text: &str,
        strokes: Vec<Stroke>,
    ) -> Self {
        let segments = if text.is_empty() {
            json!([])
        } else {
            json!([{"t0": 0, "t1": duration_ms, "text": text}])
        };
        let r = display.rect;
        let extra = [
            ("version", json!(1)),
            (
                "target",
                json!({"mode": "display", "displayId": 0, "frame": {
                    "x": r.x, "y": r.y, "width": r.w, "height": r.h, "scale": display.scale,
                }}),
            ),
            (
                "transcript",
                json!({"source": "kite", "text": text, "segments": segments}),
            ),
            ("marks", json!([])),
            ("events", json!([])),
            ("keyframes", json!([])),
            ("contactSheet", json!("")),
        ];
        Self {
            format_version: FORMAT_VERSION,
            annotation: Annotation {
                id: id.into(),
                created_at_ms,
                duration_ms,
                strokes,
                extra: extra.map(|(k, v)| (k.to_owned(), v)).into_iter().collect(),
            },
            extra: Map::new(),
        }
    }

    /// The spoken or typed words, if any.
    pub fn transcript(&self) -> Option<&str> {
        self.annotation
            .extra
            .get("transcript")?
            .get("text")?
            .as_str()
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, AnnotationError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Header {
            format_version: u32,
        }
        // Version first: a future payload need not match today's shape.
        let version = serde_json::from_slice::<Header>(bytes)?.format_version;
        if version != FORMAT_VERSION {
            return Err(AnnotationError::Version(version));
        }
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Read `annotation.json` from a package directory.
    pub fn read(package: &Path) -> Result<Self, AnnotationError> {
        let mut bytes = Vec::new();
        fs::File::open(package.join(MANIFEST))?
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(AnnotationError::TooLarge);
        }
        Self::from_json(&bytes)
    }

    /// Publish `annotation.json` atomically, creating the package if needed.
    pub fn write(&self, package: &Path) -> Result<(), AnnotationError> {
        let bytes = serde_json::to_vec(self)?;
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        let mut file = fs::OpenOptions::new();
        file.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            dir.mode(0o700);
            file.mode(0o600);
        }
        dir.create(package)?;
        let staged = package.join(format!(".{MANIFEST}.{}", std::process::id()));
        let mut out = file.open(&staged)?;
        out.write_all(&bytes)?;
        out.sync_all()?;
        fs::rename(staged, package.join(MANIFEST))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::GlobalRect;

    /// Hex's own `marked-v1.json` shape plus additive fields at every level.
    const HEX_V1: &str = r#"{"formatVersion":1,"futureEnvelope":{"a":1},"annotation":{
        "version":1,"id":"chart-note","createdAtMs":1777000000123,"durationMs":3200,
        "target":{"mode":"window","app":"Example","displayId":1,"frame":{"x":0,"y":0,"width":400,"height":300,"scale":1}},
        "transcript":{"source":"hex","text":"Move this","segments":[{"t0":400,"t1":1050,"text":"Move this"}]},
        "strokes":[{"t0":600,"t1":790,"fw":400,"fh":300,"laser":true,"pts":[1000,2000,0,5000,2000,190]}],
        "marks":[{"id":"m1","boxNorm":[0.1,0.2,0.5,0.2]}],"events":[],"keyframes":[],
        "contactSheet":"contact-sheet.png","inkLayers":[1,2]}}"#;

    #[test]
    fn unknown_fields_survive_an_edit_and_a_disk_round_trip() {
        let mut bundle = AnnotationBundle::from_json(HEX_V1.as_bytes()).unwrap();
        assert_eq!(bundle.transcript(), Some("Move this"));
        let pts: Vec<_> = bundle.annotation.strokes[0].points().collect();
        assert_eq!((pts[1].x(), pts[1].y()), (0.5, 0.2));

        bundle.annotation.duration_ms = 4000;
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("note.hexannotation");
        bundle.write(&package).unwrap();

        let mut expected: Value = serde_json::from_str(HEX_V1).unwrap();
        expected["annotation"]["durationMs"] = 4000.into();
        let written = fs::read(package.join(MANIFEST)).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&written).unwrap(), expected);
        assert_eq!(AnnotationBundle::read(&package).unwrap(), bundle);
    }

    #[test]
    fn future_versions_are_refused() {
        let err = AnnotationBundle::from_json(br#"{"formatVersion":2,"annotation":[]}"#);
        assert!(matches!(err, Err(AnnotationError::Version(2))));
    }

    #[test]
    fn new_bundles_have_every_field_hex_requires() {
        let display = DisplayRect {
            name: "DP-1".into(),
            rect: GlobalRect::new(1920.0, -210.0, 1920.0, 1080.0),
            scale: 1.0,
            focused: true,
        };
        let value = serde_json::to_value(AnnotationBundle::new("k1", 1, 2, &display, "hi", vec![]))
            .unwrap();
        for key in [
            "version",
            "target",
            "transcript",
            "strokes",
            "marks",
            "events",
            "keyframes",
            "contactSheet",
        ] {
            assert!(value["annotation"].get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["annotation"]["target"]["frame"]["y"], -210.0);
    }
}
