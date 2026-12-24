//! Rune-free UI state: one reducer for user input ([`UiState::update`]) and one for
//! agent progress ([`UiState::apply_run_event`]), plus display-local geometry.

use kite_brain::runner::{AgentRequest, RunEvent};
use kite_core::action::{AgentAction, OverlayCmd, RunMode, Target};
use kite_core::annotation::Stroke;
use kite_core::coords::{DisplayRect, GlobalPt, GlobalRect};
use kite_core::safety::locate;
use kite_core::screen_graph::ScreenSnapshot;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::draft::SettingsDraft;

/// Hex stores stroke coordinates as integers in `0..=10_000`.
const STROKE_SCALE: f32 = 10_000.0;
const MAX_LOG: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HudForm {
    Orb,
    #[default]
    Bar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Normal,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub tone: Tone,
    pub text: String,
}

/// A destructive action waiting out its countdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountdownBanner {
    /// Tells one countdown from the next, so each starts its own clock.
    pub id: u64,
    pub secs_left: u64,
    pub reason: String,
    /// The user pressed Run Now. The safety gate still holds the action until the
    /// countdown ends, so the banner stays up and Cancel keeps working.
    pub approved: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HudState {
    pub form: HudForm,
    pub mode: RunMode,
    pub prompt: String,
    pub pen_active: bool,
    pub voice_active: bool,
    pub running: bool,
    pub status: LogEntry,
    pub log_open: bool,
    pub log: VecDeque<LogEntry>,
    pub countdown: Option<CountdownBanner>,
}

impl Default for HudState {
    fn default() -> Self {
        Self {
            form: HudForm::default(),
            mode: RunMode::Guide,
            prompt: String::new(),
            pen_active: false,
            voice_active: false,
            running: false,
            status: LogEntry {
                tone: Tone::Normal,
                text: String::new(),
            },
            log_open: false,
            log: VecDeque::new(),
            countdown: None,
        }
    }
}

/// Everything drawn over the desktop.
#[derive(Clone, Debug, Default)]
pub struct OverlayScene {
    pub annotations: Vec<OverlayCmd>,
    /// What the agent last saw. Accessibility and normalised targets mean nothing without it.
    pub seen: Option<Arc<ScreenSnapshot>>,
    pub cursor: Option<GlobalPt>,
    pub strokes: Vec<Stroke>,
    /// The display `strokes` belong to. A stroke does not name its display, and the agent
    /// looks at one display at a time, so ink never spans two.
    pub ink_display: Option<String>,
}

#[derive(Clone, Debug)]
pub struct UiState {
    pub hud: HudState,
    pub scene: OverlayScene,
    pub settings: SettingsDraft,
    pub settings_open: bool,
    countdowns: u64,
}

/// Something the user did.
#[derive(Clone, Debug, PartialEq)]
pub enum UiMsg {
    SetForm(HudForm),
    SetMode(RunMode),
    SetPrompt(String),
    ToggleLog,
    ToggleVoice,
    /// Recognised speech, appended to the prompt; listening is over.
    Transcript(String),
    TogglePen,
    StrokeDrawn {
        display: String,
        stroke: Stroke,
    },
    UndoStroke,
    ClearInk,
    Submit,
    Stop,
    Escape,
    CountdownTick {
        secs_left: u64,
    },
    CancelCountdown,
    RunNow,
    OpenSettings,
    CloseSettings,
    SaveSettings(Box<SettingsDraft>),
}

/// Something the application has to act on.
#[derive(Clone, Debug, PartialEq)]
pub enum UserIntent {
    /// `bound_app` is left empty: the application binds Background mode's process.
    Run {
        request: AgentRequest,
        /// The display the ink was drawn on, when there is any.
        display: Option<String>,
    },
    Stop,
    /// Start or stop listening.
    Voice(bool),
    CancelCountdown,
    /// The user approved early. `SafetyGate::confirm` still refuses before its deadline.
    ApproveCountdown,
    SaveSettings(kite_brain::config::BrainConfig),
}

impl UiState {
    pub fn new(settings: SettingsDraft) -> Self {
        Self {
            hud: HudState::default(),
            scene: OverlayScene::default(),
            settings,
            settings_open: false,
            countdowns: 0,
        }
    }

