//! Rune-free UI state: one reducer for user input ([`UiState::update`]) and one for
//! agent progress ([`UiState::apply_run_event`]), plus display-local geometry.

use kite_brain::config::{CliTool, Microphone};
use kite_brain::runner::{AgentRequest, RunEvent};
use kite_core::action::{AgentAction, OverlayCmd, RunMode, Target};
use kite_core::annotation::Stroke;
use kite_core::coords::{DisplayRect, GlobalPt, GlobalRect};
use kite_core::safety::{Refusal, locate};
use kite_core::screen_graph::ScreenSnapshot;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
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
    /// What the user asked or said.
    You,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub tone: Tone,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Voice {
    #[default]
    Off,
    Listening,
    /// Recording is over and its words are on their way.
    Transcribing,
}

/// The last words recognised from speech. Empty once a typed request follows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// Tells one from the next, so each is shown for its own time.
    pub id: u64,
    pub words: String,
}

/// How the last run ended, in Kite's words, or a problem outside a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// Tells one from the next, so each is shown for its own time.
    pub id: u64,
    pub tone: Tone,
    pub text: String,
}

/// What a pending safety prompt is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// Kite cannot tell what this touches: runs after the countdown unless cancelled.
    Countdown { input_stops: bool },
    /// Risky action: runs only if the user explicitly says yes before time runs out.
    Approval,
}

/// A safety prompt waiting out its countdown or for the user's yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountdownBanner {
    /// Tells one prompt from the next, so each starts its own clock.
    pub id: u64,
    pub secs_left: u64,
    pub reason: String,
    pub kind: PromptKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HudState {
    pub form: HudForm,
    pub mode: RunMode,
    pub prompt: String,
    pub pen_active: bool,
    pub voice: Voice,
    /// Listening all the time. What is said runs without touching anything.
    pub hands_free: bool,
    pub heard: Heard,
    pub reply: Option<Reply>,
    /// From Run until the application reports the end with [`UiState::end_run`].
    pub running: bool,
    /// The user ended the run, which is still winding down.
    stopped: bool,
    /// The last thing said hands-free during the run, for when it is over.
    next: Option<Speech>,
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
            voice: Voice::Off,
            hands_free: false,
            heard: Heard::default(),
            reply: None,
            running: false,
            stopped: false,
            next: None,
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
    /// The microphones to choose from, or why they are unknown. None until the first answer.
    pub microphones: Option<Result<Vec<Microphone>, String>>,
    /// The models each CLI offers, or why they are unknown. Without an entry until it answers.
    pub models: BTreeMap<CliTool, Result<Vec<String>, String>>,
    /// Everything is drawn fully transparent, so a screenshot does not contain Kite.
    pub capturing: bool,
    /// Global keys that stop the agent right now, the easiest last. The countdown names one,
    /// so a key that does not work must not be in here.
    pub stop_keys: Vec<String>,
    /// Global key bound to allow a risky action while a question is open.
    pub allow_key: Option<String>,
    countdowns: u64,
    replies: u64,
}

/// Words the user said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speech {
    pub words: String,
    /// How long the transcription took.
    pub ms: u64,
}

