//! ScreenGraph: what the model saw, and whether it is still true.

use crate::coords::{DisplayRect, GlobalPt, GlobalRect};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const TILE: u32 = 32;
pub const REDACTED: &str = "[redacted]";

/// One display's pixels, tightly packed RGB8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Frame {
    /// `None` when empty or when the buffer does not match the dimensions.
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Option<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(3)?;
        (expected > 0 && rgb.len() == expected).then_some(Self { width, height, rgb })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }

    /// Paint a rectangle one colour, clipped to the frame.
    pub fn fill(&mut self, r: PixelRect, color: [u8; 3]) {
        let (x0, x1) = (r.x.min(self.width), r.x.saturating_add(r.w).min(self.width));
        for y in r.y.min(self.height)..r.y.saturating_add(r.h).min(self.height) {
            let row = y as usize * self.width as usize;
            let span = (row + x0 as usize) * 3..(row + x1 as usize) * 3;
            for px in self.rgb[span].as_chunks_mut::<3>().0 {
                *px = color;
            }
        }
    }

    /// The pixels a global rectangle covers, rounded outwards and clipped to this display.
    fn pixels(&self, r: &GlobalRect, display: &GlobalRect) -> PixelRect {
        let span = |lo: f64, len: f64, origin: f64, size: f64, px: u32| {
            let scale = f64::from(px) / size;
            let clip = |v: f64| v.clamp(0.0, f64::from(px)) as u32;
            let start = clip(((lo - origin) * scale).floor());
            let end = clip(((lo + len - origin) * scale).ceil());
            (start, end.saturating_sub(start))
        };
        let (x, w) = span(r.x, r.w, display.x, display.w, self.width);
        let (y, h) = span(r.y, r.h, display.y, display.h, self.height);
        PixelRect { x, y, w, h }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tile {
    hash: blake3::Hash,
    /// Grid revision at which this tile last changed.
    revision: u64,
}

/// Per-tile hashes of one display, updated frame by frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TileGrid {
    width: u32,
    height: u32,
    revision: u64,
    tiles: Vec<Tile>,
}

impl TileGrid {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Hash `frame` and return the box around every changed tile, or `None` if nothing
    /// changed. A resolution change dirties everything.
    pub fn update(&mut self, frame: &Frame) -> Option<PixelRect> {
        let resized = (self.width, self.height) != (frame.width, frame.height);
        let next = self.revision + 1;
        let cols = frame.width.div_ceil(TILE);
        let rows = frame.height.div_ceil(TILE);
        let mut dirty: Option<(u32, u32, u32, u32)> = None;
        let mut tiles = Vec::with_capacity((cols * rows) as usize);
        for row in 0..rows {
            for col in 0..cols {
                let hash = hash_tile(frame, col, row);
                let old = self
                    .tiles
                    .get(tiles.len())
                    .filter(|t| !resized && t.hash == hash);
                tiles.push(old.copied().unwrap_or_else(|| {
                    let (x0, y0, x1, y1) = dirty.unwrap_or((col, row, col, row));
                    dirty = Some((x0.min(col), y0.min(row), x1.max(col), y1.max(row)));
                    Tile {
                        hash,
                        revision: next,
                    }
                }));
            }
        }
        let (x0, y0, x1, y1) = dirty?;
        *self = Self {
            width: frame.width,
            height: frame.height,
            revision: next,
            tiles,
        };
        let (x, y) = (x0 * TILE, y0 * TILE);
        Some(PixelRect {
            x,
            y,
            w: ((x1 + 1) * TILE).min(frame.width) - x,
            h: ((y1 + 1) * TILE).min(frame.height) - y,
        })
    }

    fn index_at(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height)
            .then(|| (y / TILE * self.width.div_ceil(TILE) + x / TILE) as usize)
    }
}

fn hash_tile(frame: &Frame, col: u32, row: u32) -> blake3::Hash {
    let (x0, y0) = (col * TILE, row * TILE);
    let x1 = (x0 + TILE).min(frame.width);
    let mut hasher = blake3::Hasher::new();
    for y in y0..(y0 + TILE).min(frame.height) {
        let start = (y as usize * frame.width as usize + x0 as usize) * 3;
        hasher.update(&frame.rgb[start..start + (x1 - x0) as usize * 3]);
    }
    hasher.finalize()
}