    /// Whether the full-screen canvases let the pointer through to the desktop.
    /// Only the user's pen captures it; no agent mode ever does.
    pub fn click_through_for(&self) -> bool {
        !self.hud.pen_active
    }

    pub fn update(&mut self, msg: UiMsg) -> Option<UserIntent> {
        let hud = &mut self.hud;
        match msg {
            // A pending destructive action must stay visible.
            UiMsg::SetForm(HudForm::Orb) if hud.countdown.is_some() => {}
            UiMsg::SetForm(form) => {
                hud.form = form;
                hud.pen_active &= form == HudForm::Bar;
            }
            UiMsg::SetMode(_) if hud.running => {}
            UiMsg::SetMode(mode) => hud.mode = mode,
            UiMsg::SetPrompt(prompt) => hud.prompt = prompt,
            UiMsg::ToggleLog => hud.log_open = !hud.log_open,
            UiMsg::ToggleVoice => {
                hud.voice_active = !hud.voice_active;
                return Some(UserIntent::Voice(hud.voice_active));
            }
            UiMsg::Transcript(words) => {
                hud.voice_active = false;
                if !hud.prompt.is_empty() && !hud.prompt.ends_with(' ') {
                    hud.prompt.push(' ');
                }
                hud.prompt.push_str(words.trim());
            }
            UiMsg::TogglePen => hud.pen_active = !hud.pen_active && !hud.running,
            UiMsg::StrokeDrawn { display, stroke } => self.add_stroke(display, stroke),
            UiMsg::UndoStroke => {
                self.scene.strokes.pop();
                if self.scene.strokes.is_empty() {
                    self.scene.ink_display = None;
                }
            }
            UiMsg::ClearInk => self.scene.clear_ink(),
            UiMsg::Submit => return self.submit(),
            UiMsg::Stop => return hud.running.then_some(UserIntent::Stop),
            UiMsg::Escape => {
                if hud.countdown.take().is_some() {
                    return Some(UserIntent::CancelCountdown);
                }
                hud.pen_active = false;
            }
            UiMsg::CountdownTick { secs_left } => {
                if let Some(banner) = &mut hud.countdown {
                    banner.secs_left = secs_left;
                }
            }
            UiMsg::CancelCountdown => {
                return hud.countdown.take().map(|_| UserIntent::CancelCountdown);
            }
            UiMsg::RunNow => {
                let banner = hud.countdown.as_mut().filter(|b| !b.approved)?;
                banner.approved = true;
                return Some(UserIntent::ApproveCountdown);
            }
            UiMsg::OpenSettings => self.settings_open = true,
            UiMsg::CloseSettings => self.settings_open = false,
            UiMsg::SaveSettings(draft) => {
                let config = draft.to_config().ok()?;
                self.settings = *draft;
                return Some(UserIntent::SaveSettings(config));
            }
        }
        None
    }

    fn add_stroke(&mut self, display: String, stroke: Stroke) {
        if !self.hud.pen_active {
            return;
        }
        match &self.scene.ink_display {
            Some(on) if *on != display => {
                let text = format!("Your ink is on {on}. Clear it to draw on {display}.");
                self.set_status(Tone::Error, text);
            }
            _ => {
                self.scene.ink_display = Some(display);
                self.scene.strokes.push(stroke);
            }
        }
    }

    fn submit(&mut self) -> Option<UserIntent> {
        let text = self.hud.prompt.trim().to_owned();
        if self.hud.running || (text.is_empty() && self.scene.strokes.is_empty()) {
            return None;
        }
        let request = AgentRequest {
            text,
            strokes: std::mem::take(&mut self.scene.strokes),
            mode: self.hud.mode,
            bound_app: None,
        };
        self.scene.annotations.clear();
        self.scene.cursor = None;
        self.hud.prompt.clear();
        self.hud.log.clear();
        self.hud.pen_active = false;
        self.hud.running = true;
        self.set_status(Tone::Normal, "Starting");
        Some(UserIntent::Run {
            request,
            display: self.scene.ink_display.take(),
        })
    }