/// Something the user did.
#[derive(Clone, Debug, PartialEq)]
pub enum UiMsg {
    SetForm(HudForm),
    SetMode(RunMode),
    SetPrompt(String),
    ToggleLog,
    /// Take Kite's reply down.
    DismissReply,
    ToggleVoice,
    /// Push-to-talk: listen while held.
    HoldVoice(bool),
    /// Recognised speech: listening is over, and the prompt with these words runs.
    Transcript(Speech),
    /// Listening is over without any words, and why.
    VoiceFailed(String),
    /// Hands-free: someone spoke, and the words are on their way.
    Spoke,
    /// Hands-free: the words, or why there are none. Listening goes on.
    Heard(Result<Speech, String>),
    TogglePen,
    StrokeDrawn {
        display: String,
        stroke: Stroke,
    },
    UndoStroke,
    /// Remove the user's ink and the agent's marks.
    ClearInk,
    /// Load a `.hexannotation` package.
    Import(PathBuf),
    /// A package's ink and words. `display` is where the ink goes when there is none yet.
    Imported {
        display: String,
        strokes: Vec<Stroke>,
        text: String,
    },
    Submit,
    Stop,
    Escape,
    CountdownTick {
        secs_left: u64,
    },
    CancelCountdown,
    AllowAction,
    DenyAction,
    OpenSettings,
    CloseSettings,
    /// Settings now shows this CLI's models.
    ShowModels(CliTool),
    /// Answers to [`UserIntent::FindChoices`].
    Models(CliTool, Result<Vec<String>, String>),
    Microphones(Result<Vec<Microphone>, String>),
    Quit,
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
    /// Start or stop listening all the time.
    HandsFree(bool),
    CancelCountdown,
    /// Read a `.hexannotation` package and answer with [`UiMsg::Imported`].
    Import(PathBuf),
    /// The user explicitly said yes to a risky action.
    AllowAction,
    /// The user said no to a risky action.
    DenyAction,
    /// List what Settings offers: answer with [`UiMsg::Microphones`] and, for a CLI, with
    /// [`UiMsg::Models`].
    FindChoices(Option<CliTool>),
    SaveSettings(Box<kite_brain::config::BrainConfig>),
    Quit,
}

