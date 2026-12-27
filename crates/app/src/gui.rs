//! The overlay application: turns what the user asks for into runs of the agent.

use crate::stop::StopSwitch;
use crate::voice::{self, Listen};
use crate::{GuiArgs, gate, platform, provider};
use kite_brain::audio::microphones;
use kite_brain::config::{BrainConfig, HotkeyConfig};
use kite_brain::provider::{LlmProvider, cli_models};
use kite_brain::runner::{AgentRequest, AgentRunner, Conversation, RunEvent};
use kite_core::action::RunMode;
use kite_core::annotation::AnnotationBundle;
use kite_core::coords::DisplayRect;
use kite_core::desktop::DesktopOp;
use kite_core::os::{
    Platform, PlatformError, Result as OsResult, ScreenCapture, StopMonitor, WindowOp, WindowQuery,
};
use kite_core::safety::{Answer, Permit, TOO_SOON};
use kite_core::screen_graph::{Frame, ProcessRef, WindowIdentity};
use kite_core::session::Session;
use kite_overlay::state::HudForm;
use kite_overlay::{OverlayApp, OverlayController, UiMsg, UserIntent};
use kite_platform::TakeoverPolicy;
use kite_platform::hotkeys::{Chord, HotkeyEvent, Hotkeys};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

/// Time to let go of the mouse after pressing Run, before touching it stops the run.
const HANDS_OFF: Duration = Duration::from_secs(1);

pub fn run(args: GuiArgs) -> Result<(), Box<dyn Error>> {
    let (config, path) = match args.config {
        Some(path) => (BrainConfig::from_file(&path)?, Some(path)),
        None => (BrainConfig::load()?, BrainConfig::path()),
    };
    let displays = platform(args.fake).capabilities.displays;
    if displays.is_empty() {
        return Err("no display to draw on; `kite doctor` says what is missing".into());
    }
    if !args.fake {
        kite_brain::opencode::prewarm(&config.provider);
    }
    let (app, ui, intents) = OverlayApp::new(&config, displays.clone());
    #[cfg(target_os = "linux")]
    let _shared = share_controls(&ui, args.fake);
    if let Some(package) = args.bundle {
        import(&ui, &displays, &package);
    }
    let allow_after = Arc::new(Mutex::new(None));
    let kite = Kite {
        hotkeys: Arc::new(bind_hotkeys(&ui, &config.hotkeys, allow_after.clone())),
        ui,
        config,
        path,
        displays,
        fake: args.fake,
        stop: StopSwitch::default(),
        answer: AnswerBox::default(),
        allow_after,
        conversation: Conversation::default(),
    };
    thread::spawn(move || kite.serve(intents));
    Ok(app.run()?)
}

/// Until the result is dropped, let apps describe their controls, which most do only on request.
#[cfg(target_os = "linux")]
fn share_controls(
    ui: &OverlayController,
    fake: bool,
) -> Option<kite_platform::linux::SharedControls> {
    if fake {
        return None;
    }
    match kite_platform::linux::SharedControls::turn_on() {
        Ok(Some(shared)) => {
            ui.note("Restart your browser once so Kite can see its controls");
            Some(shared)
        }
        Ok(None) => None,
        Err(e) => {
            ui.fail(format!("Apps will not describe their controls: {e}"));
            None
        }
    }
}

/// One run's answer to a question about a risky action. Every run gets a fresh one so a late
/// click cannot answer the next run's question.
#[derive(Clone, Default)]
struct AnswerBox(Arc<Mutex<Option<Answer>>>);

impl AnswerBox {
    fn say(&self, answer: Answer) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
    }

    fn take(&self) -> Option<Answer> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

struct Kite {
    ui: OverlayController,
    hotkeys: Arc<Option<Hotkeys<Key>>>,
    config: BrainConfig,
    path: Option<PathBuf>,
    displays: Vec<DisplayRect>,
    fake: bool,
    /// The latest run's.
    stop: StopSwitch,
    answer: AnswerBox,
    allow_after: Arc<Mutex<Option<Instant>>>,
    conversation: Conversation,
}