    pub fn apply_run_event(&mut self, event: &RunEvent) {
        // The runner is blocked while a countdown runs, so any later event ends it.
        self.hud.countdown = None;
        self.hud.running = !matches!(event, RunEvent::Done(_) | RunEvent::Error(_));
        match event {
            RunEvent::Observing => self.set_status(Tone::Normal, "Looking at the screen"),
            RunEvent::Thinking => self.set_status(Tone::Normal, "Thinking"),
            RunEvent::ActionPlanned(action) => {
                if let Some(target) = pointer_target(action, false) {
                    self.scene.point_at(target);
                }
                self.set_status(Tone::Normal, describe(action));
            }
            RunEvent::ActionExecuted(action) => {
                if let Some(target) = pointer_target(action, true) {
                    self.scene.point_at(target);
                }
                self.log(Tone::Normal, describe(action));
            }
            RunEvent::GuideDraw(commands) => self.scene.draw(commands),
            RunEvent::CountdownStarted { secs, reason } => {
                self.hud.form = HudForm::Bar;
                self.hud.pen_active = false;
                self.countdowns += 1;
                self.hud.countdown = Some(CountdownBanner {
                    id: self.countdowns,
                    secs_left: *secs,
                    reason: reason.clone(),
                    approved: false,
                });
                self.set_status(Tone::Normal, "Counting down");
            }
            RunEvent::Refused(refusal) => {
                let text = format!("Refused: {refusal}");
                self.log(Tone::Error, text.clone());
                self.set_status(Tone::Error, text);
            }
            RunEvent::Done(summary) => {
                self.scene.cursor = None;
                self.log(Tone::Normal, summary.clone());
                self.set_status(Tone::Normal, summary.clone());
            }
            RunEvent::Error(error) => {
                self.scene.cursor = None;
                self.log(Tone::Error, error.clone());
                self.set_status(Tone::Error, error.clone());
            }
        }
    }

    pub fn set_status(&mut self, tone: Tone, text: impl Into<String>) {
        self.hud.status = LogEntry {
            tone,
            text: text.into(),
        };
    }

    pub fn log(&mut self, tone: Tone, text: impl Into<String>) {
        if self.hud.log.len() == MAX_LOG {
            self.hud.log.pop_front();
        }
        self.hud.log.push_back(LogEntry {
            tone,
            text: text.into(),
        });
    }
}

impl OverlayScene {
    /// Append guide marks; `Clear` drops everything drawn before it.
    pub fn draw(&mut self, commands: &[OverlayCmd]) {
        for command in commands {
            match command {
                OverlayCmd::Clear => self.annotations.clear(),
                mark => self.annotations.push(mark.clone()),
            }
        }
    }

    pub fn clear_ink(&mut self) {
        self.strokes.clear();
        self.ink_display = None;
    }

    fn point_at(&mut self, target: &Target) {
        if let Some(p) = resolve(target, self.seen.as_deref()) {
            self.cursor = Some(p);
        }
    }
}

fn pointer_target(action: &AgentAction, finished: bool) -> Option<&Target> {
    match action {
        AgentAction::Click { target, .. } | AgentAction::Scroll { target, .. } => Some(target),
        AgentAction::Drag { from, to } => Some(if finished { to } else { from }),
        _ => None,
    }
}

/// One plain line per action. Typed text is counted, never shown: it may be a secret.
pub fn describe(action: &AgentAction) -> String {
    let chars = |text: &str| match text.chars().count() {
        1 => "1 character".to_owned(),
        n => format!("{n} characters"),
    };
    match action {
        AgentAction::AxInvoke { action, .. } => match action {
            Some(name) => format!("Use control: {name}"),
            None => "Use control".into(),
        },
        AgentAction::AxSetValue { value, .. } => format!("Fill field with {}", chars(value)),
        AgentAction::Click { count: 2, .. } => "Double-click".into(),
        AgentAction::Click { .. } => "Click".into(),
        AgentAction::Drag { .. } => "Drag".into(),
        AgentAction::Scroll { .. } => "Scroll".into(),
        AgentAction::TypeText { text } => format!("Type {}", chars(text)),
        AgentAction::KeyChord { mods, key } => {
            let mut keys: Vec<String> = mods.iter().map(|m| format!("{m:?}")).collect();
            keys.push(key.clone());
            format!("Press {}", keys.join("+"))
        }
        AgentAction::GuideDraw { .. } => "Mark the screen".into(),
        AgentAction::Wait { ms } => format!("Wait {ms} ms"),
        AgentAction::Done { .. } => "Finish".into(),
    }
}

