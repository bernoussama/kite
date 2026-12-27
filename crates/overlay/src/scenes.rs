//! Deterministic scenes rendered without a display server, for tests and visual review.

use crate::app::Hub;
use crate::canvas::{self, CanvasView};
use crate::draft::{Field, ProviderKind};
use crate::hud::{self, HudView};
use crate::settings::{self, SettingsView};
use crate::state::{HudForm, Speech, StrokeDraft, UiMsg, UiState};
use crate::theme;
use kite_brain::config::{BrainConfig, CliTool, Microphone, Position, Thinking};
use kite_brain::runner::RunEvent;
use kite_core::action::{AgentAction, OverlayCmd, RunMode, Target};
use kite_core::coords::{DisplayRect, GlobalPt, GlobalRect};
use kite_core::screen_graph::{AxNode, AxTree, Frame, ScreenSnapshot, TileGrid};
use rune::{App, AppSpec, Color, Cx, El, col, el, text};
use std::sync::Arc;

pub const SCENES: [&str; 15] = [
    "hud-bar",
    "hud-bar-top",
    "hud-orb",
    "hud-heard",
    "hud-orb-heard",
    "hud-orb-reply",
    "hud-orb-reply-top",
    "hud-orb-error",
    "hud-orb-countdown",
    "hud-orb-approval",
    "guide-and-ink",
    "countdown",
    "approval",
    "settings",
    "settings-models",
];

const DISPLAY: (f32, f32) = (1280.0, 720.0);

