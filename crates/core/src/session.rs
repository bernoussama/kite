//! Observe, then act through the gate. This is the only path from an
//! [`AgentAction`] to a backend.

use crate::action::{AgentAction, OverlayCmd, RunMode};
use crate::coords::DisplayRect;
use crate::landing::{self, Landing};
use crate::os::{Platform, PlatformError, Result, WindowQuery};
use crate::safety::{Allowed, Answer, Ask, GateContext, Refusal, SafetyGate, Ticket, Verdict};
use crate::screen_graph::{AxTree, ScreenSnapshot, TileGrid, WindowIdentity};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
/// Between two hit tests. An app that answers late has drawn again by then.
const ASK_AGAIN: Duration = Duration::from_millis(40);
const OBSERVE_ATTEMPTS: usize = 3;
/// The screen is settled once it has not changed for this long.
const QUIET: Duration = Duration::from_millis(300);
/// A video or a spinner never settles.
const SETTLE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Executed,
    Planned(String),
    /// For the overlay to render.
    Draw(Vec<OverlayCmd>),
    NeedsConfirmation {
        reason: String,
        ticket: Ticket,
    },
    Refused(Refusal),
    Done(String),
}

pub struct Session {
    pub platform: Platform,
    gate: SafetyGate,
    grids: HashMap<String, TileGrid>,
    display: Option<String>,
    landings: Vec<Landing>,
}

impl Session {
    pub fn new(platform: Platform, gate: SafetyGate) -> Self {
        Self {
            platform,
            gate,
            grids: HashMap::new(),
            display: None,
            landings: Vec::new(),
        }
    }

    /// Capture this display instead of the target window's, such as the one the user drew
    /// on. Ignored while no display has that name.
    pub fn on_display(mut self, name: Option<String>) -> Self {
        self.display = name;
        self
    }

    /// The window this session acts on.
    fn query(&self) -> WindowQuery {
        self.gate
            .bound_app()
            .map_or(WindowQuery::Focused, WindowQuery::Of)
    }

    /// Capture the display holding the target window, together with its tree. Retries
    /// if the window changes midway, so pixels and tree always describe one window.
    pub fn observe(&mut self) -> Result<ScreenSnapshot> {
        let query = self.query();
        for _ in 0..OBSERVE_ATTEMPTS {
            let displays = self.platform.capture.displays()?;
            let window = self.platform.capture.window(query)?;
            let display = pick_display(&displays, self.display.as_deref(), window.as_ref())
                .ok_or_else(no_display)?
                .clone();
            // Tree first: its password bounds black out the frame, so it must not be
            // older than the pixels by more than one capture.
            let tree = match &window {
                Some(w) => self.platform.accessibility.snapshot(w)?,
                None => AxTree::default(),
            };
            let frame = self.platform.capture.capture(&display)?;
            let after = self.platform.capture.window(query)?;
            let steady = match (&window, &after) {
                (Some(a), Some(b)) => a.is_same(b) && a.bounds == b.bounds,
                (None, None) => true,
                _ => false,
            };
            if steady {
                let grid = self.grids.entry(display.name.clone()).or_default();
                return Ok(ScreenSnapshot::new(
                    displays, display, window, tree, frame, grid,
                ));
            }
        }
        Err(PlatformError::Unavailable(
            "the target window kept changing during capture".into(),
        ))
    }

    /// Observe for the model to decide on, noting what moves on its own, such as a video.
    pub fn look(&mut self) -> Result<ScreenSnapshot> {
        let mut seen = self.observe()?;
        self.note_movement(&mut seen)?;
        Ok(seen)
    }

    fn note_movement(&mut self, snapshot: &mut ScreenSnapshot) -> Result<()> {
        let later = self.platform.capture.capture(&snapshot.display)?;
        snapshot.note_movement(later);
        Ok(())
    }

    /// Do nothing for a while, unless stopped.
    pub fn pause(&mut self, time: Duration) -> Result<(), Refusal> {
        self.sleep_until(Instant::now() + time)
    }

    /// Wait until the screen stands still, as after input, or give up after [`SETTLE_LIMIT`].
    pub fn settle(&mut self) -> Result<()> {
        // Not `observe`, which gives up on a window that is still changing.
        let displays = self.platform.capture.displays()?;
        let window = self.platform.capture.window(self.query())?;
        let display = pick_display(&displays, self.display.as_deref(), window.as_ref())
            .ok_or_else(no_display)?
            .clone();
        let end = Instant::now() + SETTLE_LIMIT;
        let mut last = self.platform.capture.capture(&display)?;
        while Instant::now() < end {
            if let Err(Refusal::Stopped(channel)) = self.pause(QUIET) {
                return Err(PlatformError::Stopped(channel));
            }
            let next = self.platform.capture.capture(&display)?;
            if next == last {
                break;
            }
            last = next;
        }
        Ok(())
    }

    /// Judge `action`, chosen from `seen`, against the screen as it is now, then run it.
    pub fn step(&mut self, action: &AgentAction, seen: &ScreenSnapshot) -> Result<Outcome> {
        self.judge(action, seen, |gate, ctx| gate.evaluate(action, ctx))
    }

