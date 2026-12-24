//! One full-screen transparent canvas per display: the agent's marks and pointer, and
//! the user's ink.

use crate::state::{
    StrokeDraft, UiMsg, UiState, relative_to, resolve, stroke_points, target_bounds,
};
use crate::theme::{self, ACCENT, OUTLINE, PANEL, TEXT};
use crate::{Hub, lock};
use kite_core::action::{OverlayCmd, Target};
use kite_core::coords::DisplayRect;
use rune::{Cursor, Cx, Drag, El, LineCap, Live, Phase, Shape, Spring, Tx, canvas, el, icon, text};

/// Space between a control and the frame drawn round it.
const HALO: f32 = 6.0;
/// Radius of the ring that marks a bare point.
const RING: f32 = 26.0;
const LABEL_WIDTH: f32 = 320.0;

pub struct CanvasView {
    hub: Hub,
    display: DisplayRect,
    cursor: Live<[f32; 2]>,
    draft: Option<StrokeDraft>,
}

impl CanvasView {
    pub fn new(hub: Hub, display: DisplayRect) -> Self {
        let cursor = hub.cursor_on(&display.name);
        Self {
            hub,
            display,
            cursor,
            draft: None,
        }
    }
}

/// `[x, y, w, h]` in the display's own coordinates.
type Rect = [f32; 4];

fn overlaps(r: Rect, size: [f32; 2]) -> bool {
    r[0] < size[0] && r[1] < size[1] && r[0] + r[2] > 0.0 && r[1] + r[3] > 0.0
}

/// The area a target covers: a control's bounds, or a zero-sized rectangle at a point.
fn area(target: &Target, ui: &UiState, display: &DisplayRect) -> Option<Rect> {
    let snap = ui.scene.seen.as_deref();
    let at = relative_to(resolve(target, snap)?, display);
    Some(match target_bounds(target, snap) {
        Some(b) => {
            let (w, h) = (b.w as f32, b.h as f32);
            [at[0] - w / 2.0, at[1] - h / 2.0, w, h]
        }
        None => [at[0], at[1], 0.0, 0.0],
    })
}

fn center(r: Rect) -> [f32; 2] {
    [r[0] + r[2] / 2.0, r[1] + r[3] / 2.0]
}

/// Where a line from `from` meets the frame round `r`, so an arrow points at a control
/// instead of covering it.
fn edge_toward(r: Rect, from: [f32; 2]) -> [f32; 2] {
    let c = center(r);
    let (dx, dy) = (from[0] - c[0], from[1] - c[1]);
    let reach = |half: f32, d: f32| {
        if d == 0.0 {
            f32::INFINITY
        } else {
            (half + HALO * 2.0) / d.abs()
        }
    };
    let t = if r[2] == 0.0 && r[3] == 0.0 {
        0.0
    } else {
        reach(r[2] / 2.0, dx).min(reach(r[3] / 2.0, dy)).min(1.0)
    };
    [c[0] + dx * t, c[1] + dy * t]
}

fn arrow(shape: Shape, from: [f32; 2], to: [f32; 2]) -> Shape {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let len = dx.hypot(dy);
    if len < 1.0 {
        return shape;
    }
    let (ux, uy) = (dx / len, dy / len);
    // A triangle `back` long whose tip runs `over` past the target.
    let head = |back: f32, half: f32, over: f32| {
        let tip = [to[0] + ux * over, to[1] + uy * over];
        let base = [to[0] - ux * back, to[1] - uy * back];
        vec![
            tip,
            [base[0] - uy * half, base[1] + ux * half],
            [base[0] + uy * half, base[1] - ux * half],
        ]
    };
    let neck = [to[0] - ux * 14.0, to[1] - uy * 14.0];
    shape
        .line(from, neck, 8.0, LineCap::Round, OUTLINE)
        .fill(head(20.0, 13.0, 4.0), OUTLINE)
        .line(from, neck, 4.0, LineCap::Round, ACCENT)
        .fill(head(17.0, 9.0, 0.0), ACCENT)
}

fn highlight(r: Rect) -> El {
    let (r, radius) = if r[2] == 0.0 && r[3] == 0.0 {
        let d = RING * 2.0;
        ([r[0] - RING, r[1] - RING, d, d], RING)
    } else {
        let grow = HALO * 2.0;
        let framed = [r[0] - HALO, r[1] - HALO, r[2] + grow, r[3] + grow];
        (framed, 10.0)
    };
    el().absolute(r[0], r[1])
        .size(r[2], r[3])
        .radius(radius)
        .border(6.0, OUTLINE)
        .child(
            el().absolute(1.5, 1.5)
                .size(r[2] - 3.0, r[3] - 3.0)
                .radius(radius - 1.5)
                .border(3.0, ACCENT),
        )
}