/// Run Rune's offscreen tooling on one scene. Only flags that render to a file are
/// accepted, so this can never open a window.
pub fn render(scene: &str, flags: &[String]) -> Result<(), String> {
    let mut writes = false;
    for pair in flags.chunks(2) {
        match pair {
            [flag, _] if flag == "--snap" || flag == "--tree" => writes = true,
            [flag, _] if flag == "--scale" || flag == "--at" => {}
            [flag, ..] => return Err(format!("unsupported or incomplete flag {flag}")),
            [] => {}
        }
    }
    if !writes {
        return Err("pass --snap OUT.png, --tree OUT.json or both".into());
    }
    let hub = hub();
    match scene {
        "hud-bar" | "hud-bar-top" => {
            hub.change(bar);
            if scene == "hud-bar-top" {
                hub.change(at_top);
            }
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "hud-orb" => {
            hub.dispatch(UiMsg::SetForm(HudForm::Orb));
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "hud-heard" | "hud-orb-heard" => {
            hub.change(heard);
            if scene == "hud-orb-heard" {
                hub.dispatch(UiMsg::SetForm(HudForm::Orb));
            }
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "hud-orb-reply" | "hud-orb-reply-top" | "hud-orb-error" => {
            hub.change(heard);
            hub.change(|ui| {
                let end = match scene {
                    "hud-orb-error" => RunEvent::Error("The model did not answer in time.".into()),
                    _ => RunEvent::Done(REPLY.into()),
                };
                ui.apply_run_event(&end);
                let _ = ui.end_run();
            });
            if scene == "hud-orb-reply-top" {
                hub.change(at_top);
            }
            hub.dispatch(UiMsg::SetForm(HudForm::Orb));
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "hud-orb-countdown" => {
            hub.change(|ui| ui.stop_keys.push("Super+Alt+Escape".into()));
            hub.change(heard);
            hub.change(countdown);
            hub.dispatch(UiMsg::SetForm(HudForm::Orb));
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "countdown" => {
            hub.change(|ui| ui.stop_keys.push("Super+Alt+Escape".into()));
            hub.change(countdown);
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "hud-orb-approval" => {
            hub.change(heard);
            hub.change(approval);
            hub.dispatch(UiMsg::SetForm(HudForm::Orb));
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "approval" => {
            hub.change(approval);
            hud_app(hub).args(flags.to_vec()).try_run()
        }
        "guide-and-ink" => {
            hub.change(guide_and_ink);
            let spec = AppSpec::without_init("Canvas", DISPLAY, canvas_view);
            App::new_with(spec, move || CanvasView::new(hub, display()))
                .args(flags.to_vec())
                .try_run()
        }
        "settings" | "settings-models" => {
            hub.change(|ui| ui.microphones = Some(Ok(microphones())));
            if scene == "settings-models" {
                hub.change(opencode);
            }
            let spec = AppSpec::without_init("Settings", settings::WINDOW, settings::view);
            App::new_with(spec, move || SettingsView::new(hub))
                .args(flags.to_vec())
                .try_run()
        }
        other => Err(format!(
            "unknown scene {other}; choose one of {}",
            SCENES.join(", ")
        )),
    }
}

const REPLY: &str = "Two-factor sign-in is under Security, in the second group. It is off. \
    Turn it on with the switch, then scan the code with your authenticator app. \
    Keep the backup codes somewhere safe: they are shown only once.";

fn at_top(ui: &mut UiState) {
    ui.settings.position = Position::Top;
}

fn hub() -> Hub {
    // The default memory folder depends on whose machine this is.
    let config = BrainConfig {
        memory_dir: "/home/kite/.local/share/kite/memory".into(),
        microphone: Some(microphone("Conference Speakerphone")),
        ..BrainConfig::default()
    };
    // Nothing listens: a scene only shows state.
    Hub::new(&config, vec![display()]).0
}

fn opencode(ui: &mut UiState) {
    let tool = CliTool::OpenCode;
    ui.settings.set_provider(ProviderKind::Cli(tool));
    ui.settings.set(Field::Model, "luna");
    ui.settings.thinking = Some(Thinking::Low);
    let models = [
        "openai",
        "openai-fast",
        "opencode-go",
        "zai",
        "a",
        "b",
        "c",
        "d",
    ]
    .iter()
    .flat_map(|p| [format!("{p}/gpt-6-luna"), format!("{p}/glm-5.4")]);
    ui.models.insert(tool, Ok(models.collect()));
}

fn microphone(name: &str) -> Microphone {
    Microphone {
        id: format!("pulseaudio:{name}"),
        name: name.into(),
    }
}

/// Without the chosen one, which is therefore unplugged.
fn microphones() -> Vec<Microphone> {
    [
        "GM7 Mono",
        "Alder Lake PCH-P High Definition Audio Controller Headset Stereo Microphone, Analog Input",
    ]
    .map(microphone)
    .into()
}

fn bar(ui: &mut UiState) {
    ui.update(UiMsg::SetMode(RunMode::Drive));
    ui.update(UiMsg::ToggleLog);
    for event in [
        RunEvent::ActionExecuted(
            AgentAction::Click {
                target: Target::Global(GlobalPt { x: 0.0, y: 0.0 }),
                button: Default::default(),
                count: kite_core::action::ClickCount::ONE,
            },
            Vec::new(),
        ),
        RunEvent::ActionExecuted(
            AgentAction::TypeText {
                text: "me@example.com".into(),
            },
            Vec::new(),
        ),
        RunEvent::Done("Updated the email address.".into()),
    ] {
        ui.apply_run_event(&event);
    }
    let _ = ui.end_run();
    ui.update(UiMsg::TogglePen);
    draw(ui, vec![[100.0, 100.0], [300.0, 100.0]]);
    ui.update(UiMsg::SetPrompt("Now turn on two-factor sign-in".into()));
}

/// Hands-free, at work on what was just said.
fn heard(ui: &mut UiState) {
    let mut draft = ui.settings.clone();
    draft.hands_free = true;
    ui.update(UiMsg::SaveSettings(Box::new(draft)));
    let words = "Open the settings and show me where to turn on two-factor sign-in";
    ui.update(UiMsg::Heard(Ok(Speech {
        words: words.into(),
        ms: 0,
    })));
    ui.apply_run_event(&RunEvent::Thinking);
}

fn countdown(ui: &mut UiState) {
    ui.update(UiMsg::SetMode(RunMode::Drive));
    ui.apply_run_event(&RunEvent::CountdownStarted {
        secs: 5,
        reason: "Kite cannot tell what this is: only a frame".into(),
        input_stops: true,
    });
}

fn approval(ui: &mut UiState) {
    ui.update(UiMsg::SetMode(RunMode::Drive));
    ui.allow_key = Some("Super+Alt+Y".into());
    ui.apply_run_event(&RunEvent::ApprovalAsked {
        secs: 60,
        reason: "This presses button \"Delete account\".".into(),
    });
}

fn guide_and_ink(ui: &mut UiState) {
    ui.scene.seen = Some(Arc::new(snapshot()));
    ui.update(UiMsg::TogglePen);
    let circle = (0..=40).map(|i| {
        let a = i as f32 / 40.0 * std::f32::consts::TAU;
        [860.0 + 90.0 * a.cos(), 250.0 + 60.0 * a.sin()]
    });
    let underline = (0..=20).map(|i| {
        let x = i as f32 * 12.0;
        [780.0 + x, 420.0 + (x / 18.0).sin() * 6.0]
    });
    draw(ui, circle.collect());
    draw(ui, underline.collect());
    let control = |id: &str| Target::AxId(id.into());
    ui.scene.draw(&[
        OverlayCmd::Highlight {
            target: control("save"),
        },
        OverlayCmd::Label {
            at: control("email"),
            text: "Check this first".into(),
        },
        OverlayCmd::Arrow {
            from: control("email"),
            to: control("save"),
        },
        OverlayCmd::Callout {
            at: control("save"),
            text: "Then save. Your new address needs confirming before it takes effect.".into(),
        },
    ]);
    let d = display().rect;
    ui.scene.cursor = Some(GlobalPt {
        x: d.x + 560.0,
        y: d.y + 330.0,
    });
}

fn draw(ui: &mut UiState, points: Vec<[f32; 2]>) {
    let display = display();
    let mut stroke = StrokeDraft::begin(&display, points[0], 0);
    for (i, p) in points.iter().enumerate() {
        stroke.push(*p, i as u64 * 16);
    }
    ui.update(UiMsg::StrokeDrawn {
        display: display.name,
        stroke: stroke.finish(points.len() as u64 * 16),
    });
}

/// Above and right of the origin, like the second monitor on a real desk.
fn display() -> DisplayRect {
    DisplayRect {
        name: "DP-1".into(),
        rect: GlobalRect::new(1920.0, -210.0, DISPLAY.0.into(), DISPLAY.1.into()),
        scale: 1.0,
        focused: true,
    }
}

const CONTROLS: [(&str, &str, [f32; 4]); 3] = [
    ("email", "me@example.com", [140.0, 180.0, 300.0, 36.0]),
    ("save", "Save", [140.0, 340.0, 120.0, 36.0]),
    ("plan", "Plan: Free", [780.0, 380.0, 240.0, 30.0]),
];

fn snapshot() -> ScreenSnapshot {
    let d = display();
    let nodes = CONTROLS.map(|(id, name, [x, y, w, h])| AxNode {
        id: id.into(),
        name: name.into(),
        bounds: Some(GlobalRect::new(
            d.rect.x + f64::from(x),
            d.rect.y + f64::from(y),
            w.into(),
            h.into(),
        )),
        ..AxNode::default()
    });
    let frame = Frame::new(1, 1, vec![0; 3]).expect("one pixel is three bytes");
    let tree = AxTree::new(nodes.into(), false);
    ScreenSnapshot::new(
        vec![d.clone()],
        d,
        None,
        tree,
        frame,
        &mut TileGrid::default(),
    )
}

fn grey(v: f32) -> Color {
    Color {
        r: v,
        g: v,
        b: v,
        a: 1.0,
    }
}

fn hud_app(hub: Hub) -> App<HudView> {
    let spec = AppSpec {
        poll: Some(hud::poll),
        ..AppSpec::without_init("HUD", hud::SURFACE, hud_view)
    };
    App::new_with(spec, move || HudView::new(hub))
}

/// The HUD over a light window, the hardest background for a dark panel's edges.
fn hud_view(s: &HudView, cx: &mut Cx<HudView>) -> El {
    el().w_full()
        .h_full()
        .fill(grey(0.55))
        .child(hud::view(s, cx))
}

/// The canvas over a stand-in app: half light, half dark, to show marks on both.
fn canvas_view(s: &CanvasView, cx: &mut Cx<CanvasView>) -> El {
    let (w, h) = DISPLAY;
    let pane = |x: f32, v: f32| el().absolute(x, 0.0).size(w / 2.0, h).fill(grey(v));
    let controls = CONTROLS.map(|(_, name, [x, y, w, h])| {
        col()
            .absolute(x, y)
            .size(w, h)
            .center()
            .radius(6.0)
            .fill(grey(0.5))
            .child(text(name).font(theme::BODY).color(theme::OUTLINE))
    });
    el().w_full()
        .h_full()
        .child(pane(0.0, 0.9))
        .child(pane(w / 2.0, 0.02))
        .children(controls)
        .child(canvas::view(s, cx).absolute(0.0, 0.0))
}