/// Where a target is on the desktop. Without a snapshot only a global point is known:
/// guessing a display for the others would mark the wrong place.
pub fn resolve(target: &Target, snap: Option<&ScreenSnapshot>) -> Option<GlobalPt> {
    match (target, snap) {
        (Target::Global(p), _) => Some(*p),
        (target, Some(snap)) => locate(target, snap).ok(),
        (_, None) => None,
    }
}

/// A global point relative to a display's top-left corner, on or off that display.
pub fn relative_to(p: GlobalPt, display: &DisplayRect) -> [f32; 2] {
    [(p.x - display.rect.x) as f32, (p.y - display.rect.y) as f32]
}

/// A global point in a display's own coordinates, or `None` if it is on another display.
pub fn global_to_display_local(p: GlobalPt, display: &DisplayRect) -> Option<[f32; 2]> {
    display.rect.contains(p).then(|| relative_to(p, display))
}

pub fn target_to_display_local(
    target: &Target,
    snap: Option<&ScreenSnapshot>,
    display: &DisplayRect,
) -> Option<[f32; 2]> {
    global_to_display_local(resolve(target, snap)?, display)
}

/// The bounds of an accessibility target.
pub fn target_bounds(target: &Target, snap: Option<&ScreenSnapshot>) -> Option<GlobalRect> {
    let Target::AxId(id) = target else {
        return None;
    };
    snap?.tree.get(id)?.bounds
}

/// A stroke being drawn, in one display's local coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeDraft {
    size: [f32; 2],
    frame: [u32; 2],
    t0: u64,
    points: Vec<([f32; 2], u64)>,
}

impl StrokeDraft {
    pub fn begin(display: &DisplayRect, at: [f32; 2], now_ms: u64) -> Self {
        let pixels = |len: f64| (len * display.scale).round().max(1.0) as u32;
        let mut draft = Self {
            size: [display.rect.w as f32, display.rect.h as f32],
            frame: [pixels(display.rect.w), pixels(display.rect.h)],
            t0: now_ms,
            points: Vec::new(),
        };
        draft.push(at, now_ms);
        draft
    }

    /// Add a point, clamped to the display.
    pub fn push(&mut self, at: [f32; 2], now_ms: u64) {
        let at = [
            at[0].clamp(0.0, self.size[0]),
            at[1].clamp(0.0, self.size[1]),
        ];
        if self.points.last().is_none_or(|(last, _)| *last != at) {
            self.points.push((at, now_ms.max(self.t0)));
        }
    }

    pub fn points(&self) -> Vec<[f32; 2]> {
        self.points.iter().map(|(p, _)| *p).collect()
    }

    pub fn finish(self, now_ms: u64) -> Stroke {
        let unit = |v: f32, len: f32| (v / len.max(1.0) * STROKE_SCALE).round() as i32;
        let pts = self
            .points
            .iter()
            .flat_map(|(p, t)| {
                let dt = i32::try_from(t - self.t0).unwrap_or(i32::MAX);
                [unit(p[0], self.size[0]), unit(p[1], self.size[1]), dt]
            })
            .collect();
        Stroke {
            t0: self.t0,
            t1: now_ms.max(self.t0),
            fw: self.frame[0],
            fh: self.frame[1],
            pts,
            extra: Default::default(),
        }
    }
}