/// Pin a text box beside `at`, growing towards the middle of the display so it never
/// runs off an edge.
fn beside(tag: El, at: [f32; 2], above: bool, size: [f32; 2]) -> El {
    let (left, right) = if at[0] <= size[0] / 2.0 {
        (Some(at[0].max(8.0)), None)
    } else {
        (None, Some((size[0] - at[0]).max(8.0)))
    };
    if above {
        tag.pin(left, None, right, Some((size[1] - at[1]).max(8.0)))
    } else {
        tag.pin(left, Some(at[1].max(8.0)), right, None)
    }
}

/// A short name above its target.
fn label(r: Rect, words: &str, size: [f32; 2]) -> El {
    let gap = if r[3] == 0.0 { 10.0 } else { HALO + 8.0 };
    let above = r[1] > 48.0;
    let y = if above { r[1] - gap } else { r[1] + r[3] + gap };
    let x = if r[0] <= size[0] / 2.0 {
        r[0] - HALO
    } else {
        r[0] + r[2] + HALO
    };
    let tag = el()
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .fill(ACCENT)
        .border(1.0, OUTLINE)
        .child(
            text(words)
                .font(theme::STRONG)
                .color(theme::ON_ACCENT)
                .max_w(LABEL_WIDTH)
                .max_lines(6),
        );
    beside(tag, [x, y], above, size)
}

/// An explanation in a box below its target, joined to it by a line.
fn callout(shape: Shape, r: Rect, words: &str, size: [f32; 2]) -> (Shape, El) {
    let gap = if r[3] == 0.0 { 4.0 } else { HALO };
    let above = r[1] + r[3] > size[1] * 0.7;
    let (start, end) = if above {
        (r[1] - gap, r[1] - gap - 28.0)
    } else {
        (r[1] + r[3] + gap, r[1] + r[3] + gap + 28.0)
    };
    let x = center(r)[0];
    let shape = shape
        .line([x, start], [x, end], 6.0, LineCap::Round, OUTLINE)
        .line([x, start], [x, end], 3.0, LineCap::Round, ACCENT);
    let tag = el()
        .px(14.0)
        .py(10.0)
        .radius(8.0)
        .fill(PANEL)
        .border(2.0, ACCENT)
        .child(
            text(words)
                .font(theme::BODY)
                .color(TEXT)
                .max_w(LABEL_WIDTH)
                .max_lines(12),
        );
    let x = if x <= size[0] / 2.0 {
        x - 20.0
    } else {
        x + 20.0
    };
    (shape, beside(tag, [x, end], above, size))
}

fn stroke(shape: Shape, points: Vec<[f32; 2]>, index: usize) -> Shape {
    let color = theme::ink(index);
    match points.as_slice() {
        [] => shape,
        [p] => shape.line(*p, *p, 10.0, LineCap::Round, OUTLINE).line(
            *p,
            *p,
            6.0,
            LineCap::Round,
            color,
        ),
        _ => shape
            .stroke(points.clone(), 8.0, OUTLINE)
            .stroke(points, 4.0, color),
    }
}

/// The stroke's number, centred on its first point and kept on the display.
fn badge(at: [f32; 2], index: usize, size: [f32; 2]) -> El {
    let (w, h) = (34.0, 24.0);
    let x = (at[0] - w / 2.0).clamp(4.0, (size[0] - w - 4.0).max(4.0));
    let y = (at[1] - h / 2.0).clamp(4.0, (size[1] - h - 4.0).max(4.0));
    el().absolute(x, y)
        .size(w, h)
        .center()
        .radius(12.0)
        .fill(OUTLINE)
        .border(2.0, theme::ink(index))
        .child(
            text(format!("#{}", index + 1))
                .font(theme::STRONG)
                .color(TEXT),
        )
}