/// A process that cannot be confused with a later one reusing its pid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessRef {
    pub pid: u32,
    /// OS-specific start time; only ever compared for equality.
    pub start_time: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowIdentity {
    pub process: ProcessRef,
    /// The compositor's window handle; empty when it exposes none.
    pub address: String,
    pub title: String,
    pub class: String,
    pub bounds: GlobalRect,
}

impl WindowIdentity {
    /// Same process and same handle. Titles change constantly (spinners, unread
    /// counts), so they only decide when there is no handle.
    pub fn is_same(&self, other: &Self) -> bool {
        self.process == other.process
            && if self.address.is_empty() || other.address.is_empty() {
                self.title == other.title
            } else {
                self.address == other.address
            }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AxNode {
    /// `a`-prefixed, stable for the same element across snapshots.
    pub id: String,
    pub parent: Option<String>,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub bounds: Option<GlobalRect>,
    pub actions: Vec<String>,
    pub focused: bool,
    pub editable: bool,
    /// Set by a backend that knows this holds a secret, or by [`AxTree::new`].
    pub sensitive: bool,
}

/// An accessibility tree that has been redacted. There is no way to build one with a
/// readable password in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AxTree {
    nodes: Vec<AxNode>,
    /// The walk hit its time or size limit, so nodes may be missing.
    truncated: bool,
}

impl AxTree {
    pub fn new(mut nodes: Vec<AxNode>, truncated: bool) -> Self {
        let index: HashMap<String, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.clone(), i))
            .collect();
        let secret: Vec<bool> = nodes.iter().map(is_secret).collect();
        for i in 0..nodes.len() {
            // Bounded by the node count, so a cyclic tree still terminates.
            let mut at = Some(i);
            for _ in 0..nodes.len() {
                let Some(n) = at else { break };
                if secret[n] {
                    redact(&mut nodes[i]);
                    break;
                }
                at = nodes[n].parent.as_ref().and_then(|p| index.get(p).copied());
            }
        }
        Self { nodes, truncated }
    }

    pub fn nodes(&self) -> &[AxNode] {
        &self.nodes
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn get(&self, id: &str) -> Option<&AxNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn focused(&self) -> Option<&AxNode> {
        // Containers often report focus too; the deepest one comes last.
        self.nodes.iter().rfind(|n| n.focused)
    }

    /// The smallest node covering a point.
    pub fn at(&self, p: GlobalPt) -> Option<&AxNode> {
        self.nodes
            .iter()
            .filter_map(|n| n.bounds.filter(|b| b.contains(p)).map(|b| (n, b.area())))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }

    pub fn children<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a AxNode> {
        self.nodes
            .iter()
            .filter(move |n| n.parent.as_deref() == Some(id))
    }
}

fn is_secret(n: &AxNode) -> bool {
    const LABELS: [&str; 9] = [
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "secret",
        "cvv",
        "cvc",
        "api key",
        "one-time code",
    ];
    let role = n.role.to_lowercase();
    if n.sensitive || role.contains("password") {
        return true;
    }
    // A label only marks a field secret if it can hold text: "Show password" is a button.
    let holds_text = n.editable || ["entry", "text", "textbox"].contains(&role.as_str());
    let name = n.name.to_lowercase();
    holds_text && LABELS.iter().any(|l| name.contains(l))
}

fn black_out_secrets(frame: &mut Frame, tree: &AxTree, display: &DisplayRect) {
    for node in tree.nodes().iter().filter(|n| n.sensitive) {
        if let Some(bounds) = node.bounds {
            let area = frame.pixels(&bounds, &display.rect);
            frame.fill(area, [0; 3]);
        }
    }
}

fn redact(n: &mut AxNode) {
    n.sensitive = true;
    n.name = REDACTED.into();
    n.value = n.value.is_some().then(|| REDACTED.into());
}

/// One observation of the captured display and its focused window.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenSnapshot {
    pub displays: Vec<DisplayRect>,
    /// The display `frame` and `tiles` describe.
    pub display: DisplayRect,
    pub window: Option<WindowIdentity>,
    pub tree: AxTree,
    frame: Frame,
    tiles: TileGrid,
    dirty: Option<PixelRect>,
    /// Which tiles changed again right after `frame`, with nobody acting. Empty if unknown.
    moving: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Stale {
    #[error("no focused window to verify against")]
    NoWindow,
    #[error("the focused window changed")]
    Window,
    #[error("the captured display changed")]
    Display,
    #[error("target is not on the captured display")]
    OffDisplay,
    #[error("the pixels under the target changed")]
    Tile,
    #[error("element {0} is gone or changed")]
    Node(String),
    #[error("keyboard focus moved")]
    Focus,
    #[error("the target is no longer what the user was asked about")]
    Landing,
}

