//! Shared state and the native surfaces that show it.

use crate::canvas::{self, CanvasView};
use crate::draft::SettingsDraft;
use crate::hud::{self, HudView};
use crate::settings::{self, SettingsView};
use crate::state::{HudForm, Tone, UiMsg, UiState, UserIntent, relative_to};
use kite_brain::config::{BrainConfig, Position};
use kite_brain::runner::RunEvent;
use kite_core::coords::{DisplayRect, GlobalPt};
use kite_core::screen_graph::ScreenSnapshot;
use rune::{
    Align, App, AppHandle, AppSpec, CloseResponse, Display, DisplayTarget, KeyPolicy, Live,
    OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec,
    RunOptions, ScreenEdge, WindowSpec, el,
};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a cleared frame may take to reach the screen.
const CLEAR_TIMEOUT: Duration = Duration::from_secs(1);

/// A panic elsewhere must not take the Stop and Cancel buttons down with it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub(crate) struct Hub(Arc<Shared>);

impl std::ops::Deref for Hub {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.0
    }
}

pub(crate) struct Shared {
    pub(crate) ui: Mutex<UiState>,
    /// Each display with the agent pointer's position on it. Moving the pointer writes the
    /// `Live` value, which redraws without rebuilding the view.
    displays: Vec<(DisplayRect, Live<[f32; 2]>)>,
    intents: Sender<UserIntent>,
    surfaces: Mutex<Option<Surfaces>>,
}

impl Hub {
    pub(crate) fn new(
        config: &BrainConfig,
        displays: Vec<DisplayRect>,
    ) -> (Self, Receiver<UserIntent>) {
        let (intents, receiver) = channel();
        let shared = Shared {
            ui: Mutex::new(UiState::new(SettingsDraft::new(config))),
            displays: displays
                .into_iter()
                .map(|d| (d, Live::new([0.0, 0.0])))
                .collect(),
            intents,
            surfaces: Mutex::new(None),
        };
        (Self(Arc::new(shared)), receiver)
    }

    pub(crate) fn cursor_on(&self, display: &str) -> Live<[f32; 2]> {
        self.displays
            .iter()
            .find(|(d, _)| d.name == display)
            .map_or_else(|| Live::new([0.0, 0.0]), |(_, cursor)| cursor.clone())
    }

    pub(crate) fn dispatch(&self, msg: UiMsg) {
        self.act(|ui| ui.update(msg));
    }

    fn act(&self, f: impl FnOnce(&mut UiState) -> Option<UserIntent>) {
        if let Some(intent) = self.change(f) {
            // The application may already have stopped listening while shutting down.
            let _ = self.intents.send(intent);
        }
    }

    /// Change the state, then bring every surface up to date.
    pub(crate) fn change<R>(&self, f: impl FnOnce(&mut UiState) -> R) -> R {
        let result = {
            let mut ui = lock(&self.ui);
            let result = f(&mut ui);
            self.place_cursor(ui.scene.cursor);
            result
        };
        self.sync();
        result
    }

    /// Put the pointer on its display and return that display's index.
    fn place_cursor(&self, at: Option<GlobalPt>) -> Option<usize> {
        let at = at?;
        let index = self
            .displays
            .iter()
            .position(|(d, _)| d.rect.contains(at))?;
        let (display, cursor) = &self.displays[index];
        cursor.set(relative_to(at, display));
        Some(index)
    }

    fn move_cursor(&self, to: GlobalPt) {
        let changed_display = {
            let mut ui = lock(&self.ui);
            let from = ui.scene.cursor.replace(to);
            let on = |p| self.displays.iter().position(|(d, _)| d.rect.contains(p));
            from.and_then(on) != self.place_cursor(Some(to))
        };
        if changed_display {
            self.sync();
        }
    }

    /// The flags are read under the surfaces lock, so when two threads change the state at
    /// once the last sync still applies the latest flags.
    fn sync(&self) {
        if let Some(surfaces) = lock(&self.surfaces).as_mut() {
            let flags = Flags::of(&lock(&self.ui));
            surfaces.apply(flags);
        }
    }
}

/// The parts of the state that native surfaces, rather than views, act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Flags {
    click_through: bool,
    settings_open: bool,
    /// Keystrokes must reach the app below: the agent is driving it, or the bar is folded.
    keys_released: bool,
    position: Position,
}

impl Flags {
    pub(crate) fn of(ui: &UiState) -> Self {
        Self {
            click_through: ui.click_through_for(),
            settings_open: ui.settings_open,
            keys_released: ui.hud.running || ui.hud.form == HudForm::Orb,
            position: ui.settings.position,
        }
    }
}

