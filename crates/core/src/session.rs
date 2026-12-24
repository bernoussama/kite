//! Observe, then act through the gate. This is the only path from an
//! [`AgentAction`] to a backend.

use crate::action::{AgentAction, OverlayCmd};
use crate::coords::DisplayRect;
use crate::os::{Platform, PlatformError, Result, WindowQuery};
use crate::safety::{Allowed, GateContext, Refusal, SafetyGate, Ticket, Verdict};
use crate::screen_graph::{AxTree, ScreenSnapshot, TileGrid, WindowIdentity};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
const OBSERVE_ATTEMPTS: usize = 3;

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Executed,
    Planned(String),
    /// For the overlay to render.
    Draw(Vec<OverlayCmd>),
    NeedsConfirmation {
        countdown_secs: u64,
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
}

impl Session {
    pub fn new(platform: Platform, gate: SafetyGate) -> Self {
        Self {
            platform,
            gate,
            grids: HashMap::new(),
            display: None,
        }
    }

    /// Capture this display instead of the target window's, such as the one the user drew
    /// on. Ignored while no display has that name.
    pub fn on_display(mut self, name: Option<String>) -> Self {
        self.display = name;
        self
    }

    /// Capture the display holding the target window, together with its tree. Retries
    /// if the window changes midway, so pixels and tree always describe one window.
    pub fn observe(&mut self) -> Result<ScreenSnapshot> {
        let query = self
            .gate
            .bound_app()
            .map_or(WindowQuery::Focused, WindowQuery::Of);
        for _ in 0..OBSERVE_ATTEMPTS {
            let displays = self.platform.capture.displays()?;
            let window = self.platform.capture.window(query)?;
            let display = pick_display(&displays, self.display.as_deref(), window.as_ref())
                .ok_or_else(|| PlatformError::Unavailable("no display is connected".into()))?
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

    /// Judge `action`, chosen from `seen`, against the screen as it is now, then run it.
    pub fn step(&mut self, action: &AgentAction, seen: &ScreenSnapshot) -> Result<Outcome> {
        self.judge(seen, |gate, ctx| gate.evaluate(action, ctx))
    }

    /// Wait out a countdown, returning early if stopped, then re-judge and run.
    pub fn confirm(&mut self, ticket: Ticket, seen: &ScreenSnapshot) -> Result<Outcome> {
        if let Err(refusal) = self.sleep_until(ticket.ready_at()) {
            return Ok(Outcome::Refused(refusal));
        }
        self.judge(seen, |gate, ctx| gate.confirm(ticket, ctx))
    }

    fn judge(
        &mut self,
        seen: &ScreenSnapshot,
        decide: impl FnOnce(&mut SafetyGate, &GateContext) -> Verdict,
    ) -> Result<Outcome> {
        let mut now = self.observe()?;
        // Only then can it matter whether something still moves.
        if seen.moves() {
            self.note_movement(&mut now)?;
        }
        let bound = self.gate.bound_app();
        let ctx = GateContext {
            seen,
            now: &now,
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
            Verdict::NeedsConfirmation {
                countdown_secs,
                reason,
                ticket,
            } => {
                return Ok(Outcome::NeedsConfirmation {
                    countdown_secs,
                    reason,
                    ticket,
                });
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