impl ScreenSnapshot {
    /// Black out secret fields, then hash. `tiles` must be the grid carried over from
    /// this display's previous observation.
    pub fn new(
        displays: Vec<DisplayRect>,
        display: DisplayRect,
        window: Option<WindowIdentity>,
        tree: AxTree,
        mut frame: Frame,
        tiles: &mut TileGrid,
    ) -> Self {
        black_out_secrets(&mut frame, &tree, &display);
        let dirty = tiles.update(&frame);
        Self {
            displays,
            display,
            window,
            tree,
            frame,
            tiles: tiles.clone(),
            dirty,
            moving: Vec::new(),
        }
    }

    /// Compare with a frame captured right after this one.
    pub fn note_movement(&mut self, mut later: Frame) {
        black_out_secrets(&mut later, &self.tree, &self.display);
        let mut tiles = self.tiles.clone();
        let before = tiles.revision;
        tiles.update(&later);
        self.moving = tiles.tiles.iter().map(|t| t.revision > before).collect();
    }

    /// Equal when nothing a model is shown differs: pixels, window title and elements.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        for tile in &self.tiles.tiles {
            hasher.update(tile.hash.as_bytes());
        }
        let shown = (self.window.as_ref(), self.tree.nodes());
        // Plain data with string keys, which always serializes.
        hasher.update(&serde_json::to_vec(&shown).unwrap_or_default());
        *hasher.finalize().as_bytes()
    }

    /// In the same window, has the keyboard moved to a field that can be typed in?
    pub fn focus_moved_to_field(&self, now: &Self) -> bool {
        self.check_window(now).is_ok()
            && self.check_focus(now).is_err()
            && now.tree.focused().is_some_and(|n| n.editable)
    }

    pub fn moves(&self) -> bool {
        self.moving.contains(&true)
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn tiles(&self) -> &TileGrid {
        &self.tiles
    }

    /// What changed since the previous observation.
    pub fn dirty(&self) -> Option<PixelRect> {
        self.dirty
    }

    /// Is `now` still the window this snapshot describes?
    pub fn check_window(&self, now: &Self) -> Result<(), Stale> {
        match (&self.window, &now.window) {
            (Some(a), Some(b)) if a.is_same(b) => Ok(()),
            (Some(_), Some(_)) => Err(Stale::Window),
            _ => Err(Stale::NoWindow),
        }
    }

    /// Are the pixels under `p` the ones this snapshot saw? Where they were moving on their own
    /// and still are, as in a video, they need not be, as long as the same element is there.
    /// Without an element nothing says that it is still the same thing.
    pub fn check_point(&self, now: &Self, p: GlobalPt) -> Result<(), Stale> {
        if self.display.name != now.display.name || self.display.rect != now.display.rect {
            return Err(Stale::Display);
        }
        let look = |s: &Self| {
            if !s.display.rect.contains(p) {
                return None;
            }
            let at = GlobalRect::new(p.x, p.y, 0.0, 0.0);
            let px = s.frame.pixels(&at, &s.display.rect);
            let i = s.tiles.index_at(px.x, px.y)?;
            Some((*s.tiles.tiles.get(i)?, s.moving.get(i) == Some(&true)))
        };
        match (look(self), look(now)) {
            (Some((a, _)), Some((b, _))) if a == b => Ok(()),
            (Some((_, true)), Some((_, true))) => match (self.tree.at(p), now.tree.at(p)) {
                (Some(a), Some(b)) if a.id == b.id => self.check_node(now, &a.id),
                _ => Err(Stale::Tile),
            },
            (Some(_), Some(_)) => Err(Stale::Tile),
            _ => Err(Stale::OffDisplay),
        }
    }

    /// Is this element still there, meaning the same thing in the same place? Its
    /// value may differ: reading a changed value is not a reason to refuse.
    pub fn check_node(&self, now: &Self, id: &str) -> Result<(), Stale> {
        match (self.tree.get(id), now.tree.get(id)) {
            (Some(a), Some(b))
                if (&a.role, &a.name, a.bounds, a.sensitive)
                    == (&b.role, &b.name, b.bounds, b.sensitive) =>
            {
                Ok(())
            }
            _ => Err(Stale::Node(id.into())),
        }
    }

    /// Will typed keys land in the same element?
    pub fn check_focus(&self, now: &Self) -> Result<(), Stale> {
        let id = |s: &Self| s.tree.focused().map(|n| n.id.clone());
        if id(self) == id(now) {
            Ok(())
        } else {
            Err(Stale::Focus)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_changed_tile_gets_a_new_revision() {
        let mut frame = Frame::new(100, 70, vec![0; 100 * 70 * 3]).unwrap();
        let mut grid = TileGrid::default();
        let all = PixelRect {
            x: 0,
            y: 0,
            w: 100,
            h: 70,
        };
        assert_eq!(grid.update(&frame), Some(all));
        assert_eq!(grid.len(), 4 * 3);
        assert_eq!(grid.update(&frame), None);
        assert_eq!(grid.revision(), 1);

        // The last column is a partial tile: 96..100.
        frame.fill(
            PixelRect {
                x: 98,
                y: 40,
                w: 1,
                h: 1,
            },
            [255; 3],
        );
        assert_eq!(
            grid.update(&frame),
            Some(PixelRect {
                x: 96,
                y: 32,
                w: 4,
                h: 32
            })
        );
        assert_eq!(grid.tiles[grid.index_at(98, 40).unwrap()].revision, 2);
        assert_eq!(grid.tiles[grid.index_at(0, 0).unwrap()].revision, 1);
    }

    fn node(id: &str, parent: Option<&str>, role: &str, name: &str, value: Option<&str>) -> AxNode {
        AxNode {
            id: id.into(),
            parent: parent.map(Into::into),
            role: role.into(),
            name: name.into(),
            value: value.map(Into::into),
            ..AxNode::default()
        }
    }

    #[test]
    fn passwords_and_their_descendants_are_redacted() {
        let tree = AxTree::new(
            vec![
                node("a1", None, "frame", "Sign in", None),
                node(
                    "a2",
                    Some("a1"),
                    "password text",
                    "hunter2",
                    Some("hunter2"),
                ),
                node("a3", Some("a2"), "section", "", None),
                node("a4", Some("a3"), "static", "hunter2", Some("hunter2")),
                node("a5", Some("a1"), "entry", "API key", Some("sk-hunter2")),
                node("a6", Some("a1"), "button", "Show password", None),
                node("a7", Some("a1"), "entry", "Email", Some("me@example.com")),
            ],
            false,
        );
        assert!(!serde_json::to_string(&tree).unwrap().contains("hunter2"));
        let sensitive: Vec<_> = tree
            .nodes()
            .iter()
            .filter(|n| n.sensitive)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(sensitive, ["a2", "a3", "a4", "a5"]);
        assert_eq!(tree.get("a6").unwrap().name, "Show password");
        assert_eq!(
            tree.get("a7").unwrap().value.as_deref(),
            Some("me@example.com")
        );
    }

    #[test]
    fn a_cyclic_tree_terminates() {
        let looped = vec![
            node("a1", Some("a2"), "panel", "x", None),
            node("a2", Some("a1"), "panel", "y", None),
        ];
        assert_eq!(AxTree::new(looped, false).nodes().len(), 2);
    }

    #[test]
    fn password_pixels_are_blacked_out_on_a_negative_origin_display() {
        let display = DisplayRect {
            name: "DP-1".into(),
            rect: GlobalRect::new(1920.0, -210.0, 100.0, 50.0),
            scale: 2.0,
            focused: true,
        };
        let mut field = node("a1", None, "password text", "", None);
        field.bounds = Some(GlobalRect::new(1930.0, -200.0, 20.0, 10.0));
        let snap = ScreenSnapshot::new(
            vec![display.clone()],
            display,
            None,
            AxTree::new(vec![field], false),
            Frame::new(200, 100, vec![255; 200 * 100 * 3]).unwrap(),
            &mut TileGrid::default(),
        );
        let px = |x: usize, y: usize| snap.frame().rgb()[(y * 200 + x) * 3];
        assert_eq!((px(20, 20), px(59, 39)), (0, 0));
        assert_eq!((px(19, 20), px(60, 39), px(59, 40)), (255, 255, 255));
    }
}