struct Surfaces {
    canvases: Vec<OverlayHandle<CanvasView>>,
    hud: OverlayHandle<HudView>,
    settings: AppHandle<SettingsView>,
    applied: Flags,
}

/// Compositors keep this clear of the space that bars reserve.
fn at_edge(position: Position) -> OverlayPlacement {
    OverlayPlacement::Edge {
        edge: match position {
            Position::Bottom => ScreenEdge::Bottom,
            Position::Top => ScreenEdge::Top,
        },
        margin: 0.0,
        align: Align::Center,
        inset: 0.0,
    }
}

fn canvas_input(click_through: bool) -> OverlayInput {
    if click_through {
        OverlayInput::None
    } else {
        OverlayInput::All
    }
}

impl Surfaces {
    /// Report to `done` when each surface's next frame is on screen, or that it never will be.
    fn after_presented(&self, done: &Sender<bool>) -> usize {
        fn watch<S: 'static>(surface: &OverlayHandle<S>, done: Sender<bool>) {
            // From inside the update, so an earlier frame still on its way cannot count.
            surface.update(move |_, tx| {
                tx.after_presented(move |_: &mut S, outcome, _| {
                    let _ = done.send(outcome.is_presented());
                });
            });
        }
        for canvas in &self.canvases {
            watch(canvas, done.clone());
        }
        watch(&self.hud, done.clone());
        self.canvases.len() + 1
    }

    fn apply(&mut self, flags: Flags) {
        let before = std::mem::replace(&mut self.applied, flags);
        for canvas in &self.canvases {
            if flags.click_through != before.click_through {
                canvas.set_input(canvas_input(flags.click_through));
            }
            if flags.keys_released && !before.keys_released {
                canvas.release_keys();
            }
            canvas.update(|_, _| {});
        }
        if flags.position != before.position {
            self.hud.set_placement(Some(at_edge(flags.position)));
        }
        match (before.keys_released, flags.keys_released) {
            (false, true) => self.hud.release_keys(),
            // Without this, clicking the text field would leave the keys with the app below.
            (true, false) => self.hud.request_keys(),
            _ => {}
        }
        self.hud.update(|_, _| {});
        match (before.settings_open, flags.settings_open) {
            (false, true) => {
                self.settings.update(|s, _| s.reload());
                self.settings.open();
            }
            (true, false) => self.settings.hide(),
            // The lists of microphones and models arrive while the window is open.
            (true, true) => self.settings.update(|_, _| {}),
            _ => {}
        }
    }
}

/// Drives the overlay from any thread.
#[derive(Clone)]
pub struct OverlayController {
    hub: Hub,
    app: AppHandle<()>,
}

impl OverlayController {
    /// Do what the user would do by hand, such as from a global hotkey or a transcript.
    pub fn dispatch(&self, msg: UiMsg) {
        self.hub.dispatch(msg);
    }

    pub fn apply_run_event(&self, event: &RunEvent) {
        self.hub.change(|ui| ui.apply_run_event(event));
    }

    /// Record what the agent is looking at. `RunEvent`s name controls and normalised points
    /// that only this snapshot can place, so call it before the events that follow it.
    pub fn see(&self, snapshot: Arc<ScreenSnapshot>) {
        self.hub.change(|ui| ui.scene.seen = Some(snapshot));
    }

    /// Move the agent's pointer. Cheap enough to call at the display's refresh rate.
    pub fn move_cursor(&self, to: GlobalPt) {
        self.hub.move_cursor(to);
    }

    /// The run is over, however it ended. Another may follow at once.
    pub fn end_run(&self) {
        self.hub.act(UiState::end_run);
    }

    /// Fold the command bar, or open it ready to type.
    pub fn toggle(&self) {
        if self.read(|ui| ui.hud.form) == HudForm::Bar {
            return self.dispatch(UiMsg::SetForm(HudForm::Orb));
        }
        self.dispatch(UiMsg::SetForm(HudForm::Bar));
        if let Some(surfaces) = lock(&self.hub.surfaces).as_ref()
            && !surfaces.applied.keys_released
        {
            surfaces.hud.request_keys();
            surfaces
                .hud
                .update(|_, tx| tx.focus_when_shown("prompt", false));
        }
    }

    /// Say whether the global key `name` stops the agent now, so the countdown can offer it.
    pub fn stop_key(&self, name: &str, works: bool) {
        self.hub.change(|ui| {
            ui.stop_keys.retain(|key| key != name);
            if works {
                ui.stop_keys.push(name.into());
            }
        });
    }