    /// Wait out a countdown or for the user's answer, returning early if stopped, then look
    /// and judge again and run. `answer` is asked again and again for what the user said.
    pub fn confirm(
        &mut self,
        ticket: Ticket,
        seen: &ScreenSnapshot,
        answer: &mut dyn FnMut() -> Option<Answer>,
    ) -> Result<Outcome> {
        let waited = match ticket.ask() {
            Ask::Countdown => self.sleep_until(ticket.ends()).map(|()| None),
            Ask::Yes => self.wait_for_yes(&ticket, answer).map(Some),
        };
        let answer = match waited {
            Ok(answer) => answer,
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        };
        if ticket.ask() == Ask::Yes
            && self.gate.bound_app().is_none()
            && let Some(window) = &seen.window
        {
            // Under focus-follows-mouse, moving the pointer to Allow can focus a sibling window.
            // Put focus back only if that exact window is still shown and unobstructed.
            let _ = self.platform.capture.focus(window);
        }
        let action = ticket.action().clone();
        self.judge(&action, seen, |gate, ctx| gate.confirm(ticket, answer, ctx))
    }

    /// Input counts as a takeover again before this returns, so it still does during the last
    /// look at the screen.
    fn wait_for_yes(
        &mut self,
        ticket: &Ticket,
        answer: &mut dyn FnMut() -> Option<Answer>,
    ) -> Result<Answer, Refusal> {
        self.platform.stop.begin_question();
        let said = loop {
            match answer() {
                // Anything sooner was not an answer to this question.
                Some(Answer::Yes(at)) if ticket.accepts(at) => break Ok(Answer::Yes(at)),
                Some(Answer::No) => break Err(Refusal::NotApproved),
                _ if Instant::now() >= ticket.ends() => break Err(Refusal::NotApproved),
                _ => self.pause(POLL)?,
            }
        };
        while !self.platform.stop.end_question() {
            self.pause(POLL)?;
        }
        said
    }

    /// What the latest action touched, or would have.
    pub fn landings(&self) -> &[Landing] {
        &self.landings
    }

    /// Work out what `action` would touch right now.
    fn resolve(&mut self, action: &AgentAction, seen: &ScreenSnapshot, now: &ScreenSnapshot) {
        let Platform {
            capture,
            accessibility,
            stop,
            ..
        } = &mut self.platform;
        // Guide mode touches nothing.
        self.landings = if self.gate.mode() == RunMode::Guide {
            Vec::new()
        } else {
            landing::resolve(
                action,
                seen,
                now,
                |at| {
                    let window = now.window.as_ref().ok_or("there is no window")?;
                    match capture.covered(window, at) {
                        Ok(false) => accessibility.hit(window, at).map_err(|e| e.to_string()),
                        Ok(true) => Err("another window is on top".into()),
                        Err(e) => Err(e.to_string()),
                    }
                },
                || {
                    std::thread::sleep(ASK_AGAIN);
                    stop.poll().is_none()
                },
            )
        };
    }

    fn judge(
        &mut self,
        action: &AgentAction,
        seen: &ScreenSnapshot,
        decide: impl FnOnce(&mut SafetyGate, &GateContext) -> Verdict,
    ) -> Result<Outcome> {
        let mut now = self.observe()?;
        // Only then can it matter whether something still moves.
        if seen.moves() {
            self.note_movement(&mut now)?;
        }
        self.resolve(action, seen, &now);
        let bound = self.gate.bound_app();
        let ctx = GateContext {
            seen,
            now: &now,
            landings: &self.landings,
            armed: &self.platform.stop.armed(),
            bound_process: bound.and_then(|app| self.platform.accessibility.process(app.pid)),
            // Last, so nothing slow sits between this and the decision.
            stopped: self.platform.stop.poll(),
            clock: Instant::now(),
        };
        let allowed = match decide(&mut self.gate, &ctx) {
            Verdict::Allow(allowed) => allowed,
            Verdict::Plan(plan) => return Ok(Outcome::Planned(plan)),
            Verdict::Refuse(refusal) => return Ok(Outcome::Refused(refusal)),
            Verdict::NeedsConfirmation { reason, ticket } => {
                return Ok(Outcome::NeedsConfirmation { reason, ticket });
            }
        };
        match allowed {
            Allowed::Input(permit) => {
                self.platform
                    .input
                    .inject(permit, self.platform.stop.as_mut())?;
            }
            Allowed::Ax(permit) => {
                let window = now
                    .window
                    .as_ref()
                    .ok_or_else(|| PlatformError::Unavailable("no window to act on".into()))?;
                self.platform
                    .accessibility
                    .perform(permit, window.process)?;
            }
            Allowed::Overlay(commands) => return Ok(Outcome::Draw(commands)),
            Allowed::Done(summary) => return Ok(Outcome::Done(summary)),
            Allowed::Wait(time) => {
                if let Err(refusal) = self.sleep_until(Instant::now() + time) {
                    return Ok(Outcome::Refused(refusal));
                }
            }
        }
        Ok(Outcome::Executed)
    }

    fn sleep_until(&mut self, end: Instant) -> Result<(), Refusal> {
        loop {
            if let Some(channel) = self.platform.stop.poll() {
                return Err(Refusal::Stopped(channel));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(POLL));
        }
    }
}

fn no_display() -> PlatformError {
    PlatformError::Unavailable("no display is connected".into())
}

fn pick_display<'a>(
    displays: &'a [DisplayRect],
    wanted: Option<&str>,
    window: Option<&WindowIdentity>,
) -> Option<&'a DisplayRect> {
    wanted
        .and_then(|name| displays.iter().find(|d| d.name == name))
        .or_else(|| {
            window.and_then(|w| displays.iter().find(|d| d.rect.contains(w.bounds.center())))
        })
        .or_else(|| displays.iter().find(|d| d.focused))
        .or_else(|| displays.first())
}