impl UiState {
    pub fn new(settings: SettingsDraft) -> Self {
        let mut hud = HudState::default();
        hud.set_hands_free(settings.listens_always());
        Self {
            hud,
            scene: OverlayScene::default(),
            settings,
            settings_open: false,
            microphones: None,
            models: BTreeMap::new(),
            capturing: false,
            stop_keys: Vec::new(),
            allow_key: None,
            countdowns: 0,
            replies: 0,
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
            UiMsg::SetForm(form) => {
                hud.form = form;
                hud.pen_active &= form == HudForm::Bar;
            }
            UiMsg::SetMode(_) if hud.running => {}
            UiMsg::SetMode(mode) => hud.mode = mode,
            UiMsg::SetPrompt(prompt) => hud.prompt = prompt,
            UiMsg::ToggleLog => hud.log_open = !hud.log_open,
            UiMsg::DismissReply => hud.reply = None,
            UiMsg::ToggleVoice
                if hud.hands_free
                    || (hud.voice == Voice::Off && self.settings.listens_always()) =>
            {
                let on = !hud.hands_free;
                hud.set_hands_free(on);
                self.set_status(Tone::Normal, if on { "Listening" } else { "Not listening" });
                return Some(UserIntent::HandsFree(on));
            }
            UiMsg::ToggleVoice => return self.listen(self.hud.voice == Voice::Off),
            UiMsg::HoldVoice(_) if hud.hands_free => {}
            UiMsg::HoldVoice(held) => return self.listen(held),
            UiMsg::Transcript(Speech { words, ms }) => {
                hud.voice = Voice::Off;
                hud.add_words(&words);
                self.set_status(Tone::Normal, "");
                if words.trim().is_empty() {
                    return None;
                }
                self.hear(&words);
                let run = self.submit(ms);
                if run.is_none() {
                    self.log(Tone::You, words.trim());
                }
                return run;
            }
            UiMsg::VoiceFailed(why) => {
                hud.set_hands_free(false);
                self.voice_error(why);
            }
            UiMsg::Spoke if hud.hands_free => hud.voice = Voice::Transcribing,
            UiMsg::Heard(answer) if hud.hands_free => {
                hud.voice = Voice::Listening;
                match answer {
                    Ok(speech) => return self.overhear(speech),
                    Err(why) => self.voice_error(why),
                }
            }
            // Listening ended while the words were on their way.
            UiMsg::Spoke | UiMsg::Heard(_) => {}
            UiMsg::TogglePen => hud.pen_active = !hud.pen_active && !hud.running,
            UiMsg::StrokeDrawn { display, stroke } => self.add_stroke(display, stroke),
            UiMsg::UndoStroke => {
                self.scene.strokes.pop();
                if self.scene.strokes.is_empty() {
                    self.scene.ink_display = None;
                }
            }
            UiMsg::ClearInk => {
                self.scene.clear_ink();
                self.scene.annotations.clear();
            }
            UiMsg::Import(package) => return Some(UserIntent::Import(package)),
            UiMsg::Imported { .. } if hud.running => {}
            UiMsg::Imported {
                display,
                strokes,
                text,
            } => {
                hud.add_words(&text);
                if !strokes.is_empty() {
                    self.scene.ink_display.get_or_insert(display);
                    self.scene.strokes.extend(strokes);
                }
            }
            UiMsg::Submit => {
                let intent = self.submit(0);
                if matches!(intent, Some(UserIntent::Run { .. })) {
                    self.hud.heard.words.clear();
                }
                return intent;
            }
            UiMsg::Stop | UiMsg::CancelCountdown => return self.stop(),
            UiMsg::Escape if hud.running => return self.stop(),
            UiMsg::Escape if hud.pen_active => hud.pen_active = false,
            UiMsg::Escape => self.scene.annotations.clear(),
            UiMsg::CountdownTick { secs_left } => {
                if let Some(banner) = &mut hud.countdown {
                    banner.secs_left = secs_left;
                }
            }
            UiMsg::AllowAction => {
                let banner = hud.countdown.as_ref()?;
                if banner.kind != PromptKind::Approval {
                    return None;
                }
                hud.countdown = None;
                self.set_status(Tone::Normal, "Checking");
                return Some(UserIntent::AllowAction);
            }
            UiMsg::DenyAction => {
                let banner = hud.countdown.as_ref()?;
                if banner.kind != PromptKind::Approval {
                    return None;
                }
                hud.countdown = None;
                self.set_status(Tone::Normal, "Cancelled");
                return Some(UserIntent::DenyAction);
            }
            // An ordinary window, so unlike the overlay it would be in the agent's screenshots.
            UiMsg::OpenSettings if hud.running => {}
            UiMsg::OpenSettings => {
                self.settings_open = true;
                return Some(UserIntent::FindChoices(self.settings.provider().cli()));
            }
            UiMsg::ShowModels(tool) => return Some(UserIntent::FindChoices(Some(tool))),
            UiMsg::Models(tool, found) => {
                self.models.insert(tool, found);
            }
            UiMsg::Microphones(found) => self.microphones = Some(found),
            UiMsg::CloseSettings => self.settings_open = false,
            UiMsg::Quit => return Some(UserIntent::Quit),
            UiMsg::SaveSettings(draft) => {
                let config = draft.to_config().ok()?;
                // Paused listening stays paused, unless this is what turns it on.
                let always = draft.listens_always();
                if self.hud.hands_free && !always || always && !self.settings.listens_always() {
                    self.hud.set_hands_free(always);
                }
                self.settings = *draft;
                return Some(UserIntent::SaveSettings(Box::new(config)));
            }
        }
        None
    }

    /// Stop the run, or the countdown it is waiting on. A Cancel that arrives just after its
    /// countdown ended still stops the run; without a run there is nothing to stop.
    fn stop(&mut self) -> Option<UserIntent> {
        if !self.hud.running {
            return None;
        }
        self.hud.stopped();
        self.set_status(Tone::Normal, "Stopping");
        Some(match self.hud.countdown.take() {
            Some(banner) if matches!(banner.kind, PromptKind::Countdown { .. }) => {
                UserIntent::CancelCountdown
            }
            _ => UserIntent::Stop,
        })
    }