pub fn view(s: &CanvasView, _: &mut Cx<CanvasView>) -> El {
    let ui = lock(&s.hub.ui);
    let size = [s.display.rect.w as f32, s.display.rect.h as f32];
    let mut shape = Shape::new();
    let mut boxes = Vec::new();

    for mark in &ui.scene.annotations {
        let area = |target| area(target, &ui, &s.display);
        match mark {
            OverlayCmd::Highlight { target } => {
                boxes.extend(
                    area(target)
                        .filter(|r| overlaps(*r, size) || on(*r, size))
                        .map(highlight),
                );
            }
            OverlayCmd::Arrow { from, to } => {
                if let (Some(from), Some(to)) = (area(from), area(to)) {
                    let start = edge_toward(from, center(to));
                    shape = arrow(shape, start, edge_toward(to, start));
                }
            }
            OverlayCmd::Label { at, text } => {
                boxes.extend(
                    area(at)
                        .filter(|r| on(*r, size))
                        .map(|r| label(r, text, size)),
                );
            }
            OverlayCmd::Callout { at, text } => {
                if let Some(r) = area(at).filter(|r| on(*r, size)) {
                    let tag;
                    (shape, tag) = callout(shape, r, text, size);
                    boxes.push(tag);
                }
            }
            OverlayCmd::Clear => {}
        }
    }

    let mine = ui.scene.ink_display.as_deref() == Some(s.display.name.as_str());
    let strokes = if mine {
        ui.scene.strokes.as_slice()
    } else {
        &[]
    };
    for (i, done) in strokes.iter().enumerate() {
        let points = stroke_points(done, &s.display);
        if let Some(first) = points.first() {
            boxes.push(badge(*first, i, size));
        }
        shape = stroke(shape, points, i);
    }
    if let Some(draft) = &s.draft {
        shape = stroke(shape, draft.points(), strokes.len());
    }

    let mut root = el()
        .key("canvas")
        .layer_opacity(theme::shown(&ui))
        .w_full()
        .h_full()
        .child(
            canvas(shape)
                .key("marks")
                .absolute(0.0, 0.0)
                .size(size[0], size[1]),
        )
        .children(boxes);
    if ui.scene.cursor.is_some_and(|p| s.display.rect.contains(p)) {
        root = root.child(
            icon(&theme::POINTER, 28.0)
                .key("agent-cursor")
                .label("Agent pointer")
                .color(ACCENT)
                .pin(Some(0.0), Some(0.0), None, None)
                .live_offset(s.cursor.smooth(Spring::new(0.18, 0.0))),
        );
    }
    if ui.click_through_for() {
        root
    } else {
        root.label("Drawing area")
            .cursor(Cursor::Crosshair)
            .on_drag(draw)
            .on_escape(|s: &mut CanvasView, _| s.hub.dispatch(UiMsg::Escape))
    }
}

/// Whether a target's centre is on the display.
fn on(r: Rect, size: [f32; 2]) -> bool {
    let c = center(r);
    c[0] >= 0.0 && c[1] >= 0.0 && c[0] < size[0] && c[1] < size[1]
}

fn draw(s: &mut CanvasView, drag: &mut Drag, tx: &mut Tx) {
    let (at, now_ms) = ([drag.x, drag.y], (tx.clock() * 1000.0) as u64);
    match drag.phase {
        Phase::Down => s.draft = Some(StrokeDraft::begin(&s.display, at, now_ms)),
        Phase::Move => {
            if let Some(draft) = &mut s.draft {
                draft.push(at, now_ms);
            }
        }
        Phase::Up => {
            if let Some(mut draft) = s.draft.take().filter(|_| !drag.cancelled()) {
                draft.push(at, now_ms);
                s.hub.dispatch(UiMsg::StrokeDrawn {
                    display: s.display.name.clone(),
                    stroke: draft.finish(now_ms),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_brain::config::BrainConfig;
    use kite_core::fakes;
    use rune::{App, AppSpec, Env, Runtime};

    fn canvas_on_dp1(hub: &Hub) -> Runtime<CanvasView> {
        let state = CanvasView::new(hub.clone(), fakes::displays()[1].clone());
        let size = (1920.0, 1080.0);
        App::new_with(AppSpec::without_init("canvas", size, view), move || state)
            .headless_runtime(size, Env::default())
    }

    fn drag_across(rt: &mut Runtime<CanvasView>) {
        rt.frame(0.1);
        rt.pointer_move(192.0, 108.0);
        rt.pointer_down(192.0, 108.0);
        rt.frame(0.1);
        rt.pointer_move(960.0, 540.0);
        rt.frame(0.1);
        rt.pointer_up(960.0, 540.0);
        rt.frame(0.1);
    }

    #[test]
    fn a_drag_becomes_a_stroke_only_while_the_pen_is_on() {
        let (hub, _intents) = Hub::new(&BrainConfig::default(), fakes::displays());
        let mut rt = canvas_on_dp1(&hub);
        drag_across(&mut rt);
        assert!(lock(&hub.ui).scene.strokes.is_empty());

        hub.dispatch(UiMsg::TogglePen);
        rt.update(|_, _| {});
        drag_across(&mut rt);
        let ui = lock(&hub.ui);
        assert_eq!(ui.scene.ink_display.as_deref(), Some("DP-1"));
        let [stroke] = ui.scene.strokes.as_slice() else {
            panic!("one drag is one stroke: {:?}", ui.scene.strokes);
        };
        assert_eq!(stroke.pts[..2], [1000, 1000]);
        assert_eq!(stroke.pts[stroke.pts.len() - 3..][..2], [5000, 5000]);
    }

    #[test]
    fn arrows_stop_at_the_frame_round_a_control() {
        let control = [100.0, 100.0, 80.0, 40.0];
        let [x, y] = edge_toward(control, [140.0, 0.0]);
        assert_eq!([x, y], [140.0, 100.0 - HALO * 2.0]);
        assert_eq!(edge_toward([5.0, 6.0, 0.0, 0.0], [9.0, 9.0]), [5.0, 6.0]);
    }
}