impl Kite {
    fn clear_allow(&self) {
        *self
            .allow_after
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(hotkeys) = self.hotkeys.as_ref() {
            hotkeys.unbind(Key::Allow);
        }
        self.ui.allow_key(None);
    }

    fn begin(&mut self, display: Option<String>) -> Run {
        self.clear_allow();
        self.stop = StopSwitch::default();
        self.answer = AnswerBox::default();
        Run {
            ui: self.ui.clone(),
            hotkeys: self.hotkeys.clone(),
            config: self.config.clone(),
            stop: self.stop.clone(),
            answer: self.answer.clone(),
            allow_after: self.allow_after.clone(),
            display,
            fake: self.fake,
            conversation: self.conversation.clone(),
        }
    }

    /// Nothing here may block: Stop, Cancel and approvals arrive through the same queue.
    fn serve(mut self, intents: Receiver<UserIntent>) {
        let voice = voice::start(self.ui.clone());
        self.listen_always(&voice, false);
        for intent in intents {
            match intent {
                UserIntent::Run { request, display } => {
                    let run = self.begin(display);
                    thread::spawn(move || run.perform(request));
                }
                UserIntent::Stop | UserIntent::CancelCountdown => {
                    self.clear_allow();
                    self.stop.stop();
                }
                UserIntent::AllowAction => {
                    self.clear_allow();
                    self.answer.say(Answer::Yes(Instant::now()));
                }
                UserIntent::DenyAction => {
                    self.clear_allow();
                    self.answer.say(Answer::No);
                }
                UserIntent::Voice(on) => {
                    let _ = voice.send(if on {
                        Listen::Start(self.config.stt.clone(), self.config.microphone.clone())
                    } else {
                        Listen::Stop
                    });
                }
                UserIntent::HandsFree(_) => self.listen_always(&voice, true),
                UserIntent::FindChoices(cli) => {
                    if let Some(tool) = cli {
                        let ui = self.ui.clone();
                        thread::spawn(move || {
                            let found = cli_models(tool).map_err(|e| e.to_string());
                            ui.dispatch(UiMsg::Models(tool, found));
                        });
                    }
                    let ui = self.ui.clone();
                    thread::spawn(move || {
                        let found = microphones().map_err(|e| e.to_string());
                        ui.dispatch(UiMsg::Microphones(found));
                    });
                }
                UserIntent::SaveSettings(config) => {
                    let was_on = self.config.hands_free;
                    self.save(*config);
                    // Also for another microphone or engine.
                    self.listen_always(&voice, was_on);
                }
                UserIntent::Import(package) => import(&self.ui, &self.displays, &package),
                UserIntent::Quit => self.ui.quit(),
            }
        }
    }

    /// Listen all the time, or no longer, as the overlay shows. `was_on`: it may be on now.
    fn listen_always(&self, voice: &Sender<Listen>, was_on: bool) {
        if self.ui.read(|ui| ui.hud.hands_free) {
            let (stt, microphone) = (self.config.stt.clone(), self.config.microphone.clone());
            let _ = voice.send(Listen::Always(stt, microphone));
        } else if was_on {
            let _ = voice.send(Listen::Never);
        }
    }

    fn save(&mut self, config: BrainConfig) {
        let saved = match &self.path {
            Some(path) => config
                .save_changes(&self.config, path)
                .map_err(|e| e.to_string()),
            None => Err("there is no home directory".into()),
        };
        match saved {
            Ok(()) => self.ui.note("Settings saved"),
            Err(e) => self
                .ui
                .fail(format!("Settings are in use but not saved: {e}")),
        }
        self.config = config;
    }
}