    fn listen(&mut self, on: bool) -> Option<UserIntent> {
        let (from, to, status) = if on {
            (Voice::Off, Voice::Listening, "Listening")
        } else {
            (Voice::Listening, Voice::Transcribing, "Transcribing")
        };
        if self.hud.voice != from {
            return None;
        }
        self.hud.voice = to;
        self.set_status(Tone::Normal, status);
        Some(UserIntent::Voice(on))
    }

    fn hear(&mut self, words: &str) {
        self.hud.heard.id += 1;
        self.hud.heard.words = words.trim().to_owned();
    }

    fn voice_error(&mut self, why: String) {
        // The status line is too short to say what to do about it.
        self.hud.log_open = true;
        self.fail(why);
    }

    /// Show a problem. During a run, only its end is a reply.
    pub fn fail(&mut self, why: impl Into<String>) {
        let why = why.into();
        self.log(Tone::Error, why.clone());
        self.set_status(Tone::Error, why.clone());
        if !self.hud.running {
            self.hud.heard.words.clear();
            self.reply(Tone::Error, why);
        }
    }

    fn reply(&mut self, tone: Tone, text: String) {
        self.replies += 1;
        self.hud.reply = Some(Reply {
            id: self.replies,
            tone,
            text,
        });
    }

    /// Hands-free words run on their own, and never touch what is typed. During a run they wait
    /// for its end, and only the last of them: people repeat themselves and change their mind.
    fn overhear(&mut self, speech: Speech) -> Option<UserIntent> {
        let words = speech.words.trim().to_owned();
        if words.is_empty() {
            return None;
        }
        self.hear(&words);
        self.log(Tone::You, words.clone());
        if self.hud.running && means_stop(&words) {
            return self.stop();
        }
        if self.settings_open {
            return None;
        }
        if self.hud.running {
            if !self.hud.stopped {
                self.hud.next = Some(speech);
            }
            return None;
        }
        Some(self.start_run(words, speech.ms))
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

    fn submit(&mut self, stt_ms: u64) -> Option<UserIntent> {
        if self.hud.voice != Voice::Off && !self.hud.hands_free && !self.hud.running {
            return self.listen(false);
        }
        let text = self.hud.prompt.trim().to_owned();
        if self.settings_open {
            self.set_status(Tone::Error, "Close Settings first");
            return None;
        }
        if self.hud.running || (text.is_empty() && self.scene.strokes.is_empty()) {
            return None;
        }
        self.hud.prompt.clear();
        if !text.is_empty() {
            self.log(Tone::You, text.clone());
        }
        Some(self.start_run(text, stt_ms))
    }

    fn start_run(&mut self, text: String, stt_ms: u64) -> UserIntent {
        let request = AgentRequest {
            text,
            strokes: std::mem::take(&mut self.scene.strokes),
            mode: self.hud.mode,
            bound_app: None,
            stt_ms,
        };
        self.scene.annotations.clear();
        self.scene.cursor = None;
        self.hud.pen_active = false;
        self.hud.running = true;
        self.hud.stopped = false;
        self.hud.reply = None;
        self.set_status(Tone::Normal, "Starting");
        UserIntent::Run {
            request,
            display: self.scene.ink_display.take(),
        }
    }

    pub fn apply_run_event(&mut self, event: &RunEvent) {
        // The runner is blocked while a countdown runs, so any later event ends it.
        self.hud.countdown = None;
        self.hud.running = true;
        match event {
            RunEvent::Observing => self.set_status(Tone::Normal, "Looking at the screen"),
            // `OverlayController::see` takes the snapshot.
            RunEvent::Observed(_) => {}
            RunEvent::Thinking => self.set_status(Tone::Normal, "Thinking"),
            RunEvent::ActionPlanned(action) => {
                if let Some(target) = pointer_target(action, false) {
                    self.scene.point_at(target);
                }
                self.set_status(Tone::Normal, describe(action));
            }
            RunEvent::ActionExecuted(action, _) => {
                if let Some(target) = pointer_target(action, true) {
                    self.scene.point_at(target);
                }
                self.log(Tone::Normal, describe(action));
            }
            RunEvent::GuideDraw(commands) => self.scene.draw(commands),
            RunEvent::CountdownStarted {
                secs,
                reason,
                input_stops,
            } => {
                self.hud.pen_active = false;
                self.countdowns += 1;
                self.hud.countdown = Some(CountdownBanner {
                    id: self.countdowns,
                    secs_left: *secs,
                    reason: reason.clone(),
                    kind: PromptKind::Countdown {
                        input_stops: *input_stops,
                    },
                });
                self.set_status(Tone::Normal, "Counting down");
            }
            RunEvent::ApprovalAsked { secs, reason } => {
                self.hud.pen_active = false;
                self.countdowns += 1;
                self.hud.countdown = Some(CountdownBanner {
                    id: self.countdowns,
                    secs_left: *secs,
                    reason: reason.clone(),
                    kind: PromptKind::Approval,
                });
                self.set_status(Tone::Normal, "Waiting for your yes");
            }
            RunEvent::Refused(Refusal::Stopped(channel)) => {
                self.hud.stopped();
                let text = format!("Stopped by {channel}");
                self.log(Tone::Normal, text.clone());
                self.set_status(Tone::Normal, text);
            }
            RunEvent::Refused(refusal) => {
                let text = format!("Refused: {refusal}");
                self.log(Tone::Error, text.clone());
                self.set_status(Tone::Error, text);
            }
            RunEvent::Done(summary) => {
                self.log(Tone::Normal, summary.clone());
                self.set_status(Tone::Normal, summary.clone());
            }
            RunEvent::Error(error) => {
                self.log(Tone::Error, error.clone());
                self.set_status(Tone::Error, error.clone());
            }
        }
    }

    /// The run is over, however it ended. No event says so: a model's bad output is an
    /// `Error` in the middle of a run, and a stopped run has no `Done`. Starts what was said
    /// meanwhile, unless the run was stopped.
    #[must_use]
    pub fn end_run(&mut self) -> Option<UserIntent> {
        self.hud.running = false;
        self.hud.countdown = None;
        self.scene.cursor = None;
        // Whatever ended the run was the last thing to set the status.
        let LogEntry { tone, text } = self.hud.status.clone();
        let next = self.hud.next.take();
        let next = next.map(|Speech { words, ms }| self.start_run(words.trim().to_owned(), ms));
        self.reply(tone, text);
        next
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

/// Whether speech during a run asks to end it, and says nothing else.
fn means_stop(words: &str) -> bool {
    let words: Vec<String> = words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let known = |w: &String| ["stop", "cancel", "kite", "please"].contains(&w.as_str());
    words.iter().all(known) && words.iter().any(|w| w == "stop" || w == "cancel")
}

impl HudState {
    fn set_hands_free(&mut self, on: bool) {
        self.hands_free = on;
        self.voice = if on { Voice::Listening } else { Voice::Off };
        if !on {
            self.next = None;
        }
    }

    /// Nothing said before or after a stop follows this run.
    fn stopped(&mut self) {
        self.stopped = true;
        self.next = None;
    }

    fn add_words(&mut self, words: &str) {
        let words = words.trim();
        if !self.prompt.is_empty() && !self.prompt.ends_with(' ') && !words.is_empty() {
            self.prompt.push(' ');
        }
        self.prompt.push_str(words);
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
        AgentAction::SwitchWindow { .. } => "Switch window".into(),
        AgentAction::Run { command } => format!("Run {}", command.join(" ")),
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
    use kite_core::os::StopChannel;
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

    fn speech(words: &str) -> Speech {
        Speech {
            words: words.into(),
            ms: 0,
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
        ui.apply_run_event(&RunEvent::ActionExecuted(
            AgentAction::Drag {
                from: save.clone(),
                to: corner,
            },
            Vec::new(),
        ));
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
            input_stops: false,
        });
        assert_eq!(ui.hud.form, HudForm::Orb, "it shows beside the orb");
        assert_eq!(ui.hud.countdown.as_ref().unwrap().secs_left, 5);

        ui.apply_run_event(&RunEvent::Refused(Refusal::WrongProcess));
        assert!(ui.hud.countdown.is_none() && ui.hud.running);
        assert_eq!(ui.hud.log.back().unwrap().tone, Tone::Error);

        ui.apply_run_event(&RunEvent::Done("Saved".into()));
        assert_eq!(ui.hud.status.text, "Saved");
        ui.apply_run_event(&RunEvent::Error("No model".into()));
        assert!(ui.hud.running, "Stop must work until the run is over");
        assert_eq!(ui.hud.status.tone, Tone::Error);
        assert_eq!(ui.end_run(), None);
        assert!(!ui.hud.running && ui.scene.cursor.is_none());
    }

    #[test]
    fn cancel_and_escape_stop_a_run_and_nothing_else() {
        let countdown = RunEvent::CountdownStarted {
            secs: 5,
            reason: "Delete".into(),
            input_stops: false,
        };
        for msg in [UiMsg::CancelCountdown, UiMsg::Escape, UiMsg::Stop] {
            let mut ui = ui();
            assert_eq!(ui.update(msg.clone()), None, "nothing is running");
            ui.apply_run_event(&countdown);
            assert_eq!(ui.update(msg.clone()), Some(UserIntent::CancelCountdown));
            // Too late for the banner, not too late to stop.
            assert_eq!(ui.update(msg.clone()), Some(UserIntent::Stop));
            assert_eq!(ui.end_run(), None);
            assert_eq!(ui.update(msg), None);
        }
    }

    #[test]
    fn approval_prompts_emit_allow_or_deny_and_ignore_countdown_actions() {
        let asked = RunEvent::ApprovalAsked {
            secs: 60,
            reason: "Post".into(),
        };
        let countdown = RunEvent::CountdownStarted {
            secs: 5,
            reason: "Unknown".into(),
            input_stops: false,
        };
        let mut ui = ui();
        assert_eq!(ui.update(UiMsg::AllowAction), None);
        assert_eq!(ui.update(UiMsg::DenyAction), None);
        ui.apply_run_event(&countdown);
        assert_eq!(ui.update(UiMsg::AllowAction), None);
        assert_eq!(ui.update(UiMsg::DenyAction), None);

        ui.apply_run_event(&asked);
        assert_eq!(ui.update(UiMsg::AllowAction), Some(UserIntent::AllowAction));
        assert!(ui.hud.countdown.is_none());
        assert_eq!(ui.hud.status.text, "Checking");

        ui.apply_run_event(&asked);
        assert_eq!(ui.update(UiMsg::DenyAction), Some(UserIntent::DenyAction));
        assert!(ui.hud.countdown.is_none());
        assert_eq!(ui.hud.status.text, "Cancelled");

        for msg in [UiMsg::Stop, UiMsg::Escape] {
            ui.apply_run_event(&asked);
            assert_eq!(ui.update(msg), Some(UserIntent::Stop));
        }
    }

    #[test]
    fn speech_runs_when_its_words_arrive() {
        let mut ui = ui();
        ui.update(UiMsg::SetPrompt("In Files,".into()));
        assert_eq!(
            ui.update(UiMsg::HoldVoice(true)),
            Some(UserIntent::Voice(true))
        );
        assert_eq!(ui.update(UiMsg::HoldVoice(true)), None);
        // Run ends the recording early; so does letting go of the key.
        assert_eq!(ui.update(UiMsg::Submit), Some(UserIntent::Voice(false)));
        assert_eq!(ui.update(UiMsg::HoldVoice(false)), None, "already released");
        let Some(UserIntent::Run { request, .. }) =
            ui.update(UiMsg::Transcript(speech(" click save ")))
        else {
            panic!("the words start the run");
        };
        assert_eq!(request.text, "In Files, click save");
    }

    #[test]
    fn speech_that_cannot_run_is_kept_and_silence_runs_nothing() {
        let mut ui = ui();
        ui.update(UiMsg::SetPrompt("typed".into()));
        assert_eq!(ui.update(UiMsg::Transcript(speech("  "))), None);
        ui.update(UiMsg::ToggleVoice);
        ui.update(UiMsg::VoiceFailed("No microphone".into()));
        assert!(ui.hud.log_open && ui.hud.log.back().unwrap().text == "No microphone");

        ui.update(UiMsg::OpenSettings);
        assert_eq!(ui.update(UiMsg::Transcript(speech("words"))), None);
        assert_eq!(ui.hud.prompt, "typed words");
        assert_eq!(ui.hud.status.text, "Close Settings first");
        ui.update(UiMsg::CloseSettings);
        assert!(ui.update(UiMsg::Submit).is_some());
        assert_eq!(ui.update(UiMsg::Transcript(speech("during a run"))), None);
    }

    #[test]
    fn hands_free_runs_what_is_said_and_leaves_the_typing_alone() {
        let mut ui = ui();
        let mut draft = ui.settings.clone();
        draft.hands_free = true;
        ui.update(UiMsg::SaveSettings(Box::new(draft)));
        assert!(ui.hud.hands_free);
        assert_eq!(ui.update(UiMsg::HoldVoice(true)), None);
        assert_eq!(ui.update(UiMsg::HoldVoice(false)), None);

        ui.update(UiMsg::SetPrompt("half typed".into()));
        let heard = |words: &str| UiMsg::Heard(Ok(speech(words)));
        ui.update(UiMsg::Spoke);
        assert_eq!(ui.update(heard("")), None);
        let Some(UserIntent::Run { request, .. }) = ui.update(heard(" Click save. ")) else {
            panic!("the words start the run");
        };
        assert_eq!(request.text, "Click save.");
        assert_eq!(ui.hud.heard.words, "Click save.");
        assert_eq!(ui.hud.prompt, "half typed");

        assert_eq!(ui.update(heard("Don't stop there")), None);
        assert_eq!(ui.hud.log.back().unwrap().text, "Don't stop there");
        assert_eq!(ui.update(heard("Stop, please!")), Some(UserIntent::Stop));
        assert_eq!(ui.end_run(), None, "a stop drops what was said before it");
        assert_eq!(ui.hud.voice, Voice::Listening, "still, after a run");

        assert!(ui.update(heard("play it")).is_some());
        assert_eq!(ui.update(heard("Pause")), None);
        assert_eq!(ui.update(heard("Pause the video")), None);
        let Some(UserIntent::Run { request, .. }) = ui.end_run() else {
            panic!("the last words wait for the end of the run");
        };
        assert_eq!(request.text, "Pause the video");
        assert!(ui.hud.running);
        ui.update(heard("and louder"));
        ui.apply_run_event(&RunEvent::Refused(Refusal::Stopped(
            StopChannel::PhysicalInput,
        )));
        assert_eq!(ui.end_run(), None, "nor after the user took over");

        // Paused by hand, it neither hears nor comes back when other settings are saved.
        let pause = ui.update(UiMsg::ToggleVoice);
        assert_eq!(pause, Some(UserIntent::HandsFree(false)));
        assert_eq!(ui.update(heard("late words")), None);
        ui.update(UiMsg::SaveSettings(Box::new(ui.settings.clone())));
        assert!(!ui.hud.hands_free);
        assert_eq!(
            ui.update(UiMsg::HoldVoice(true)),
            Some(UserIntent::Voice(true))
        );
    }

    #[test]
    fn nothing_said_follows_a_run_after_a_stop_or_with_the_microphone_off() {
        let mut draft = ui().settings;
        draft.hands_free = true;
        let running = || {
            let mut ui = UiState::new(draft.clone());
            assert!(ui.update(UiMsg::Heard(Ok(speech("first")))).is_some());
            ui.update(UiMsg::Heard(Ok(speech("queued"))));
            ui
        };
        assert!(running().end_run().is_some());

        // The model fails while the run winds down, so the gate never reports the stop.
        let mut ui = running();
        ui.update(UiMsg::Stop);
        ui.update(UiMsg::Heard(Ok(speech("late words"))));
        ui.apply_run_event(&RunEvent::Error("provider failed".into()));
        assert_eq!(ui.end_run(), None);
        assert!(ui.update(UiMsg::Heard(Ok(speech("again")))).is_some());
        ui.update(UiMsg::Heard(Ok(speech("and then"))));
        assert!(ui.end_run().is_some(), "a stop is for one run");

        let mut off = draft.clone();
        off.hands_free = false;
        for msg in [
            UiMsg::ToggleVoice,
            UiMsg::SaveSettings(Box::new(off)),
            UiMsg::VoiceFailed("No microphone".into()),
        ] {
            let mut ui = running();
            ui.update(msg.clone());
            assert!(!ui.hud.hands_free);
            assert_eq!(ui.end_run(), None, "{msg:?}");
        }
    }

    #[test]
    fn a_reply_is_how_the_run_ended_not_what_went_wrong_on_the_way() {
        let reply = |ui: &UiState| ui.hud.reply.clone().map(|r| (r.tone, r.text));
        let mut draft = ui().settings;
        draft.hands_free = true;
        let mut ui = UiState::new(draft);
        ui.update(UiMsg::Heard(Ok(speech("open the menu"))));
        ui.apply_run_event(&RunEvent::Error("bad model output".into()));
        ui.fail("the microphone hiccuped");
        assert_eq!(reply(&ui), None);
        ui.update(UiMsg::Heard(Ok(speech("and close it"))));
        ui.apply_run_event(&RunEvent::Done("Opened.".into()));
        let done = Some((Tone::Normal, "Opened.".to_owned()));
        assert!(ui.end_run().is_some());
        assert_eq!(reply(&ui), done, "still up while the next one runs");

        ui.apply_run_event(&RunEvent::Error("provider failed".into()));
        assert_eq!(ui.end_run(), None);
        assert_eq!(reply(&ui), Some((Tone::Error, "provider failed".into())));

        ui.update(UiMsg::SetPrompt("typed".into()));
        assert!(ui.update(UiMsg::Submit).is_some());
        assert_eq!(reply(&ui), None);
        assert_eq!(ui.hud.heard.words, "", "nobody said the typed request");
    }

    #[test]
    fn settings_and_runs_exclude_each_other() {
        let mut ui = ui();
        ui.update(UiMsg::SetPrompt("go".into()));
        assert_eq!(
            ui.update(UiMsg::OpenSettings),
            Some(UserIntent::FindChoices(None))
        );
        assert_eq!(ui.update(UiMsg::Submit), None);
        ui.update(UiMsg::CloseSettings);
        assert!(ui.update(UiMsg::Submit).is_some());
        ui.update(UiMsg::OpenSettings);
        assert!(!ui.settings_open);
    }

    #[test]
    fn imported_ink_joins_what_is_already_drawn() {
        let mut ui = ui();
        ui.update(UiMsg::TogglePen);
        ui.update(drawn_on("DP-1"));
        ui.update(UiMsg::Imported {
            display: "eDP-1".into(),
            strokes: vec![stroke()],
            text: "click save".into(),
        });
        assert_eq!(ui.scene.strokes.len(), 2);
        assert_eq!(ui.scene.ink_display.as_deref(), Some("DP-1"));
        assert_eq!(ui.hud.prompt, "click save");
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