    /// Name the global key that allows the open approval prompt, if the compositor bound it.
    pub fn allow_key(&self, name: Option<String>) {
        self.hub.change(|ui| ui.allow_key = name);
    }

    pub fn note(&self, text: impl Into<String>) {
        self.hub.change(|ui| ui.set_status(Tone::Normal, text));
    }

    /// Show a problem outside a run.
    pub fn fail(&self, text: impl Into<String>) {
        self.hub.change(|ui| ui.fail(text));
    }

    /// Take everything Kite draws off the screen until the result is dropped. Returns once
    /// the empty frames are being shown, or fails if that cannot be confirmed. Wayland has no
    /// way to leave a surface out of a screenshot.
    pub fn clear(&self) -> Result<Cleared, String> {
        let cleared = Cleared(self.hub.clone());
        self.hub.change(|ui| ui.capturing = true);
        let (done, shown) = channel();
        let waiting = lock(&self.hub.surfaces)
            .as_ref()
            .map_or(0, |surfaces| surfaces.after_presented(&done));
        let deadline = Instant::now() + CLEAR_TIMEOUT;
        for _ in 0..waiting {
            let left = deadline.saturating_duration_since(Instant::now());
            if shown.recv_timeout(left) != Ok(true) {
                return Err("Kite could not clear its overlay for the screenshot".into());
            }
        }
        Ok(cleared)
    }

    pub fn read<R>(&self, f: impl FnOnce(&UiState) -> R) -> R {
        f(&lock(&self.hub.ui))
    }

    pub fn quit(&self) {
        self.app.quit();
    }
}

/// Kite's overlay is off the screen while this lives.
pub struct Cleared(Hub);

impl Drop for Cleared {
    fn drop(&mut self) {
        self.0.change(|ui| ui.capturing = false);
    }
}

/// The overlay's native surfaces, not yet on screen.
pub struct OverlayApp {
    app: App<()>,
    hub: Hub,
}

impl OverlayApp {
    /// `displays` are the platform backend's, whose coordinates the agent uses. Displays
    /// plugged in later get no canvas until the application restarts.
    pub fn new(
        config: &BrainConfig,
        displays: Vec<DisplayRect>,
    ) -> (Self, OverlayController, Receiver<UserIntent>) {
        let (hub, intents) = Hub::new(config, displays);
        // Overlays need an app to live in; this one never shows its own window.
        let app = App::new(AppSpec::new("Kite", (1.0, 1.0), || (), |(), _| el())).windowless();
        let controller = OverlayController {
            hub: hub.clone(),
            app: app.handle(),
        };
        (Self { app, hub }, controller, intents)
    }

    /// Show the overlay and block until [`OverlayController::quit`]. Call it on the main
    /// thread.
    pub fn run(self) -> Result<(), String> {
        // Rune would read the process arguments, which belong to the application.
        let Self { app, hub } = self;
        let mut app = app.args([]);
        rune::try_run_windows_with(RunOptions { accessory: true }, move |native| {
            attach(&mut app, &hub, native);
            [WindowSpec::from_app("kite", app)]
        })
    }
}

fn attach(app: &mut App<()>, hub: &Hub, native: &[Display]) {
    let flags = Flags::of(&lock(&hub.ui));
    let mut canvases = Vec::new();
    let mut hud_display = DisplayTarget::Primary;
    for (display, _) in &hub.displays {
        let Some(id) = matching(display, native).and_then(|d| d.id.clone()) else {
            let text = format!("Cannot draw on {}", display.name);
            lock(&hub.ui).log(Tone::Error, text);
            continue;
        };
        if display.focused {
            hud_display = DisplayTarget::Id(id.clone());
        }
        let size = (display.rect.w as f32, display.rect.h as f32);
        let spec = OverlaySpec::new("kite-canvas", size, canvas::view).options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: DisplayTarget::Id(id),
            input: canvas_input(flags.click_through),
            keys: KeyPolicy::OnDemand,
            exclude_from_capture: true,
            ..Default::default()
        });
        canvases.push(app.overlay(spec, CanvasView::new(hub.clone(), display.clone())));
    }
    let spec = OverlaySpec::new("kite-hud", hud::SURFACE, hud::view)
        .options(OverlayOptions {
            placement: Some(at_edge(flags.position)),
            display: hud_display,
            level: OverlayLevel::AboveOverlays,
            input: OverlayInput::Regions,
            keys: KeyPolicy::OnDemand,
            exclude_from_capture: true,
            ..Default::default()
        })
        .poll(hud::poll);
    let hud = app.overlay(spec, HudView::new(hub.clone()));
    let (settings, _) = app.window(WindowSpec::from_app("settings", settings_app(hub.clone())));
    // Wayland has no levels within a layer: the compositor stacks in creation order, so the
    // HUD goes last to stay reachable above a canvas that is capturing ink.
    for canvas in &canvases {
        canvas.show();
    }
    hud.show();
    *lock(&hub.surfaces) = Some(Surfaces {
        canvases,
        hud,
        settings,
        applied: flags,
    });
    // Apply anything the application did before the surfaces existed.
    hub.sync();
}