/// Read a `.hexannotation` package into the overlay, where the user can see and add to it.
fn import(ui: &OverlayController, displays: &[DisplayRect], package: &Path) {
    let bundle = match AnnotationBundle::read(package) {
        Ok(bundle) => bundle,
        Err(e) => return ui.fail(format!("Cannot open {}: {e}", package.display())),
    };
    let Some(display) = displays.iter().find(|d| d.focused).or(displays.first()) else {
        return;
    };
    ui.dispatch(UiMsg::Imported {
        display: display.name.clone(),
        text: bundle.transcript().unwrap_or_default().to_owned(),
        strokes: bundle.annotation.strokes,
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Open,
    Pen,
    Talk,
    Stop,
    /// Allow a prompted risky action; bound only while asking.
    Allow,
    /// Bare Escape, taken from other apps only while the agent works.
    Escape,
}

fn bind_hotkeys(
    ui: &OverlayController,
    config: &HotkeyConfig,
    allow_after: Arc<Mutex<Option<Instant>>>,
) -> Option<Hotkeys<Key>> {
    let keys = [
        (Key::Open, &config.open, "Open or fold Kite"),
        (Key::Pen, &config.pen, "Draw for Kite"),
        (Key::Talk, &config.talk, "Speak to Kite (hold)"),
        (Key::Stop, &config.stop, "Stop Kite"),
    ];
    let mut chords: Vec<(Key, String)> = keys
        .iter()
        .map(|(key, chord, _)| (*key, (*chord).clone()))
        .collect();
    chords.push((Key::Allow, config.allow.clone()));
    let on_event = {
        let ui = ui.clone();
        move |key, event| hotkey(&ui, &chords, &allow_after, key, event)
    };
    let hotkeys = match Hotkeys::connect(on_event) {
        Ok(hotkeys) => hotkeys,
        Err(e) => {
            ui.fail(format!("No global hotkeys, use the buttons: {e}"));
            return None;
        }
    };
    for (key, chord, description) in keys {
        match chord.parse() {
            Ok(chord) => hotkeys.bind(key, chord, description),
            Err(e) => ui.fail(format!("Hotkey {e}")),
        }
    }
    Some(hotkeys)
}

fn hotkey(
    ui: &OverlayController,
    chords: &[(Key, String)],
    allow_after: &Mutex<Option<Instant>>,
    key: Key,
    event: HotkeyEvent,
) {
    match (key, event) {
        (Key::Open, HotkeyEvent::Pressed) => ui.toggle(),
        (Key::Pen, HotkeyEvent::Pressed) => {
            ui.dispatch(UiMsg::SetForm(HudForm::Bar));
            ui.dispatch(UiMsg::TogglePen);
        }
        (Key::Talk, HotkeyEvent::Pressed) => ui.dispatch(UiMsg::HoldVoice(true)),
        (Key::Talk, HotkeyEvent::Released) => ui.dispatch(UiMsg::HoldVoice(false)),
        (Key::Stop, HotkeyEvent::Pressed) => ui.dispatch(UiMsg::Stop),
        (Key::Allow, HotkeyEvent::Pressed) => {
            let ready = allow_after
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some_and(|at| Instant::now() >= at);
            if ready {
                ui.dispatch(UiMsg::AllowAction);
            }
        }
        (Key::Allow, HotkeyEvent::Bound) => {
            let open = allow_after
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some();
            if open && let Some((_, chord)) = chords.iter().find(|(k, _)| *k == Key::Allow) {
                ui.allow_key(Some(chord.clone()));
            }
        }
        (Key::Allow, HotkeyEvent::Refused(_)) => ui.allow_key(None),
        (Key::Escape, HotkeyEvent::Pressed) => ui.dispatch(UiMsg::Escape),
        (Key::Escape, HotkeyEvent::Bound) => ui.stop_key("Esc", true),
        // Hyprland never gives plain Escape away. The chord still works.
        (Key::Escape, HotkeyEvent::Refused(_)) => ui.stop_key("Esc", false),
        (Key::Stop, HotkeyEvent::Bound) => {
            for (_, chord) in chords.iter().filter(|(k, _)| *k == Key::Stop) {
                ui.stop_key(chord, true);
            }
        }
        (key, HotkeyEvent::Refused(why)) => {
            let chord = chords.iter().find(|(k, _)| *k == key);
            let chord = chord.map_or("", |(_, chord)| chord);
            if key == Key::Stop {
                ui.stop_key(chord, false);
            }
            let why = if why.is_empty() {
                "it may be taken".into()
            } else {
                why
            };
            ui.fail(format!("Hotkey {chord} was refused: {why}"));
        }
        (_, HotkeyEvent::Bound | HotkeyEvent::Released) => {}
    }
}

/// One run of the agent, on a thread of its own because platform backends cannot move
/// between threads.
struct Run {
    ui: OverlayController,
    hotkeys: Arc<Option<Hotkeys<Key>>>,
    config: BrainConfig,
    stop: StopSwitch,
    answer: AnswerBox,
    allow_after: Arc<Mutex<Option<Instant>>>,
    display: Option<String>,
    fake: bool,
    conversation: Conversation,
}

impl Run {
    fn clear_allow(&self) {
        *self
            .allow_after
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(hotkeys) = self.hotkeys.as_ref() {
            hotkeys.unbind(Key::Allow);
        }
        self.ui.allow_key(None);
    }
}

/// Puts the overlay back to idle however the run ends, a panic included.
impl Drop for Run {
    fn drop(&mut self) {
        self.clear_allow();
        if let Some(hotkeys) = self.hotkeys.as_ref() {
            hotkeys.unbind(Key::Escape);
            self.ui.stop_key("Esc", false);
        }
        if thread::panicking() {
            self.ui.fail("Kite's agent crashed");
        }
        self.ui.end_run();
    }
}

impl Run {
    fn perform(self, request: AgentRequest) {
        if let Some(hotkeys) = self.hotkeys.as_ref() {
            hotkeys.bind(Key::Escape, Chord::ESCAPE, "Stop Kite");
        }
        if let Err(e) = self.agent(request) {
            self.ui.fail(e.to_string());
        }
    }

    fn agent(&self, request: AgentRequest) -> Result<(), Box<dyn Error>> {
        let mut platform = platform(self.fake);
        if !self.fake {
            // Moving the mouse takes over from Drive. The other modes leave it to the user.
            platform.stop = kite_platform::arm_stop(TakeoverPolicy::DoubleEscape);
            if request.mode == RunMode::Drive {
                self.ui.note("Starting. Let go of the mouse and keyboard");
                platform.stop = self.hands_off(platform.stop);
            }
        }
        let provider = provider(&self.config, request.mode, self.fake);
        self.run_on(platform, provider, request)
    }

    fn run_on(
        &self,
        mut platform: Platform,
        provider: Box<dyn LlmProvider>,
        mut request: AgentRequest,
    ) -> Result<(), Box<dyn Error>> {
        platform.stop = self.stop.guard(platform.stop);
        platform.capture = Box::new(WithoutKite {
            screen: platform.capture,
            ui: self.ui.clone(),
        });
        if request.mode == RunMode::Background {
            request.bound_app = Some(bind_app(&mut platform)?);
        }
        let gate = gate(request.mode, request.bound_app)?;
        // The user is here to see the countdown and cancel it.
        let config = BrainConfig {
            headless_deny_confirm: false,
            // The fake desktop would spoil the numbers of `kite traces`.
            traces: self.config.traces && !self.fake,
            ..self.config.clone()
        };
        let mut session = Session::new(platform, gate).on_display(self.display.clone());
        let report = |event: RunEvent| {
            if matches!(event, RunEvent::ApprovalAsked { .. }) {
                self.answer.clear();
                *self
                    .allow_after
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + TOO_SOON);
                if let Some(hotkeys) = self.hotkeys.as_ref()
                    && let Ok(chord) = self.config.hotkeys.allow.parse()
                {
                    hotkeys.bind(Key::Allow, chord, "Allow Kite action");
                }
            } else {
                self.clear_allow();
            }
            if let RunEvent::Observed(snapshot) = &event {
                self.ui.see(snapshot.clone());
            }
            self.ui.apply_run_event(&event);
        };
        let answers = self.answer.clone();
        // The runner reports its own errors as events.
        let _ = AgentRunner::new(provider, config)
            .in_conversation(self.conversation.clone())
            .answered_by(Box::new(move || answers.take()))
            .run(&mut session, request, report);
        Ok(())
    }

    /// Wait for the user's hands to leave the mouse, then arm it as a kill switch. If a stop
    /// came first, the old switches stay: they have fired and keep the run stopped.
    fn hands_off(&self, before: Box<dyn StopMonitor>) -> Box<dyn StopMonitor> {
        let mut before = self.stop.guard(before);
        let end = Instant::now() + HANDS_OFF;
        while Instant::now() < end {
            if before.poll().is_some() {
                return before;
            }
            sleep(Duration::from_millis(20));
        }
        // Armed before the last look at the old ones, so no request falls in between.
        let after = kite_platform::arm_stop(TakeoverPolicy::AnyInput);
        if before.poll().is_some() {
            return before;
        }
        after
    }
}

/// The app in front, which Background mode works in from then on.
fn bind_app(platform: &mut Platform) -> Result<ProcessRef, String> {
    let window = platform.capture.window(WindowQuery::Focused);
    match window.map_err(|e| e.to_string())? {
        Some(window) if window.process.pid != std::process::id() => Ok(window.process),
        _ => Err("Background mode works in the app in front. Focus one first".into()),
    }
}

/// Screen capture with Kite's own overlay taken off the screen first. Marks and ink would
/// hide what the model has to see; the user's ink reaches it separately.
struct WithoutKite {
    screen: Box<dyn ScreenCapture>,
    ui: OverlayController,
}

impl ScreenCapture for WithoutKite {
    fn displays(&mut self) -> OsResult<Vec<DisplayRect>> {
        self.screen.displays()
    }

    fn capture(&mut self, display: &DisplayRect) -> OsResult<Frame> {
        let _cleared = self.ui.clear().map_err(PlatformError::Unavailable)?;
        self.screen.capture(display)
    }

    fn window(&mut self, query: WindowQuery) -> OsResult<Option<WindowIdentity>> {
        self.screen.window(query)
    }

    fn covered(
        &mut self,
        window: &WindowIdentity,
        at: kite_core::coords::GlobalPt,
    ) -> OsResult<bool> {
        self.screen.covered(window, at)
    }

    fn focus(&mut self, window: &WindowIdentity) -> OsResult<()> {
        self.screen.focus(window)
    }

    fn runs_kite(&mut self, window: &WindowIdentity) -> bool {
        self.screen.runs_kite(window)
    }

    fn windows(&mut self) -> OsResult<Vec<WindowIdentity>> {
        self.screen.windows()
    }

    fn run(&mut self, permit: Permit<DesktopOp>, stop: &mut dyn StopMonitor) -> OsResult<String> {
        self.screen.run(permit, stop)
    }

    fn switch_to(&mut self, permit: Permit<WindowOp>) -> OsResult<()> {
        self.screen.switch_to(permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_brain::provider::ScriptedFakeProvider;
    use kite_core::action::{AgentAction, Target};
    use kite_core::coords::GlobalPt;
    use kite_core::fakes::{
        self, DELETE, FakeInputInjector, FakeScreenCapture, FakeStopMonitor, SAVE,
    };
    use kite_core::safety::COUNTDOWN_SECS;

    struct Rig {
        ui: OverlayController,
        run: Run,
        input: FakeInputInjector,
        stop: FakeStopMonitor,
        platform: Platform,
        memory: tempfile::TempDir,
        // Nothing shows it, but the overlay's handles need it alive.
        _app: OverlayApp,
    }

    /// An unknown point inside the fake window with no control on it.
    fn blank() -> Target {
        Target::Global(GlobalPt {
            x: 2700.0,
            y: 400.0,
        })
    }

    /// A run whose intents are served by the real application loop, on the fake desktop.
    fn rig() -> Rig {
        let memory = tempfile::tempdir().unwrap();
        let config = BrainConfig {
            memory_dir: memory.path().into(),
            ..BrainConfig::default()
        };
        let (app, ui, intents) = OverlayApp::new(&config, fakes::displays());
        let mut kite = Kite {
            ui: ui.clone(),
            hotkeys: Arc::new(None),
            config,
            path: None,
            displays: fakes::displays(),
            fake: true,
            stop: StopSwitch::default(),
            answer: AnswerBox::default(),
            allow_after: Arc::new(Mutex::new(None)),
            conversation: Conversation::default(),
        };
        // Before the run exists: this must not reach it.
        kite.stop.stop();
        kite.answer.say(Answer::Yes(Instant::now()));
        ui.dispatch(UiMsg::CancelCountdown);
        let run = kite.begin(None);
        thread::spawn(move || kite.serve(intents));
        let input = FakeInputInjector::default();
        let stop = FakeStopMonitor::default();
        let mut platform = fakes::platform();
        platform.input = Box::new(input.clone());
        platform.stop = Box::new(stop.clone());
        Rig {
            ui,
            run,
            input,
            stop,
            platform,
            memory,
            _app: app,
        }
    }

    impl Rig {
        /// Click `target` in Drive, then return how many inputs were injected.
        fn click_target(self, target: Target) -> usize {
            let click = AgentAction::Click {
                target,
                button: Default::default(),
                count: 1,
            };
            let done = AgentAction::Done {
                summary: "clicked".into(),
            };
            let turns = vec![vec![click], vec![done]];
            let provider = Box::new(ScriptedFakeProvider::new(turns));
            let request = AgentRequest {
                text: "go".into(),
                strokes: Vec::new(),
                mode: RunMode::Drive,
                bound_app: None,
                stt_ms: 0,
            };
            self.run.run_on(self.platform, provider, request).unwrap();
            drop((self.run, self.memory));
            assert!(self.ui.read(|ui| !ui.hud.running && !ui.capturing));
            self.input.0.borrow().len()
        }

        fn click(self, id: &str) -> usize {
            self.click_target(Target::AxId(id.into()))
        }
    }

    fn status(ui: &OverlayController) -> String {
        ui.read(|ui| ui.hud.status.text.clone())
    }

    #[test]
    fn a_countdown_nobody_cancels_runs_the_action() {
        let rig = rig();
        let ui = rig.ui.clone();
        assert_eq!(rig.click_target(blank()), 1);
        assert_eq!(status(&ui), "clicked");
    }

    #[test]
    fn cancelling_a_countdown_injects_nothing() {
        for msg in [UiMsg::CancelCountdown, UiMsg::Stop, UiMsg::Escape] {
            let rig = rig();
            let ui = rig.ui.clone();
            let stop = rig.stop.clone();
            let user = thread::spawn({
                let ui = ui.clone();
                move || {
                    while ui.read(|ui| ui.hud.countdown.is_none()) {
                        sleep(Duration::from_millis(5));
                    }
                    ui.dispatch(msg);
                }
            });
            assert_eq!(rig.click_target(blank()), 0);
            user.join().unwrap();
            assert!(stop.0.borrow().ignored < 5, "it waited on");
            assert_eq!(status(&ui), "Stopped by you");
        }
    }

    /// Presses Cancel during the final look at the screen, once the countdown is over.
    struct CancelLate {
        screen: FakeScreenCapture,
        ui: OverlayController,
        stop: StopSwitch,
        since: Option<Instant>,
    }

    impl ScreenCapture for CancelLate {
        fn displays(&mut self) -> OsResult<Vec<DisplayRect>> {
            self.screen.displays()
        }
        fn window(&mut self, query: WindowQuery) -> OsResult<Option<WindowIdentity>> {
            self.screen.window(query)
        }
        fn covered(&mut self, window: &WindowIdentity, at: GlobalPt) -> OsResult<bool> {
            self.screen.covered(window, at)
        }
        fn focus(&mut self, window: &WindowIdentity) -> OsResult<()> {
            self.screen.focus(window)
        }
        fn capture(&mut self, display: &DisplayRect) -> OsResult<Frame> {
            if self.ui.read(|ui| ui.hud.countdown.is_some()) {
                let since = self.since.expect("an earlier capture");
                assert!(since.elapsed() >= Duration::from_secs(COUNTDOWN_SECS));
                self.ui.dispatch(UiMsg::CancelCountdown);
                let mut stop = self.stop.guard(fakes::platform().stop);
                while stop.poll().is_none() {
                    sleep(Duration::from_millis(1));
                }
            } else {
                self.since = Some(Instant::now());
            }
            self.screen.capture(display)
        }
    }

    #[test]
    fn cancelling_at_the_last_moment_injects_nothing() {
        let mut rig = rig();
        rig.platform.capture = Box::new(CancelLate {
            screen: FakeScreenCapture::default(),
            ui: rig.ui.clone(),
            stop: rig.run.stop.clone(),
            since: None,
        });
        let ui = rig.ui.clone();
        assert_eq!(rig.click_target(blank()), 0);
        assert_eq!(status(&ui), "Stopped by you");
    }

    #[test]
    fn approving_after_the_first_moment_runs_the_action() {
        let rig = rig();
        let ui = rig.ui.clone();
        let answer = rig.run.answer.clone();
        let user = thread::spawn({
            let ui = ui.clone();
            move || {
                while ui.read(|ui| ui.hud.countdown.is_none()) {
                    sleep(Duration::from_millis(5));
                }
                // Too early: the gate must ignore this yes and wait for a later one.
                answer.say(Answer::Yes(Instant::now()));
                sleep(TOO_SOON + Duration::from_millis(50));
                ui.dispatch(UiMsg::AllowAction);
            }
        });
        assert_eq!(rig.click(DELETE), 1);
        user.join().unwrap();
        assert_eq!(status(&ui), "clicked");
    }

    #[test]
    fn denying_or_stopping_an_approval_prompt_injects_nothing() {
        for msg in [UiMsg::DenyAction, UiMsg::Stop, UiMsg::Escape] {
            let rig = rig();
            let ui = rig.ui.clone();
            let is_deny = msg == UiMsg::DenyAction;
            let user = thread::spawn({
                let ui = ui.clone();
                move || {
                    while ui.read(|ui| ui.hud.countdown.is_none()) {
                        sleep(Duration::from_millis(5));
                    }
                    ui.dispatch(msg);
                }
            });
            assert_eq!(rig.click(DELETE), 0);
            user.join().unwrap();
            if is_deny {
                assert!(
                    ui.read(|ui| ui
                        .hud
                        .log
                        .iter()
                        .any(|e| e.text.contains("did not say yes"))),
                    "expected denial in log"
                );
            } else {
                assert_eq!(status(&ui), "Stopped by you");
            }
        }
    }

    #[test]
    fn a_yes_without_a_run_does_not_approve_the_next_one() {
        let rig = rig();
        assert_eq!(rig.run.answer.take(), None);
        // Even a stale yes placed on this run's box before ApprovalAsked is cleared.
        rig.run.answer.say(Answer::Yes(Instant::now() + TOO_SOON));
        let ui = rig.ui.clone();
        let user = thread::spawn({
            let ui = ui.clone();
            move || {
                while ui.read(|ui| ui.hud.countdown.is_none()) {
                    sleep(Duration::from_millis(5));
                }
                sleep(Duration::from_millis(50));
                ui.dispatch(UiMsg::DenyAction);
            }
        });
        assert_eq!(rig.click(DELETE), 0);
        user.join().unwrap();
        assert!(
            ui.read(|ui| ui
                .hud
                .log
                .iter()
                .any(|e| e.text.contains("did not say yes"))),
            "expected denial in log"
        );
    }

    #[test]
    fn a_cancel_without_a_run_does_not_reach_the_next_one() {
        // `rig` cancels before the run begins.
        assert_eq!(rig().click(SAVE), 1);
    }

    #[test]
    fn the_countdown_offers_only_keys_the_compositor_granted() {
        let (_app, ui, intents) = OverlayApp::new(&BrainConfig::default(), fakes::displays());
        let chords = [
            (Key::Stop, "Super+Alt+Escape".to_owned()),
            (Key::Allow, "Super+Alt+Y".to_owned()),
        ];
        let allow_after = Mutex::new(None);
        let offered = |key, event| {
            hotkey(&ui, &chords, &allow_after, key, event);
            ui.read(|ui| ui.stop_keys.last().cloned())
        };
        let no = || HotkeyEvent::Refused(String::new());
        assert_eq!(offered(Key::Escape, no()), None);
        let chord = Some("Super+Alt+Escape".to_owned());
        assert_eq!(offered(Key::Stop, HotkeyEvent::Bound), chord);
        assert_eq!(offered(Key::Escape, HotkeyEvent::Bound), Some("Esc".into()));
        assert_eq!(offered(Key::Escape, no()), chord);
        assert_eq!(offered(Key::Stop, no()), None);

        // Allow hotkey ignores a late Bound event after a prompt closed, displays once bound
        // during a question, and obeys TOO_SOON before dispatching AllowAction.
        hotkey(&ui, &chords, &allow_after, Key::Allow, HotkeyEvent::Bound);
        assert_eq!(ui.read(|ui| ui.allow_key.clone()), None);
        ui.apply_run_event(&RunEvent::ApprovalAsked {
            secs: 60,
            reason: "Delete".into(),
        });
        *allow_after.lock().unwrap() = Some(Instant::now() + TOO_SOON);
        hotkey(&ui, &chords, &allow_after, Key::Allow, HotkeyEvent::Bound);
        assert_eq!(
            ui.read(|ui| ui.allow_key.clone()).as_deref(),
            Some("Super+Alt+Y")
        );
        hotkey(&ui, &chords, &allow_after, Key::Allow, HotkeyEvent::Pressed);
        assert!(intents.try_recv().is_err());
        assert!(ui.read(|ui| ui.hud.countdown.is_some()));

        *allow_after.lock().unwrap() = Some(Instant::now());
        hotkey(&ui, &chords, &allow_after, Key::Allow, HotkeyEvent::Pressed);
        assert_eq!(intents.try_recv(), Ok(UserIntent::AllowAction));
        hotkey(&ui, &chords, &allow_after, Key::Allow, no());
        assert_eq!(ui.read(|ui| ui.allow_key.clone()), None);
    }

    /// Fails every capture, after checking that Kite is off the screen for it.
    struct Failing(OverlayController);

    impl ScreenCapture for Failing {
        fn displays(&mut self) -> OsResult<Vec<DisplayRect>> {
            Ok(fakes::displays())
        }
        fn window(&mut self, _: WindowQuery) -> OsResult<Option<WindowIdentity>> {
            Ok(Some(fakes::window()))
        }
        fn covered(&mut self, _: &WindowIdentity, _: GlobalPt) -> OsResult<bool> {
            Ok(false)
        }
        fn capture(&mut self, _: &DisplayRect) -> OsResult<Frame> {
            assert!(self.0.read(|ui| ui.capturing));
            Err(PlatformError::Timeout("grim".into()))
        }
    }

    #[test]
    fn the_overlay_comes_back_after_a_failed_capture() {
        let mut rig = rig();
        rig.platform.capture = Box::new(Failing(rig.ui.clone()));
        let ui = rig.ui.clone();
        // `click` checks that nothing is left hidden.
        assert_eq!(rig.click(SAVE), 0);
        assert_eq!(status(&ui), "grim timed out");
    }

    #[test]
    fn an_annotation_opens_as_ink_and_words() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("note.hexannotation");
        let displays = fakes::displays();
        let stroke = kite_core::annotation::Stroke {
            t0: 0,
            t1: 9,
            fw: 1920,
            fh: 1080,
            pts: vec![1000, 2000, 0, 5000, 6000, 9],
            extra: Default::default(),
        };
        AnnotationBundle::new("id", 0, 9, &displays[1], "click save", vec![stroke.clone()])
            .write(&package)
            .unwrap();
        let (_app, ui, _intents) = OverlayApp::new(&BrainConfig::default(), displays.clone());
        import(&ui, &displays, &package);
        ui.read(|ui| {
            assert_eq!(ui.scene.strokes, [stroke]);
            assert_eq!(ui.scene.ink_display.as_deref(), Some("DP-1"));
            assert_eq!(ui.hud.prompt, "click save");
        });
        import(&ui, &displays, dir.path());
        assert!(status(&ui).starts_with("Cannot open"));
    }
}