/// A finished stroke's points in a display's local coordinates.
pub fn stroke_points(stroke: &Stroke, display: &DisplayRect) -> Vec<[f32; 2]> {
    let (w, h) = (display.rect.w, display.rect.h);
    stroke
        .points()
        .map(|p| [(p.x() * w) as f32, (p.y() * h) as f32])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_brain::config::BrainConfig;
    use kite_core::action::MouseButton;
    use kite_core::coords::NormPt;
    use kite_core::fakes;
    use kite_core::safety::Refusal;
    use kite_core::screen_graph::TileGrid;

    fn ui() -> UiState {
        UiState::new(SettingsDraft::new(&BrainConfig::default()))
    }

    fn stroke() -> Stroke {
        StrokeDraft::begin(&fakes::displays()[1], [1.0, 1.0], 0).finish(5)
    }

    fn drawn_on(display: &str) -> UiMsg {
        UiMsg::StrokeDrawn {
            display: display.into(),
            stroke: stroke(),
        }
    }

    fn click(target: Target) -> AgentAction {
        AgentAction::Click {
            target,
            button: MouseButton::Left,
            count: 1,
        }
    }

    #[test]
    fn global_points_map_onto_a_display_with_a_negative_origin() {
        let [edp, dp] = <[DisplayRect; 2]>::try_from(fakes::displays()).unwrap();
        let p = GlobalPt {
            x: 1920.0,
            y: -210.0,
        };
        assert_eq!(global_to_display_local(p, &dp), Some([0.0, 0.0]));
        assert_eq!(global_to_display_local(p, &edp), None);
        let p = GlobalPt { x: 2020.0, y: 90.0 };
        assert_eq!(global_to_display_local(p, &dp), Some([100.0, 300.0]));
    }

    #[test]
    fn targets_need_a_snapshot_unless_they_are_global() {
        let [edp, dp] = <[DisplayRect; 2]>::try_from(fakes::displays()).unwrap();
        let snap = fakes::snapshot(&mut TileGrid::default());
        let save = Target::AxId(fakes::SAVE.into());
        // SAVE is 200x32 at (2040, 100).
        let center = Some([220.0, 326.0]);
        assert_eq!(target_to_display_local(&save, Some(&snap), &dp), center);
        assert_eq!(target_to_display_local(&save, Some(&snap), &edp), None);
        assert_eq!(target_to_display_local(&save, None, &dp), None);
        let global = Target::Global(GlobalPt { x: 5.0, y: 6.0 });
        assert_eq!(
            target_to_display_local(&global, None, &edp),
            Some([5.0, 6.0])
        );
    }

    #[test]
    fn only_the_pen_captures_the_pointer() {
        let mut ui = ui();
        for mode in [
            RunMode::DryRun,
            RunMode::Guide,
            RunMode::Background,
            RunMode::Drive,
        ] {
            ui.update(UiMsg::SetMode(mode));
            assert!(ui.click_through_for(), "{mode:?}");
        }
        let pen_on = |ui: &mut UiState| {
            ui.update(UiMsg::TogglePen);
            assert!(!ui.click_through_for());
        };
        pen_on(&mut ui);
        ui.update(UiMsg::Escape);
        assert!(ui.click_through_for());

        pen_on(&mut ui);
        ui.update(UiMsg::SetForm(HudForm::Orb));
        assert!(ui.click_through_for());

        pen_on(&mut ui);
        ui.update(drawn_on("DP-1"));
        assert!(matches!(
            ui.update(UiMsg::Submit),
            Some(UserIntent::Run { .. })
        ));
        assert!(ui.click_through_for());

        // A run in progress must never lose the pointer to the canvas.
        ui.update(UiMsg::TogglePen);
        assert!(ui.click_through_for());
    }

    #[test]
    fn ink_round_trips_through_a_stroke() {
        let dp = &fakes::displays()[1];
        let mut draft = StrokeDraft::begin(dp, [192.0, 108.0], 1000);
        draft.push([960.0, 540.0], 1016);
        draft.push([5000.0, -50.0], 1032);
        let stroke = draft.finish(1040);
        assert_eq!((stroke.t0, stroke.t1), (1000, 1040));
        assert_eq!((stroke.fw, stroke.fh), (1920, 1080));
        assert_eq!(stroke.pts, [1000, 1000, 0, 5000, 5000, 16, 10_000, 0, 32]);
        let back = stroke_points(&stroke, dp);
        assert_eq!(back, [[192.0, 108.0], [960.0, 540.0], [1920.0, 0.0]]);
    }

    #[test]
    fn ink_stays_on_one_display_and_is_handed_over_once() {
        let mut ui = ui();
        ui.update(UiMsg::TogglePen);
        ui.update(drawn_on("DP-1"));
        ui.update(drawn_on("eDP-1"));
        assert_eq!(ui.scene.strokes.len(), 1);
        assert_eq!(ui.hud.status.tone, Tone::Error);
        ui.update(drawn_on("DP-1"));
        ui.update(UiMsg::UndoStroke);

        ui.update(UiMsg::SetPrompt(" click this ".into()));
        let Some(UserIntent::Run { request, display }) = ui.update(UiMsg::Submit) else {
            panic!("submit starts a run");
        };
        assert_eq!(request.text, "click this");
        assert_eq!(request.strokes, [stroke()]);
        assert_eq!(display.as_deref(), Some("DP-1"));
        assert!(ui.scene.strokes.is_empty() && ui.hud.prompt.is_empty());
        ui.update(UiMsg::SetPrompt("again".into()));
        assert_eq!(ui.update(UiMsg::Submit), None, "one run at a time");
    }

    #[test]
    fn every_run_event_reaches_the_hud_or_the_scene() {
        let mut ui = ui();
        ui.scene.seen = Some(Arc::new(fakes::snapshot(&mut TileGrid::default())));

        ui.apply_run_event(&RunEvent::Observing);
        assert!(ui.hud.running);
        assert_eq!(ui.hud.status.text, "Looking at the screen");
        ui.apply_run_event(&RunEvent::Thinking);
        assert_eq!(ui.hud.status.text, "Thinking");

        let save = Target::AxId(fakes::SAVE.into());
        ui.apply_run_event(&RunEvent::ActionPlanned(click(save.clone())));
        assert_eq!(
            ui.scene.cursor,
            Some(GlobalPt {
                x: 2140.0,
                y: 116.0
            })
        );
        assert!(ui.hud.log.is_empty(), "a plan is not yet a step");
        let corner = Target::Norm(NormPt::new(0.0, 0.0).unwrap());
        ui.apply_run_event(&RunEvent::ActionExecuted(AgentAction::Drag {
            from: save.clone(),
            to: corner,
        }));
        assert_eq!(
            ui.scene.cursor,
            Some(GlobalPt {
                x: 1920.0,
                y: -210.0
            })
        );
        assert_eq!(ui.hud.log.back().unwrap().text, "Drag");

        let mark = OverlayCmd::Highlight { target: save };
        ui.apply_run_event(&RunEvent::GuideDraw(vec![mark.clone()]));
        ui.apply_run_event(&RunEvent::GuideDraw(vec![mark.clone()]));
        assert_eq!(ui.scene.annotations.len(), 2);
        let redraw = vec![OverlayCmd::Clear, mark];
        ui.apply_run_event(&RunEvent::GuideDraw(redraw));
        assert_eq!(ui.scene.annotations.len(), 1);

        ui.update(UiMsg::SetForm(HudForm::Orb));
        ui.apply_run_event(&RunEvent::CountdownStarted {
            secs: 5,
            reason: "Delete".into(),
        });
        assert_eq!(ui.hud.form, HudForm::Bar, "the banner must be visible");
        ui.update(UiMsg::SetForm(HudForm::Orb));
        assert_eq!(ui.hud.form, HudForm::Bar, "and stay visible");
        assert_eq!(ui.hud.countdown.as_ref().unwrap().secs_left, 5);

        ui.apply_run_event(&RunEvent::Refused(Refusal::WrongProcess));
        assert!(ui.hud.countdown.is_none() && ui.hud.running);
        assert_eq!(ui.hud.log.back().unwrap().tone, Tone::Error);

        ui.apply_run_event(&RunEvent::Done("Saved".into()));
        assert!(!ui.hud.running && ui.scene.cursor.is_none());
        assert_eq!(ui.hud.status.text, "Saved");
        ui.apply_run_event(&RunEvent::Error("No model".into()));
        assert!(!ui.hud.running);
        assert_eq!(ui.hud.status.tone, Tone::Error);
    }

    #[test]
    fn typed_text_is_never_shown() {
        let secret = fakes::FAKE_SECRET;
        let typed = AgentAction::TypeText {
            text: secret.into(),
        };
        let filled = AgentAction::AxSetValue {
            id: fakes::PASSWORD.into(),
            value: secret.into(),
        };
        for action in [typed, filled] {
            let line = describe(&action);
            assert!(line.contains("13 characters") && !line.contains(secret));
        }
    }
}