fn settings_app(hub: Hub) -> App<SettingsView> {
    let spec = AppSpec::without_init("Kite Settings", settings::WINDOW, settings::view);
    App::new_with(spec, move || SettingsView::new(hub))
        .windowless()
        .on_close_request(|s, _| {
            s.close();
            CloseResponse::Close
        })
}

/// The native display Kite's coordinates call `display`: same connector name, or else same
/// position on platforms that name displays differently.
fn matching<'a>(display: &DisplayRect, native: &'a [Display]) -> Option<&'a Display> {
    let position = (display.rect.x as i32, display.rect.y as i32);
    native
        .iter()
        .find(|n| n.name.as_deref() == Some(display.name.as_str()))
        .or_else(|| native.iter().find(|n| n.position == position))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_core::fakes;

    fn native(name: &str, position: (i32, i32)) -> Display {
        Display {
            id: None,
            name: Some(name.into()),
            position,
            size: (1920, 1080),
            scale: 1.0,
            primary: false,
        }
    }

    #[test]
    fn displays_match_by_name_and_then_by_position() {
        let [edp, dp] = [&fakes::displays()[0], &fakes::displays()[1]];
        let swapped = [native("DP-1", (0, 0)), native("eDP-1", (1920, -210))];
        assert_eq!(matching(dp, &swapped), Some(&swapped[0]));
        let renamed = [native("Dell", (1920, -210)), native("Built-in", (0, 0))];
        assert_eq!(matching(dp, &renamed), Some(&renamed[0]));
        assert_eq!(matching(edp, &renamed[..1]), None);
    }

    /// Builds the real surfaces in process; nothing reaches a display server.
    #[test]
    fn surfaces_cover_known_displays_and_follow_the_state() {
        let mut displays = fakes::displays();
        displays[0].name = "unplugged".into();
        displays[0].rect.x = -9999.0;
        let (OverlayApp { mut app, hub }, ui, _intents) =
            OverlayApp::new(&BrainConfig::default(), displays);
        let found = Display {
            id: Some(rune::DisplayId::from_raw(1)),
            ..native("DP-1", (1920, -210))
        };
        // The application may act before the surfaces exist.
        ui.dispatch(UiMsg::TogglePen);
        attach(&mut app, &hub, &[found]);
        let applied = || lock(&hub.surfaces).as_ref().map(|s| s.applied);
        assert_eq!(lock(&hub.surfaces).as_ref().unwrap().canvases.len(), 1);
        assert_eq!(ui.read(|ui| ui.hud.log.len()), 1);
        assert!(!applied().unwrap().click_through);
        ui.dispatch(UiMsg::Escape);
        assert!(applied().unwrap().click_through);
        ui.dispatch(UiMsg::OpenSettings);
        assert!(applied().unwrap().settings_open);
    }

    #[test]
    fn the_pointer_follows_the_agent_onto_the_right_display() {
        let (hub, _intents) = Hub::new(&BrainConfig::default(), fakes::displays());
        hub.move_cursor(GlobalPt {
            x: 1930.0,
            y: -200.0,
        });
        assert_eq!(hub.cursor_on("DP-1").get(), [10.0, 10.0]);
        assert_eq!(hub.cursor_on("eDP-1").get(), [0.0, 0.0]);
    }

    #[test]
    fn keys_go_to_the_agents_app_throughout_a_run() {
        let mut ui = UiState::new(SettingsDraft::new(&BrainConfig::default()));
        assert!(!Flags::of(&ui).keys_released);
        ui.apply_run_event(&RunEvent::Thinking);
        assert!(Flags::of(&ui).keys_released);
        ui.apply_run_event(&RunEvent::CountdownStarted {
            secs: 5,
            reason: "Unknown".into(),
            input_stops: false,
        });
        assert!(Flags::of(&ui).keys_released);
        ui.apply_run_event(&RunEvent::ApprovalAsked {
            secs: 60,
            reason: "Delete".into(),
        });
        assert!(Flags::of(&ui).keys_released);
        assert_eq!(ui.end_run(), None);
        assert!(!Flags::of(&ui).keys_released);
    }
}
