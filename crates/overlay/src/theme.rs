//! Colours, icons and the few controls every surface shares.

use crate::state::UiState;
use rune::{Color, Cursor, El, Icon, TextStyle, col, el, icon, row, text};

/// An sRGB colour. Rune's `Color` holds linear light.
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: linear(r),
        g: linear(g),
        b: linear(b),
        a: 1.0,
    }
}

/// The sRGB transfer function in a `const fn`, which has no `powf`.
const fn linear(v: u8) -> f32 {
    let c = v as f64 / 255.0;
    if c <= 0.040_45 {
        return (c / 12.92) as f32;
    }
    // x^2.4 is the twelfth power of x's fifth root; Newton's method finds the root.
    let x = (c + 0.055) / 1.055;
    let mut root = 1.0;
    let mut i = 0;
    while i < 20 {
        root -= (root - x / (root * root * root * root)) / 5.0;
        i += 1;
    }
    let cube = root * root * root;
    (cube * cube * cube * cube) as f32
}

const fn white(a: f32) -> Color {
    Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a,
    }
}

/// Opaque, because the HUD sits on arbitrary windows.
pub const PANEL: Color = rgb(24, 25, 28);
pub const FIELD: Color = rgb(38, 40, 45);
pub const LINE: Color = white(0.14);
pub const HOVER: Color = white(0.08);
pub const TEXT: Color = rgb(242, 243, 245);
pub const MUTED: Color = rgb(170, 174, 182);
/// The one accent: selection, the primary button and everything the agent draws.
pub const ACCENT: Color = rgb(88, 176, 255);
pub const ON_ACCENT: Color = rgb(8, 18, 30);
pub const DANGER: Color = rgb(255, 122, 112);
/// Casing under marks, so they read on light and dark windows alike.
pub const OUTLINE: Color = rgb(12, 12, 18);

/// The brain's compositor paints strokes in these colours for the model; matching them
/// keeps "the yellow circle" meaning the same stroke to both sides.
const INK: [Color; 6] = [
    rgb(255, 214, 0),
    rgb(0, 230, 255),
    rgb(255, 80, 200),
    rgb(120, 255, 120),
    rgb(255, 140, 40),
    rgb(170, 140, 255),
];

pub fn ink(index: usize) -> Color {
    INK[index % INK.len()]
}

pub const BODY: TextStyle = TextStyle::new(14.0, 400.0);
pub const STRONG: TextStyle = TextStyle::new(14.0, 600.0);
pub const SMALL: TextStyle = TextStyle::new(13.0, 400.0);
pub const HEADING: TextStyle = TextStyle::new(15.0, 600.0);

/// 24-unit outline icons at one stroke weight.
macro_rules! icons {
    ($($id:ident = $name:literal, $body:literal;)*) => {
        $(pub static $id: Icon = Icon {
            name: $name,
            view: 24.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</g>"
            ),
        };)*
    };
}

icons! {
    MIC = "kite-mic", r#"<rect x="9" y="2" width="6" height="12" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v4"/>"#;
    PEN = "kite-pen", r#"<path d="M4 20l1-5L16.5 3.5a2.1 2.1 0 0 1 3 0l1 1a2.1 2.1 0 0 1 0 3L9 19z"/>"#;
    UNDO = "kite-undo", r#"<path d="M9 14L4 9l5-5M4 9h10a6 6 0 0 1 0 12h-3"/>"#;
    GEAR = "kite-settings", r#"<path d="M4 7h10M18 7h2M4 17h2M10 17h10"/><circle cx="16" cy="7" r="2"/><circle cx="8" cy="17" r="2"/>"#;
    FOLD = "kite-fold", r#"<path d="M5 12h14"/>"#;
    CLOSE = "kite-close", r#"<path d="M6 6l12 12M18 6L6 18"/>"#;
    CHEVRON_UP = "kite-chevron-up", r#"<path d="M6 15l6-6 6 6"/>"#;
    CHEVRON_DOWN = "kite-chevron-down", r#"<path d="M6 9l6 6 6-6"/>"#;
    KITE = "kite-mark", r#"<path d="M12 2l7 8-7 12-7-12zM12 2v20M5 10h14"/>"#;
}

/// The agent's pointer; its tip is the icon's top-left corner.
pub static POINTER: Icon = Icon {
    name: "kite-pointer",
    view: 24.0,
    body: r##"<path d="M1.5 1.5l6.5 19 3.6-8.4 8.4-3.6z" fill="currentColor" stroke="#0c0c12" stroke-width="2" stroke-linejoin="round"/>"##,
};

/// The opacity of a surface's contents: nothing at all while the screen is captured. It stays
/// mapped and clickable, so focus does not move and Stop keeps working.
pub fn shown(ui: &UiState) -> f32 {
    if ui.capturing { 0.0 } else { 1.0 }
}

fn control(key: impl Into<String>) -> El {
    el().key(key.into())
        .role("button")
        .focusable(true)
        .focus_ring(2.0, 2.0, ACCENT)
        .hover(HOVER)
        .cursor(Cursor::Pointer)
        .center()
        .radius(8.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Primary,
    Plain,
}

pub fn button(key: &'static str, label: impl Into<String>, weight: Weight, enabled: bool) -> El {
    let (fill, color) = match (weight, enabled) {
        (Weight::Primary, true) => (ACCENT, ON_ACCENT),
        (_, true) => (FIELD, TEXT),
        (_, false) => (FIELD, MUTED),
    };
    let label = label.into();
    control(key)
        .label(label.clone())
        .disabled(!enabled)
        .h(36.0)
        .px(14.0)
        .fill(fill)
        .child(text(label).font(STRONG).color(color))
}

pub fn icon_button(key: &'static str, label: &'static str, i: &'static Icon, on: bool) -> El {
    let button = control(key)
        .label(label)
        .help(label)
        .size(36.0, 36.0)
        .child(icon(i, 18.0).color(if on { ON_ACCENT } else { TEXT }));
    if on { button.fill(ACCENT) } else { button }
}

/// One choice of a single-select row. The caller adds the press handler.
pub fn choice(
    key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
    enabled: bool,
) -> El {
    let label = label.into();
    let color = match (selected, enabled) {
        (true, _) => ON_ACCENT,
        (false, true) => TEXT,
        (false, false) => MUTED,
    };
    let choice = control(key)
        .role("radio")
        .label(label.clone())
        .checked(selected)
        .disabled(!enabled)
        .h(30.0)
        .px(12.0)
        .radius(6.0)
        .child(text(label).font(SMALL).color(color).truncate());
    if selected {
        choice.fill(ACCENT)
    } else {
        choice
    }
}

pub fn choices(label: &'static str, items: impl IntoIterator<Item = El>) -> El {
    group(row(), label, items)
}

/// Choices one below the other, for names of any length.
pub fn choice_list(label: &'static str, items: impl IntoIterator<Item = El>) -> El {
    let items = items.into_iter().map(|item| item.w_full().justify_start());
    group(col().grow(1.0).min_w(0.0), label, items)
}

fn group(base: El, label: &'static str, items: impl IntoIterator<Item = El>) -> El {
    base.role("radiogroup")
        .label(label)
        .padding(3.0)
        .gap(2.0)
        .radius(8.0)
        .fill(FIELD)
        .children(items)
}

#[cfg(test)]
mod tests {
    #[test]
    fn const_srgb_decoding_matches_the_real_transfer_function() {
        for v in 0..=u8::MAX {
            let c = f32::from(v) / 255.0;
            let want = if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            };
            assert!((super::linear(v) - want).abs() < 1e-5, "{v}");
        }
    }
}
