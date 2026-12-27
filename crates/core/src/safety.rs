//! The one place that decides whether an action may touch the machine.
//!
//! Backends only accept a [`Permit`], and only this module can create one. It takes a
//! [`Risk`] to do so, and what is not harmless also takes the user's part in it.

use crate::action::{AgentAction, ClickCount, Modifier, MouseButton, OverlayCmd, RunMode, Target};
use crate::coords::{GlobalPt, norm_to_global};
use crate::landing::{Kind, Landing, Spot};
use crate::os::{AxOp, InputOp, StopChannel};
use crate::screen_graph::{AxNode, ProcessRef, ScreenSnapshot, Stale};
use std::time::{Duration, Instant};

pub use seal::Permit;

/// How long the user can cancel something Kite cannot judge.
pub const COUNTDOWN_SECS: u64 = 5;
/// How long a question waits. After that the answer is no.
pub const ANSWER_SECS: u64 = 60;
/// A yes sooner than this was meant for whatever was on the screen before the question.
pub const TOO_SOON: Duration = Duration::from_secs(1);

/// What running an action could do. There is no value for "did not check".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Runs at once.
    Harmless,
    /// Kite cannot tell, and why. Runs after a countdown that the user can cancel.
    Unknown(String),
    /// It posts, sends, deletes or pays, or may, and how Kite knows. Runs only after a yes.
    Risky(String),
}

impl Risk {
    fn worst(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Risky(_), _) | (_, Self::Harmless) => self,
            (_, Self::Risky(_)) | (Self::Harmless, _) => other,
            _ => self,
        }
    }

    /// What the user has to do about it, and why.
    fn question(&self) -> Option<(Ask, &str)> {
        match self {
            Self::Harmless => None,
            Self::Unknown(why) => Some((Ask::Countdown, why)),
            Self::Risky(why) => Some((Ask::Yes, why)),
        }
    }
}

/// What an action waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// It runs after [`COUNTDOWN_SECS`] unless the user cancels.
    Countdown,
    /// It does not run unless the user says yes within [`ANSWER_SECS`].
    Yes,
}

/// What the user said to a question. Silence is no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// And when they said it.
    Yes(Instant),
    No,
}

/// Nothing else in this module can make a [`Permit`] or skip the check for one.
mod seal {
    use super::Risk;

    /// Proof that the gate approved exactly this operation. Not cloneable, so it is
    /// spent when a backend consumes it.
    #[derive(Debug, PartialEq)]
    pub struct Permit<T>(T);

    impl<T> Permit<T> {
        pub(super) fn new(op: T, _: &Cleared) -> Self {
            Self(op)
        }

        pub fn into_op(self) -> T {
            self.0
        }
    }

    /// The user's part in letting an action run.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Consent {
        /// Nothing was asked yet.
        None,
        /// They let the countdown end.
        CountedDown,
        Yes,
    }

    /// Proof that the risk was judged and that the user did their part.
    pub(super) struct Cleared(());

    impl Cleared {
        pub(super) fn new(risk: &Risk, consent: Consent) -> Option<Self> {
            let enough = match risk {
                Risk::Harmless => true,
                Risk::Unknown(_) => consent != Consent::None,
                Risk::Risky(_) => consent == Consent::Yes,
            };
            enough.then_some(Self(()))
        }
    }
}
use seal::{Cleared, Consent};

#[derive(Debug, PartialEq)]
pub enum Allowed {
    Input(Permit<InputOp>),
    Ax(Permit<AxOp>),
    Overlay(Vec<OverlayCmd>),
    Wait(Duration),
    Done(String),
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum Refusal {
    #[error("{0:?} mode does not permit this action")]
    Mode(RunMode),
    #[error("stopped by {0}")]
    Stopped(StopChannel),
    #[error("no stop channel is armed")]
    NoStopChannel,
    #[error("the bound app is not the observed process, or it has exited")]
    WrongProcess,
    #[error("stale: {0}")]
    Stale(#[from] Stale),
    #[error("the confirmation countdown is still running")]
    CountdownRunning,
    #[error("the user did not say yes")]
    NotApproved,
    #[error("invalid action: {0}")]
    Invalid(String),
}

/// An action waiting for its countdown or for a yes.
#[derive(Debug, PartialEq)]
pub struct Ticket {
    action: AgentAction,
    ask: Ask,
    risk: Risk,
    landings: Vec<Landing>,
    asked: Instant,
}

impl Ticket {
    pub fn ask(&self) -> Ask {
        self.ask
    }

    pub fn action(&self) -> &AgentAction {
        &self.action
    }

    /// When the countdown ends, or when silence becomes a no.
    pub fn ends(&self) -> Instant {
        let secs = match self.ask {
            Ask::Countdown => COUNTDOWN_SECS,
            Ask::Yes => ANSWER_SECS,
        };
        self.asked + Duration::from_secs(secs)
    }

    /// Whether a yes said at `at` answers this question.
    pub fn accepts(&self, at: Instant) -> bool {
        at >= self.asked + TOO_SOON && at <= self.ends()
    }
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow(Allowed),
    /// Dry run: what would have happened.
    Plan(String),
    NeedsConfirmation {
        reason: String,
        ticket: Ticket,
    },
    Refuse(Refusal),
}

/// The facts a decision rests on, gathered immediately before it.
pub struct GateContext<'a> {
    /// The snapshot the action was chosen from.
    pub seen: &'a ScreenSnapshot,
    /// The screen as it is now.
    pub now: &'a ScreenSnapshot,
    /// What the action would touch, as of now.
    pub landings: &'a [Landing],
    pub armed: &'a [StopChannel],
    pub stopped: Option<StopChannel>,
    /// Whoever holds the bound app's pid right now.
    pub bound_process: Option<ProcessRef>,
    pub clock: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    DryRun,
    Guide,
    Background(ProcessRef),
    Drive,
}

#[derive(Debug)]
pub struct SafetyGate {
    policy: Policy,
    /// Text typed since the last Enter, so that `su` + `do` is still `sudo`.
    typed: String,
}

/// An action that passed every check but its risk.
enum Op {
    Input(InputOp),
    Ax(AxOp),
    Overlay(Vec<OverlayCmd>),
    Wait(Duration),
    Done(String),
}

impl SafetyGate {
    pub fn dry_run() -> Self {
        Self::with(Policy::DryRun)
    }

    pub fn guide() -> Self {
        Self::with(Policy::Guide)
    }

    /// Accessibility writes on this process only.
    pub fn background(app: ProcessRef) -> Self {
        Self::with(Policy::Background(app))
    }

    pub fn drive() -> Self {
        Self::with(Policy::Drive)
    }

    fn with(policy: Policy) -> Self {
        Self {
            policy,
            typed: String::new(),
        }
    }

    pub fn mode(&self) -> RunMode {
        match self.policy {
            Policy::DryRun => RunMode::DryRun,
            Policy::Guide => RunMode::Guide,
            Policy::Background(_) => RunMode::Background,
            Policy::Drive => RunMode::Drive,
        }
    }

    pub fn bound_app(&self) -> Option<ProcessRef> {
        match self.policy {
            Policy::Background(app) => Some(app),
            _ => None,
        }
    }

    pub fn evaluate(&mut self, action: &AgentAction, ctx: &GateContext) -> Verdict {
        self.decide(action, ctx, Consent::None)
    }

    /// Judge an action again after its countdown or its answer. Every other check runs again
    /// too: the screen or the stop state may have changed while waiting. If it would now touch
    /// something else than what the user was asked about, it does not run.
    /// `None` is a user who said nothing.
    pub fn confirm(
        &mut self,
        ticket: Ticket,
        answer: Option<Answer>,
        ctx: &GateContext,
    ) -> Verdict {
        if let Some(channel) = ctx.stopped {
            return Verdict::Refuse(Refusal::Stopped(channel));
        }
        let consent = match (ticket.ask, answer) {
            (Ask::Yes, Some(Answer::Yes(at))) if ticket.accepts(at) => Consent::Yes,
            (Ask::Yes, _) | (Ask::Countdown, Some(Answer::No)) => {
                return Verdict::Refuse(Refusal::NotApproved);
            }
            (Ask::Countdown, _) if ctx.clock < ticket.ends() => {
                return Verdict::Refuse(Refusal::CountdownRunning);
            }
            (Ask::Countdown, _) => Consent::CountedDown,
        };
        if ticket.landings != ctx.landings || ticket.risk != self.risk(&ticket.action, ctx.landings)
        {
            // Staleness has its own, better words for most changes.
            return match self.check(&ticket.action, ctx) {
                Err(refusal) => Verdict::Refuse(refusal),
                Ok(_) => Verdict::Refuse(Refusal::Stale(Stale::Landing)),
            };
        }
        self.decide(&ticket.action, ctx, consent)
    }

    fn decide(&mut self, action: &AgentAction, ctx: &GateContext, consent: Consent) -> Verdict {
        let risk = self.risk(action, ctx.landings);
        if self.policy == Policy::DryRun {
            return Verdict::Plan(self.plan(action, ctx, &risk));
        }
        let op = match self.check(action, ctx) {
            Ok(op) => op,
            Err(refusal) => return Verdict::Refuse(refusal),
        };
        let question = risk.question();
        // A wait nobody can interrupt is not a safeguard.
        if question.is_some() && ctx.armed.is_empty() {
            return Verdict::Refuse(Refusal::NoStopChannel);
        }
        let cleared = match (Cleared::new(&risk, consent), question) {
            (Some(cleared), _) => cleared,
            (None, Some((ask, why))) => {
                return Verdict::NeedsConfirmation {
                    reason: why.to_owned(),
                    ticket: Ticket {
                        action: action.clone(),
                        ask,
                        landings: ctx.landings.to_vec(),
                        asked: ctx.clock,
                        risk,
                    },
                };
            }
            (None, None) => return Verdict::Refuse(Refusal::NotApproved),
        };
        match action {
            AgentAction::TypeText { text } => {
                self.typed.push_str(text);
                // Only the last line is still waiting for its Enter.
                if let Some(end) = self.typed.rfind(NEWLINES) {
                    self.typed.drain(..=end);
                }
            }
            AgentAction::KeyChord { key, .. } if is_enter(key) => self.typed.clear(),
            _ => {}
        }
        Verdict::Allow(match op {
            Op::Input(op) => Allowed::Input(Permit::new(op, &cleared)),
            Op::Ax(op) => Allowed::Ax(Permit::new(op, &cleared)),
            Op::Overlay(commands) => Allowed::Overlay(commands),
            Op::Wait(time) => Allowed::Wait(time),
            Op::Done(summary) => Allowed::Done(summary),
        })
    }

    /// Mode, stop, process and freshness rules. The risk is judged separately.
    fn check(&self, action: &AgentAction, ctx: &GateContext) -> Result<Op, Refusal> {
        if let Some(channel) = ctx.stopped {
            return Err(Refusal::Stopped(channel));
        }
        let wrong_mode = || Refusal::Mode(self.mode());
        match action {
            AgentAction::Done { summary } => return Ok(Op::Done(summary.clone())),
            AgentAction::Wait { ms } => return Ok(Op::Wait(ms.as_duration())),
            AgentAction::GuideDraw { commands } => {
                return match self.policy {
                    Policy::Guide | Policy::Drive => Ok(Op::Overlay(commands.clone())),
                    _ => Err(wrong_mode()),
                };
            }
            _ => {}
        }

        let ax_click = matches!(
            action,
            AgentAction::Click {
                target: Target::AxId(_),
                button: MouseButton::Left,
                count,
            } if *count == ClickCount::ONE
        );
        let ax = matches!(action, AgentAction::AxSetValue { .. }) || ax_click;
        match self.policy {
            Policy::DryRun | Policy::Guide => return Err(wrong_mode()),
            Policy::Background(_) if !ax => return Err(wrong_mode()),
            Policy::Background(app) => {
                let observed = ctx.now.window.as_ref().map(|w| w.process);
                if observed != Some(app) || ctx.bound_process != Some(app) {
                    return Err(Refusal::WrongProcess);
                }
            }
            Policy::Drive if ctx.armed.is_empty() => return Err(Refusal::NoStopChannel),
            Policy::Drive => {}
        }

        ctx.seen.check_window(ctx.now)?;
        let point = |target: &Target| -> Result<GlobalPt, Refusal> {
            if let Target::AxId(id) = target {
                ctx.seen.check_node(ctx.now, id)?;
            }
            let p = locate(target, ctx.seen)?;
            ctx.seen.check_point(ctx.now, p)?;
            Ok(p)
        };
        let input = |op| Ok(Op::Input(op));
        match action {
            AgentAction::AxSetValue { id, value } => {
                ctx.seen.check_node(ctx.now, id)?;
                Ok(Op::Ax(AxOp::SetValue {
                    id: id.clone(),
                    value: value.clone(),
                }))
            }
            AgentAction::Click {
                target: Target::AxId(id),
                button: MouseButton::Left,
                count,
            } if matches!(self.policy, Policy::Background(_)) && *count == ClickCount::ONE => {
                ctx.seen.check_node(ctx.now, id)?;
                let action = ctx
                    .now
                    .tree
                    .get(id)
                    .and_then(|n| n.actions.first())
                    .cloned()
                    .ok_or_else(|| {
                        Refusal::Invalid(format!("{id} does not offer any accessibility action"))
                    })?;
                Ok(Op::Ax(AxOp::Invoke {
                    id: id.clone(),
                    action,
                }))
            }
            AgentAction::Click {
                target,
                button,
                count,
            } => input(InputOp::Click {
                at: point(target)?,
                button: *button,
                count: count.get(),
            }),
            AgentAction::Drag { from, to } => input(InputOp::Drag {
                from: point(from)?,
                to: point(to)?,
            }),
            AgentAction::Scroll { target, dx, dy } => {
                if let Target::AxId(id) = target {
                    ctx.seen.check_node(ctx.now, id)?;
                }
                let at = locate_scroll(target, ctx.seen)?;
                ctx.seen.check_point(ctx.now, at)?;
                input(InputOp::Scroll {
                    at,
                    dx: dx.get(),
                    dy: dy.get(),
                })
            }
            AgentAction::TypeText { text } => {
                ctx.seen.check_focus(ctx.now)?;
                input(InputOp::TypeText(text.clone()))
            }
            AgentAction::KeyChord { mods, key } => {
                if key.is_empty() {
                    return Err(Refusal::Invalid("empty key".into()));
                }
                ctx.seen.check_focus(ctx.now)?;
                input(InputOp::KeyChord {
                    mods: mods.clone(),
                    key: key.clone(),
                })
            }
            AgentAction::GuideDraw { .. } | AgentAction::Wait { .. } | AgentAction::Done { .. } => {
                Err(wrong_mode())
            }
        }
    }

    /// What running `action` could do, given everything it would touch.
    fn risk(&self, action: &AgentAction, on: &[Landing]) -> Risk {
        // Nothing resolved the target, so nothing vouches for it either.
        let nowhere = || Landing::Unknown("its target was not looked up".into());
        let first = on.first().cloned().unwrap_or_else(nowhere);
        let harmless = Risk::Harmless;
        let text = |t: &str| match command_word(t) {
            Some(word) => Risk::Unknown(format!("The text contains \"{word}\"")),
            None => Risk::Harmless,
        };
        match action {
            AgentAction::Click { .. } => press(&first),
            AgentAction::Drag { .. } => {
                let to = on.get(1).cloned().unwrap_or_else(nowhere);
                press(&first).worst(press(&to))
            }
            AgentAction::AxSetValue { value, .. } => match &first {
                Landing::Unknown(why) => {
                    Risk::Unknown(format!("Kite cannot tell what this is: {why}"))
                }
                Landing::On(spot) if spot.secret => secret(),
                Landing::On(spot) if risky_word(&spot.name).is_some() => {
                    Risk::Unknown(format!("This fills in {spot}"))
                }
                Landing::On(spot)
                    if spot.kind != Kind::Field
                        && !matches!(
                            spot.role.to_lowercase().as_str(),
                            "slider" | "spin button"
                        ) =>
                {
                    Risk::Unknown(format!("This sets the value of {spot}, not a field"))
                }
                Landing::On(_) => text(value),
            },
            AgentAction::TypeText { text: new } => {
                if matches!(&first, Landing::On(spot) if spot.secret) {
                    return secret();
                }
                // Typing ordinary characters outside a text field or terminal can trigger
                // single-key shortcuts (e.g. `#` deletes, `e` archives in web mail).
                let outside =
                    if !new.is_empty() && !new.chars().all(|c| matches!(c, ' ' | '\n' | '\r')) {
                        match &first {
                            Landing::On(spot) if spot.kind == Kind::Field => Risk::Harmless,
                            Landing::On(spot) => {
                                Risk::Unknown(format!("Typing goes to {spot}, not a text field"))
                            }
                            Landing::Unknown(why) => {
                                Risk::Unknown(format!("Kite cannot tell what has focus: {why}"))
                            }
                        }
                    } else {
                        Risk::Harmless
                    };
                // On a focused button, a space presses it.
                let pressed = match &first {
                    Landing::On(spot) if spot.kind == Kind::Field => Risk::Harmless,
                    Landing::On(_) if new.contains(' ') => press(&first),
                    Landing::Unknown(_) if !new.is_empty() && new.trim().is_empty() => {
                        press(&first)
                    }
                    _ => Risk::Harmless,
                };
                // Whatever comes after a Tab or an Enter goes to a control nobody looked at.
                let blind = Risk::Unknown("This types on after Tab or Enter".into());
                let line = format!("{}{new}", self.typed);
                let typed = match line.find(NEWLINES).map(|end| &line[end..]) {
                    None => text(&line),
                    Some("\n" | "\r" | "\r\n") => enter(&first, &line),
                    Some(_) => enter(&first, &line).worst(blind.clone()),
                };
                let tabbed = if new.contains('\t') {
                    blind
                } else {
                    Risk::Harmless
                };
                typed.worst(pressed).worst(tabbed).worst(outside)
            }
            AgentAction::KeyChord { mods, key } => {
                if let Some(why) = destructive_chord(mods, key) {
                    return Risk::Risky(why);
                }
                // Those belong to the desktop, except on a Mac.
                if mods.contains(&Modifier::Super) && !cfg!(target_os = "macos") {
                    return harmless;
                }
                if is_enter(key) {
                    enter(&first, &self.typed)
                } else if is_space(key) {
                    press(&first)
                } else if is_navigation(key)
                    || is_function_key(key)
                    || mods.contains(&Modifier::Ctrl)
                    || mods.contains(&Modifier::Alt)
                {
                    harmless
                } else {
                    match &first {
                        Landing::On(spot) if spot.secret => secret(),
                        Landing::On(spot) if spot.kind == Kind::Field => harmless,
                        Landing::On(spot) => Risk::Unknown(format!(
                            "Pressing {key:?} on {spot} may trigger a shortcut"
                        )),
                        Landing::Unknown(why) => {
                            Risk::Unknown(format!("Kite cannot tell what has focus: {why}"))
                        }
                    }
                }
            }
            AgentAction::Scroll { .. }
            | AgentAction::GuideDraw { .. }
            | AgentAction::Wait { .. }
            | AgentAction::Done { .. } => harmless,
        }
    }

    fn plan(&self, action: &AgentAction, ctx: &GateContext, risk: &Risk) -> String {
        let snap = ctx.seen;
        let at = |t: &Target, on: usize| match (locate(t, snap), ctx.landings.get(on)) {
            (Ok(p), Some(on)) => format!("({:.0}, {:.0}) on {on}", p.x, p.y),
            (Ok(p), None) => format!("({:.0}, {:.0})", p.x, p.y),
            (Err(e), _) => format!("<{e}>"),
        };
        let shown = |text: &str, secret: bool| {
            if secret {
                format!("{} hidden characters", text.chars().count())
            } else {
                format!("{text:?}")
            }
        };
        let secret = |n: Option<&AxNode>| n.is_some_and(|n| n.sensitive);
        let what = match action {
            AgentAction::AxSetValue { id, value } => {
                format!("set {id} to {}", shown(value, secret(snap.tree.get(id))))
            }
            AgentAction::Click {
                target,
                button,
                count,
            } => {
                format!("{button:?} click x{} at {}", count.get(), at(target, 0))
            }
            AgentAction::Drag { from, to } => format!("drag {} to {}", at(from, 0), at(to, 1)),
            AgentAction::Scroll { target, dx, dy } => {
                format!("scroll ({}, {}) at {}", dx.get(), dy.get(), at(target, 0))
            }
            AgentAction::TypeText { text } => {
                format!("type {}", shown(text, secret(snap.tree.focused())))
            }
            AgentAction::KeyChord { mods, key } => format!("press {mods:?} + {key}"),
            AgentAction::GuideDraw { commands } => {
                format!("draw {} overlay item(s)", commands.len())
            }
            AgentAction::Wait { ms } => format!("wait {} ms", ms.get()),
            AgentAction::Done { summary } => format!("done: {summary}"),
        };
        match risk {
            Risk::Harmless => what,
            Risk::Unknown(why) => {
                format!("{what} [Drive would count down {COUNTDOWN_SECS}s: {why}]")
            }
            Risk::Risky(why) => format!("{what} [Drive would ask first: {why}]"),
        }
    }
}

/// Resolve a target against a snapshot. The point must be on some display.
pub fn locate(target: &Target, snap: &ScreenSnapshot) -> Result<GlobalPt, Refusal> {
    let p = match target {
        Target::Norm(n) => norm_to_global(*n, &snap.display.rect),
        Target::Global(p) => *p,
        Target::AxId(id) => snap
            .tree
            .get(id)
            .ok_or_else(|| Stale::Node(id.clone()))?
            .bounds
            .ok_or_else(|| Refusal::Invalid(format!("{id} has no position")))?
            .center(),
    };
    if snap.displays.iter().any(|d| d.rect.contains(p)) {
        Ok(p)
    } else {
        Err(Refusal::Stale(Stale::OffDisplay))
    }
}

/// Resolve a scroll target, falling back to the center of the node's visible intersection with
/// the captured display when a tall node's own center falls off-display.
pub fn locate_scroll(target: &Target, snap: &ScreenSnapshot) -> Result<GlobalPt, Refusal> {
    match locate(target, snap) {
        Ok(p) => Ok(p),
        Err(Refusal::Stale(Stale::OffDisplay)) => {
            let Target::AxId(id) = target else {
                return Err(Refusal::Stale(Stale::OffDisplay));
            };
            let visible = snap
                .tree
                .get(id)
                .and_then(|n| n.bounds)
                .and_then(|b| b.intersect(snap.display.rect))
                .map(|r| r.center())
                .ok_or(Refusal::Stale(Stale::OffDisplay))?;
            Ok(visible)
        }
        Err(e) => Err(e),
    }
}

fn secret() -> Risk {
    Risk::Risky("This is a password or secret field".into())
}

/// Controls inside a dialog that only choose or adjust an option rather than answering it.
fn is_dialog_choice(spot: &Spot) -> bool {
    matches!(
        spot.role.to_lowercase().as_str(),
        "check box"
            | "radio button"
            | "switch"
            | "page tab"
            | "combo box"
            | "slider"
            | "spin button"
            | "list item"
            | "tree item"
            | "table cell"
            | "table column header"
            | "table row header"
            | "column header"
            | "row header"
            | "check menu item"
            | "radio menu item"
    )
}

/// Controls whose label names the action they perform regardless of length.
fn is_action_control(spot: &Spot) -> bool {
    matches!(
        spot.role.to_lowercase().as_str(),
        "link" | "menu item" | "check menu item" | "radio menu item" | "tearoff menu item"
    )
}

/// What pressing a spot could do.
pub(crate) fn press(on: &Landing) -> Risk {
    let spot = match on {
        Landing::On(spot) => spot,
        Landing::Unknown(why) => {
            return Risk::Unknown(format!("Kite cannot tell what this is: {why}"));
        }
    };
    if spot.secret {
        return secret();
    }
    if spot.kind == Kind::Field {
        return Risk::Harmless;
    }
    let answers_dialog = spot.dialog
        && !backs_out(&spot.name)
        && match spot.kind {
            Kind::Button => true,
            Kind::Control => !is_dialog_choice(spot) && spot.is_label(),
            Kind::Text => spot.is_label(),
            Kind::Field => false,
        };
    if answers_dialog {
        return Risk::Risky(format!("This answers a dialog with {spot}"));
    }
    // Buttons, links and menu items are judged by their label even when longer than 6 words.
    let word = (spot.kind == Kind::Button || is_action_control(spot) || spot.is_label())
        .then(|| risky_word(&spot.name))
        .flatten();
    word.map_or(Risk::Harmless, |_| {
        Risk::Risky(format!("This presses {spot}"))
    })
}

/// What Enter could do in or on a spot, with `line` typed before it.
fn enter(on: &Landing, line: &str) -> Risk {
    let Landing::On(
        field @ Spot {
            kind: Kind::Field, ..
        },
    ) = on
    else {
        // A terminal, say, runs the line.
        let typed = command_word(line).map(|w| Risk::Risky(format!("This enters \"{w}\"")));
        return press(on).worst(typed.unwrap_or(Risk::Harmless));
    };
    if field.secret {
        return secret();
    }
    let unsure = |why: &str| Risk::Unknown(format!("{why} {field}"));
    if is_search(&field.name) {
        return match (field.dialog, command_word(line)) {
            (false, None) => Risk::Harmless,
            _ => unsure("Enter may do more than search in"),
        };
    }
    if risky_word(&field.name).is_some()
        || is_sending_field(&field.name)
        || command_word(line).is_some()
    {
        return Risk::Risky(format!("Enter may send {field}"));
    }
    unsure("Enter may send")
}

/// Split text into lowercase, accent- and ligature-folded alphanumeric tokens.
/// Combining marks (NFD accents such as `e\u{0301}`) are dropped without splitting words.
fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if matches!(ch, '\u{0300}'..='\u{036F}') {
            continue;
        }
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        for lower in ch.to_lowercase() {
            match lower {
                'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => cur.push('a'),
                'ç' => cur.push('c'),
                'è' | 'é' | 'ê' | 'ë' => cur.push('e'),
                'ì' | 'í' | 'î' | 'ï' => cur.push('i'),
                'ñ' => cur.push('n'),
                'ò' | 'ó' | 'ô' | 'õ' | 'ö' => cur.push('o'),
                'ù' | 'ú' | 'û' | 'ü' => cur.push('u'),
                'ý' | 'ÿ' => cur.push('y'),
                'œ' => cur.push_str("oe"),
                'æ' => cur.push_str("ae"),
                other => cur.push(other),
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Fields where Enter commonly posts or sends a message right away.
fn is_sending_field(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "message",
        "messages",
        "chat",
        "compose",
        "mail",
        "dm",
        "dms",
        "say",
        "whisper",
        "caption",
        "feedback",
        "review",
        "courriel",
        "courriels",
        "messagerie",
        "discussion",
        "discuter",
        "rediger",
        "commentaire",
        "commentaires",
        "avis",
        "legende",
    ];
    let toks = tokens(name);
    if find_word(&toks, WORDS).is_some() {
        return true;
    }
    let refs: Vec<&str> = toks.iter().map(String::as_str).collect();
    refs.windows(2).any(|w| {
        matches!(
            w,
            ["new", "email"]
                | ["write", "email"]
                | ["write", "to"]
                | ["reply", "to"]
                | ["whats", "happening"]
                | ["ecrire", "a"]
                | ["repondre", "a"]
                | ["nouveau", "courriel"]
                | ["nouveau", "mail"]
        )
    }) || refs.windows(3).any(|w| {
        matches!(
            w,
            ["what", "s", "happening"] | ["what", "is", "happening"] | ["quoi", "de", "neuf"]
        )
    })
}

/// A field that only looks something up or goes there.
fn is_search(name: &str) -> bool {
    // "Address" alone is part of a form.
    let toks = tokens(name);
    if find_word(
        &toks,
        &[
            "search",
            "find",
            "filter",
            "rechercher",
            "recherche",
            "chercher",
            "filtrer",
            "filtre",
        ],
    )
    .is_some()
    {
        return true;
    }
    let refs: Vec<&str> = toks.iter().map(String::as_str).collect();
    refs.windows(2).any(|w| w == ["address", "bar"])
        || refs.windows(3).any(|w| w == ["barre", "d", "adresse"])
}

/// The whole label of a dialog button that leaves everything as it was.
pub(crate) fn backs_out(label: &str) -> bool {
    const LABELS: &[&str] = &[
        "cancel",
        "close",
        "back",
        "go back",
        "dismiss",
        "no",
        "no thanks",
        "not now",
        "later",
        "maybe later",
        "keep editing",
        "continue editing",
        "stay",
        "don t",
        "annuler",
        "fermer",
        "retour",
        "revenir",
        "ignorer",
        "non",
        "non merci",
        "pas maintenant",
        "plus tard",
        "peut etre plus tard",
        "continuer a modifier",
        "continuer l edition",
        "rester",
    ];
    LABELS.contains(&tokens(label).join(" ").as_str())
}

fn find_word(toks: &[String], words: &[&'static str]) -> Option<&'static str> {
    toks.iter()
        .find_map(|tok| words.iter().find(|w| tok == *w).copied())
}

/// A word that makes typed text a command or a decision.
fn command_word(text: &str) -> Option<&'static str> {
    let toks = tokens(text);
    find_word(
        &toks,
        &[
            "delete",
            "remove",
            "send",
            "pay",
            "buy",
            "purchase",
            "submit",
            "rm",
            "sudo",
            "drop",
            "supprimer",
            "effacer",
            "envoyer",
            "payer",
            "acheter",
            "soumettre",
            "publier",
        ],
    )
}

/// A word on something to press that says it posts, sends, deletes or pays.
pub(crate) fn risky_word(label: &str) -> Option<&'static str> {
    #[rustfmt::skip]
    const WORDS: &[&str] = &[
        // Deletes or undoes (English).
        "delete", "remove", "erase", "trash", "bin", "recycle", "empty", "purge", "shred",
        "discard", "destroy", "wipe", "uninstall", "archive", "drop", "rm", "reset", "overwrite",
        "revoke", "deactivate", "suspend", "terminate", "reboot", "shutdown", "sudo",
        // Deletes or undoes (French).
        "supprimer", "retirer", "enlever", "corbeille", "poubelle", "vider", "purger", "detruire",
        "desinstaller", "archiver", "reinitialiser", "ecraser", "revoquer", "desactiver",
        "suspendre", "terminer", "redemarrer", "eteindre", "arreter", "jeter", "abandonner",
        "formater", "cloturer",
        // Others see it or it affects an account/access (English).
        "send", "post", "publish", "reply", "repost", "retweet", "tweet", "comment", "share",
        "submit", "invite", "merge", "deploy", "unsubscribe", "subscribe", "unfollow", "ban",
        "block", "signout", "logout", "logoff", "disconnect", "unlink",
        // Others see it or it affects an account/access (French).
        "envoyer", "envoi", "publier", "repondre", "republier", "retweeter", "commenter",
        "partager", "soumettre", "transmettre", "inviter", "fusionner", "deployer", "desabonner",
        "desinscrire", "abonner", "inscrire", "bannir", "bloquer", "deconnecter", "deconnexion",
        "dissocier", "expulser",
        // Costs money or commits a plan/booking (English).
        "pay", "buy", "purchase", "checkout", "order", "book", "reserve", "rent", "hire",
        "enroll", "invest", "pledge", "tip", "refund", "charge", "spend", "redeem", "upgrade",
        "downgrade", "renew", "donate", "transfer", "withdraw", "bid",
        // Costs money or commits a plan/booking (French).
        "payer", "paiement", "acheter", "achat", "commander", "commande", "reserver", "louer",
        "embaucher", "recruter", "investir", "pourboire", "rembourser", "remboursement",
        "facturer", "debiter", "depenser", "encaisser", "renouveler", "donner", "donation",
        "transferer", "virement", "virer", "retrait", "encherir", "souscrire", "retrograder",
        // Whatever it is, this is the last step (English & French).
        "confirm", "approve", "confirmer", "approuver", "valider", "autoriser",
    ];
    let toks = tokens(label);
    if let Some(word) = find_word(&toks, WORDS) {
        return Some(word);
    }
    let refs: Vec<&str> = toks.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["poster"] => return Some("poster"),
        ["tweeter"] => return Some("tweeter"),
        _ => {}
    }
    let phrase = refs.windows(2).any(|w| {
        matches!(
            w,
            ["check", "out"]
                | ["sign", "out"]
                | ["log", "out"]
                | ["log", "off"]
                | ["sign", "off"]
                | ["opt", "out"]
                | ["power", "off"]
                | ["shut", "down"]
                | ["factory", "reset"]
                | ["end", "session"]
                | ["close", "account"]
                | ["switch", "account"]
                | ["report", "spam"]
                | ["report", "abuse"]
                | ["mark", "spam"]
                | ["passer", "commande"]
                | ["fermer", "compte"]
                | ["cloturer", "compte"]
                | ["fermer", "session"]
                | ["signaler", "spam"]
                | ["signaler", "abus"]
                | ["poster", "un"]
                | ["poster", "le"]
                | ["poster", "la"]
                | ["poster", "ce"]
                | ["poster", "votre"]
                | ["poster", "maintenant"]
                | ["poster", "une"]
                | ["poster", "les"]
                | ["poster", "cette"]
                | ["poster", "vos"]
                | ["poster", "des"]
                | ["tweeter", "maintenant"]
                | ["tweeter", "un"]
                | ["tweeter", "une"]
                | ["tweeter", "le"]
                | ["tweeter", "la"]
                | ["tweeter", "ce"]
                | ["tweeter", "cette"]
                | ["tweeter", "votre"]
                | ["j", "achete"]
                | ["je", "confirme"]
                | ["je", "valide"]
                | ["je", "paie"]
                | ["je", "paye"]
                | ["j", "envoie"]
                | ["je", "publie"]
                | ["je", "supprime"]
                | ["je", "poste"]
                | ["j", "approuve"]
                | ["regler", "facture"]
                | ["regler", "commande"]
        )
    }) || refs.windows(3).any(|w| {
        matches!(
            w,
            ["faire", "un", "don"]
                | ["passer", "la", "commande"]
                | ["mettre", "a", "niveau"]
                | ["remise", "a", "zero"]
                | ["fermer", "le", "compte"]
                | ["cloturer", "le", "compte"]
                | ["changer", "de", "compte"]
                | ["fin", "de", "session"]
                | ["fermer", "la", "session"]
                | ["mettre", "hors", "tension"]
                | ["signaler", "comme", "spam"]
                | ["signaler", "un", "abus"]
                | ["marquer", "comme", "spam"]
                | ["ne", "plus", "suivre"]
                | ["regler", "la", "facture"]
                | ["regler", "la", "commande"]
                | ["changer", "de", "forfait"]
                | ["changer", "d", "offre"]
        )
    }) || refs.windows(4).any(|w| {
        matches!(
            w,
            ["passer", "a", "la", "caisse"]
                | ["aller", "a", "la", "caisse"]
                | ["mettre", "a", "la", "corbeille"]
                | ["mettre", "a", "la", "poubelle"]
        )
    });
    if phrase {
        return Some("phrase");
    }
    // "Clear" / "Effacer" is risky except when clearing an input/filter ("Clear search",
    // "Effacer la recherche").
    let safe_clear_targets = [
        "search",
        "filter",
        "filters",
        "query",
        "input",
        "field",
        "selection",
        "text",
        "recherche",
        "filtre",
        "filtres",
        "requete",
        "saisie",
        "champ",
        "texte",
    ];
    let articles = ["le", "la", "l", "les"];
    refs.iter().enumerate().find_map(|(i, w)| {
        let word = match *w {
            "clear" => "clear",
            "effacer" => "effacer",
            _ => return None,
        };
        let next = refs.get(i + 1).copied();
        let target = match next {
            Some(art) if articles.contains(&art) => refs.get(i + 2).copied(),
            other => other,
        };
        (!target.is_some_and(|t| safe_clear_targets.contains(&t))).then_some(word)
    })
}

const NEWLINES: [char; 2] = ['\n', '\r'];

pub(crate) fn is_enter(key: &str) -> bool {
    ["return", "enter", "kp_enter", "iso_enter", "\n", "\r"].contains(&key.to_lowercase().as_str())
}

pub(crate) fn is_space(key: &str) -> bool {
    [" ", "space", "kp_space"].contains(&key.to_lowercase().as_str())
}

fn is_navigation(key: &str) -> bool {
    matches!(
        key.to_lowercase().as_str(),
        "tab"
            | "iso_left_tab"
            | "kp_tab"
            | "escape"
            | "esc"
            | "up"
            | "down"
            | "left"
            | "right"
            | "kp_up"
            | "kp_down"
            | "kp_left"
            | "kp_right"
            | "home"
            | "end"
            | "kp_home"
            | "kp_end"
            | "page_up"
            | "page_down"
            | "prior"
            | "next"
            | "pageup"
            | "pagedown"
            | "kp_page_up"
            | "kp_page_down"
            | "kp_prior"
            | "kp_next"
    )
}

fn is_function_key(key: &str) -> bool {
    key.to_lowercase()
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

fn destructive_chord(mods: &[Modifier], key: &str) -> Option<String> {
    use Modifier::{Alt, Ctrl, Super};
    let has = |m| mods.contains(&m);
    let key = key.to_lowercase();
    let hit = match key.as_str() {
        "delete" | "kp_delete" => true,
        "backspace" => has(Ctrl) || has(Alt) || has(Super),
        "f4" => has(Alt),
        "q" | "w" => has(Ctrl) || has(Super),
        // Sends a message. Super does so only on a Mac; elsewhere it is the desktop's own key.
        k if is_enter(k) => has(Ctrl) || (cfg!(target_os = "macos") && has(Super)),
        _ => false,
    };
    hit.then(|| format!("{mods:?} + {key} can delete, close or send"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::MouseButton;
    use crate::coords::GlobalRect;
    use crate::fakes::{self, APP};
    use crate::landing;
    use crate::screen_graph::{AxTree, Frame, PixelRect, TILE, TileGrid};

    struct World {
        seen: ScreenSnapshot,
        now: ScreenSnapshot,
        armed: Vec<StopChannel>,
        stopped: Option<StopChannel>,
        bound_process: Option<ProcessRef>,
        clock: Instant,
    }

    impl World {
        fn new() -> Self {
            let seen = fakes::snapshot(&mut TileGrid::default());
            Self {
                now: seen.clone(),
                seen,
                armed: vec![StopChannel::StopFile],
                stopped: None,
                bound_process: Some(APP),
                clock: Instant::now(),
            }
        }

        fn judge(&self, gate: &mut SafetyGate, action: &AgentAction) -> Verdict {
            gate.evaluate(action, &self.ctx(&self.landings(action)))
        }

        fn confirm(&self, gate: &mut SafetyGate, ticket: Ticket, said: Option<Answer>) -> Verdict {
            let landings = self.landings(ticket.action());
            gate.confirm(ticket, said, &self.ctx(&landings))
        }

        fn landings(&self, action: &AgentAction) -> Vec<Landing> {
            let hit = |at| Ok(fakes::hit(self.now.tree.nodes(), at));
            landing::resolve(action, RunMode::Drive, &self.seen, &self.now, hit, || true)
        }

        fn ctx<'a>(&'a self, landings: &'a [Landing]) -> GateContext<'a> {
            GateContext {
                landings,
                seen: &self.seen,
                now: &self.now,
                armed: &self.armed,
                stopped: self.stopped,
                bound_process: self.bound_process,
                clock: self.clock,
            }
        }

        /// Replace the current tree with an edited copy.
        fn edit(&mut self, edit: impl Fn(&mut AxNode)) {
            let mut nodes = self.now.tree.nodes().to_vec();
            nodes.iter_mut().for_each(edit);
            self.now.tree = AxTree::new(nodes, false);
        }
    }

    fn click(id: &str) -> AgentAction {
        AgentAction::Click {
            target: Target::AxId(id.into()),
            button: MouseButton::Left,
            count: ClickCount::ONE,
        }
    }

    fn typed(text: &str) -> AgentAction {
        AgentAction::TypeText { text: text.into() }
    }

    fn chord(mods: &[Modifier], key: &str) -> AgentAction {
        AgentAction::KeyChord {
            mods: mods.to_vec(),
            key: key.into(),
        }
    }

    fn writes() -> Vec<AgentAction> {
        let at = || Target::AxId(fakes::SAVE.into());
        vec![
            AgentAction::AxSetValue {
                id: fakes::EMAIL.into(),
                value: "x".into(),
            },
            click(fakes::SAVE),
            AgentAction::Drag {
                from: at(),
                to: at(),
            },
            AgentAction::Scroll {
                target: at(),
                dx: crate::action::ScrollNotches::ZERO,
                dy: crate::action::ScrollNotches::new(1).unwrap(),
            },
            typed("x"),
            chord(&[], "a"),
        ]
    }

    #[test]
    fn dry_run_plans_everything_and_permits_nothing() {
        let world = World::new();
        let mut gate = SafetyGate::dry_run();
        for action in writes() {
            assert!(
                matches!(world.judge(&mut gate, &action), Verdict::Plan(_)),
                "{action:?}"
            );
        }
    }

    #[test]
    fn dry_run_plan_flags_destructive_actions_and_hides_secrets() {
        let mut world = World::new();
        let mut gate = SafetyGate::dry_run();
        let Verdict::Plan(plan) = world.judge(&mut gate, &click(fakes::DELETE)) else {
            panic!()
        };
        assert!(plan.contains("Drive would ask first"), "{plan}");

        world.edit(|n| n.focused = n.id == fakes::PASSWORD);
        world.seen = world.now.clone();
        let Verdict::Plan(plan) = world.judge(&mut gate, &typed("hunter2")) else {
            panic!()
        };
        assert!(
            !plan.contains("hunter2") && plan.contains("7 hidden characters"),
            "{plan}"
        );
    }

    #[test]
    fn guide_draws_but_never_writes() {
        let world = World::new();
        let mut gate = SafetyGate::guide();
        let draw = AgentAction::GuideDraw {
            commands: vec![OverlayCmd::Clear],
        };
        assert!(matches!(
            world.judge(&mut gate, &draw),
            Verdict::Allow(Allowed::Overlay(_))
        ));
        for action in writes() {
            assert_eq!(
                world.judge(&mut gate, &action),
                Verdict::Refuse(Refusal::Mode(RunMode::Guide)),
                "{action:?}"
            );
        }
    }

    #[test]
    fn background_permits_only_ax_writes() {
        let world = World::new();
        let mut gate = SafetyGate::background(APP);
        for action in writes() {
            let verdict = world.judge(&mut gate, &action);
            if matches!(
                action,
                AgentAction::AxSetValue { .. }
                    | AgentAction::Click {
                        target: Target::AxId(_),
                        button: MouseButton::Left,
                        ..
                    }
            ) {
                assert!(
                    matches!(verdict, Verdict::Allow(Allowed::Ax(_))),
                    "{action:?}: {verdict:?}"
                );
            } else {
                assert_eq!(verdict, Verdict::Refuse(Refusal::Mode(RunMode::Background)));
            }
        }
        // Coordinate, right, and double clicks stay refused in Background.
        let refused = [
            click_at(2140.0, 116.0),
            AgentAction::Click {
                target: Target::AxId(fakes::SAVE.into()),
                button: MouseButton::Right,
                count: ClickCount::ONE,
            },
            AgentAction::Click {
                target: Target::AxId(fakes::SAVE.into()),
                button: MouseButton::Left,
                count: ClickCount::TWO,
            },
        ];
        for action in refused {
            assert_eq!(
                world.judge(&mut gate, &action),
                Verdict::Refuse(Refusal::Mode(RunMode::Background)),
                "{action:?}"
            );
        }
    }

    #[test]
    fn background_refuses_a_reused_pid_and_other_apps() {
        let mut world = World::new();
        let recycled = ProcessRef {
            start_time: APP.start_time + 1,
            ..APP
        };
        let mut gate = SafetyGate::background(APP);
        assert!(matches!(
            world.judge(&mut gate, &click(fakes::SAVE)),
            Verdict::Allow(_)
        ));

        for holder in [Some(recycled), None] {
            world.bound_process = holder;
            let verdict = world.judge(&mut gate, &click(fakes::SAVE));
            assert_eq!(verdict, Verdict::Refuse(Refusal::WrongProcess));
        }
        world.bound_process = Some(recycled);
        let mut other = SafetyGate::background(recycled);
        let verdict = world.judge(&mut other, &click(fakes::SAVE));
        assert_eq!(verdict, Verdict::Refuse(Refusal::WrongProcess));
    }

    #[test]
    fn drive_needs_an_armed_stop_channel_and_obeys_it() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        world.armed.clear();
        let refused = world.judge(&mut gate, &click(fakes::SAVE));
        assert_eq!(refused, Verdict::Refuse(Refusal::NoStopChannel));

        world.armed.push(StopChannel::Signal);
        let allowed = world.judge(&mut gate, &click(fakes::SAVE));
        assert!(
            matches!(allowed, Verdict::Allow(Allowed::Input(_))),
            "{allowed:?}"
        );

        world.stopped = Some(StopChannel::Signal);
        let stopped = world.judge(&mut gate, &click(fakes::SAVE));
        assert_eq!(
            stopped,
            Verdict::Refuse(Refusal::Stopped(StopChannel::Signal))
        );
    }

    /// Everything an action can be judged as, with the words for why left out.
    fn risk(world: &World, action: &AgentAction) -> Option<Ask> {
        match world.judge(&mut SafetyGate::drive(), action) {
            Verdict::Allow(_) => None,
            Verdict::NeedsConfirmation { ticket, .. } => Some(ticket.ask()),
            other => panic!("{action:?}: {other:?}"),
        }
    }

    fn ask(world: &World, gate: &mut SafetyGate, action: &AgentAction) -> Ticket {
        match world.judge(gate, action) {
            Verdict::NeedsConfirmation { ticket, .. } => ticket,
            other => panic!("{other:?}"),
        }
    }

    fn click_at(x: f64, y: f64) -> AgentAction {
        AgentAction::Click {
            target: Target::Global(GlobalPt { x, y }),
            button: MouseButton::Left,
            count: ClickCount::ONE,
        }
    }

    /// Of the fake window, where there is nothing but the window.
    fn blank() -> AgentAction {
        click_at(2700.0, 400.0)
    }

    #[test]
    fn a_risky_action_runs_only_after_a_yes_and_silence_is_no() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        let asked = world.clock;
        let yes = |after: Duration| Some(Answer::Yes(asked + after));
        let minute = Duration::from_secs(ANSWER_SECS);
        for (said, now, runs) in [
            (None, minute, false),
            (Some(Answer::No), minute, false),
            // Meant for something that was on the screen before.
            (yes(TOO_SOON - Duration::from_millis(1)), minute, false),
            (yes(minute + Duration::from_millis(1)), minute * 2, false),
            (yes(TOO_SOON), TOO_SOON, true),
        ] {
            world.clock = asked;
            let ticket = ask(&world, &mut gate, &click(fakes::DELETE));
            assert_eq!(ticket.ask(), Ask::Yes);
            world.clock = asked + now;
            let verdict = world.confirm(&mut gate, ticket, said);
            if runs {
                assert!(matches!(verdict, Verdict::Allow(Allowed::Input(_))));
            } else {
                assert_eq!(verdict, Verdict::Refuse(Refusal::NotApproved), "{said:?}");
            }
        }
    }

    #[test]
    fn an_unknown_target_runs_only_after_its_countdown() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        let countdown = Duration::from_secs(COUNTDOWN_SECS);
        let tickets = [(); 3].map(|()| ask(&world, &mut gate, &blank()));
        assert!(tickets.iter().all(|t| t.ask() == Ask::Countdown));
        let [early, stopped, patient] = tickets;
        world.clock += countdown - Duration::from_millis(1);
        let verdict = world.confirm(&mut gate, early, None);
        assert_eq!(verdict, Verdict::Refuse(Refusal::CountdownRunning));

        world.clock += Duration::from_millis(1);
        world.stopped = Some(StopChannel::PhysicalInput);
        let verdict = world.confirm(&mut gate, stopped, None);
        let by_input = Refusal::Stopped(StopChannel::PhysicalInput);
        assert_eq!(verdict, Verdict::Refuse(by_input));

        world.stopped = None;
        let verdict = world.confirm(&mut gate, patient, None);
        assert!(matches!(verdict, Verdict::Allow(Allowed::Input(_))));
    }

    #[test]
    fn a_yes_is_for_the_target_it_was_asked_about() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        let tickets = [(); 2].map(|()| ask(&world, &mut gate, &click(fakes::DELETE)));
        let [covered, moved] = tickets;
        world.clock += TOO_SOON;
        let yes = Some(Answer::Yes(world.clock));
        let before = world.now.clone();
        // A menu opened over the button while the user was answering.
        let button = before.tree.get(fakes::DELETE).unwrap().clone();
        let mut nodes = before.tree.nodes().to_vec();
        nodes.push(AxNode {
            id: "a9".into(),
            role: "menu item".into(),
            name: "Delete everything".into(),
            parent: Some("a1".into()),
            ..button
        });
        world.now.tree = AxTree::new(nodes, false);
        let verdict = world.confirm(&mut gate, covered, yes);
        assert_eq!(verdict, Verdict::Refuse(Refusal::Stale(Stale::Landing)));

        world.now = before;
        world.now.window.as_mut().unwrap().address = "0xother".into();
        let verdict = world.confirm(&mut gate, moved, yes);
        assert_eq!(verdict, Verdict::Refuse(Refusal::Stale(Stale::Window)));
    }

    #[test]
    fn what_each_action_waits_for() {
        let world = World::new();
        // The delete button's own label, which has no name.
        let label = world.seen.tree.get("a6").unwrap().bounds.unwrap().center();
        for action in [
            click(fakes::DELETE),
            click_at(label.x, label.y),
            click(fakes::PASSWORD),
            chord(&[], "Delete"),
            chord(&[Modifier::Ctrl], "Return"),
            chord(&[Modifier::Alt], "F4"),
            typed("sudo reboot\n"),
            AgentAction::Drag {
                from: Target::AxId(fakes::SAVE.into()),
                to: Target::AxId(fakes::DELETE.into()),
            },
        ] {
            assert_eq!(risk(&world, &action), Some(Ask::Yes), "{action:?}");
        }
        for action in [
            blank(),
            typed("sudo reboot"),
            typed("rm -rf build"),
            // The focused field is called "Email": Enter may send the form it is in.
            chord(&[], "Return"),
            typed("me@example.com\n"),
            typed("me@example.com\t"),
        ] {
            assert_eq!(risk(&world, &action), Some(Ask::Countdown), "{action:?}");
        }
        for action in [
            click(fakes::SAVE),
            click(fakes::EMAIL),
            typed("farm dropdown payload"),
            chord(&[], "space"),
            #[cfg(not(target_os = "macos"))]
            chord(&[Modifier::Super], "Return"),
            chord(&[Modifier::Ctrl], "c"),
        ] {
            assert_eq!(risk(&world, &action), None, "{action:?}");
        }
    }

    #[test]
    fn keys_press_what_has_the_focus() {
        let mut world = World::new();
        let on = |world: &mut World, id: &str| {
            world.edit(|n| n.focused = n.id == id);
            world.seen = world.now.clone();
            [
                chord(&[], "Return"),
                chord(&[], " "),
                typed(" "),
                typed("\n"),
            ]
            .map(|key| risk(world, &key))
        };
        assert_eq!(on(&mut world, fakes::DELETE), [Some(Ask::Yes); 4]);
        assert_eq!(on(&mut world, fakes::SAVE), [None; 4]);
        assert_eq!(on(&mut world, "a1"), [Some(Ask::Countdown); 4]);
        assert_eq!(on(&mut world, "nothing"), [Some(Ask::Countdown); 4]);
        let search = |n: &mut AxNode| {
            if n.id == fakes::EMAIL {
                (n.name, n.focused) = ("Search mail".into(), true);
            }
        };
        world.edit(search);
        world.seen = world.now.clone();
        assert_eq!(risk(&world, &typed("holiday\n")), None);
        let more = risk(&world, &typed("holiday\nmore"));
        assert_eq!(more, Some(Ask::Countdown));
    }

    /// A page of `nodes` as (role, name, x, y, w, h), each inside the one it names.
    fn page(nodes: &[(&str, &str, Option<usize>, [f64; 4])]) -> World {
        let mut world = World::new();
        let window = world.now.window.as_ref().unwrap().bounds;
        let nodes = nodes.iter().enumerate();
        let nodes = nodes.map(|(i, (role, name, parent, [x, y, w, h]))| AxNode {
            id: format!("a{i}"),
            parent: parent.map(|p| format!("a{p}")),
            role: (*role).into(),
            name: (*name).into(),
            bounds: Some(GlobalRect::new(window.x + x, window.y + y, *w, *h)),
            actions: vec!["press".into()],
            ..AxNode::default()
        });
        world.now.tree = AxTree::new(nodes.collect(), false);
        world.seen = world.now.clone();
        world
    }

    const WINDOW: [f64; 4] = [0.0, 0.0, 800.0, 600.0];

    #[test]
    fn posting_from_a_dialog_over_a_feed_needs_a_yes() {
        let world = page(&[
            ("document web", "Home", None, WINDOW),
            ("article", "", Some(0), [0.0, 100.0, 800.0, 200.0]),
            (
                "static",
                "My garden is in bloom",
                Some(1),
                [10.0, 110.0, 300.0, 30.0],
            ),
            ("dialog", "", Some(0), [100.0, 50.0, 600.0, 300.0]),
            ("button", "Post", Some(3), [600.0, 300.0, 80.0, 30.0]),
            (
                "button",
                "Everyone can answer",
                Some(3),
                [120.0, 300.0, 200.0, 30.0],
            ),
            ("button", "Close", Some(3), [110.0, 60.0, 30.0, 30.0]),
        ]);
        let ask = |id: &str| risk(&world, &click(id));
        assert_eq!(ask("a4"), Some(Ask::Yes));
        assert_eq!(ask("a5"), Some(Ask::Yes));
        assert_eq!(ask("a6"), None);
        // Aimed at the dialog itself, and at the post it hides.
        assert_eq!(ask("a3"), Some(Ask::Countdown));
        assert_eq!(ask("a2"), Some(Ask::Countdown));

        let delete_dialog = page(&[
            ("document web", "Home", None, WINDOW),
            ("static", "Old post", Some(0), [10.0, 110.0, 300.0, 30.0]),
            ("dialog", "Delete post?", Some(0), [0.0, 50.0, 600.0, 300.0]),
            ("button", "Delete", Some(2), [480.0, 300.0, 80.0, 30.0]),
            ("button", "Cancel", Some(2), [380.0, 300.0, 80.0, 30.0]),
            ("button", "Close", Some(2), [100.0, 110.0, 120.0, 30.0]),
        ]);
        assert_eq!(risk(&delete_dialog, &click("a3")), Some(Ask::Yes));
        assert_eq!(risk(&delete_dialog, &click("a4")), None);
        // Dialog Close covering an aimed element behind it is not treated as harmless.
        assert_eq!(risk(&delete_dialog, &click("a1")), Some(Ask::Countdown));
    }

    #[test]
    fn a_menu_over_a_post_is_what_gets_clicked() {
        let post = (
            "static",
            "We grew tomatoes",
            Some(0),
            [10.0, 100.0, 300.0, 200.0],
        );
        let plain = page(&[("document web", "Home", None, WINDOW), post]);
        assert_eq!(risk(&plain, &click("a1")), None);
        let covered = page(&[
            ("document web", "Home", None, WINDOW),
            post,
            ("menu", "", Some(0), [0.0, 90.0, 400.0, 300.0]),
            ("menu item", "Delete", Some(2), [0.0, 180.0, 400.0, 40.0]),
        ]);
        // The model saw the text, and the text is still listed.
        assert_eq!(risk(&covered, &click("a1")), Some(Ask::Yes));
        assert_eq!(risk(&covered, &click("a3")), Some(Ask::Yes));
        let window = covered.now.window.as_ref().unwrap().bounds;
        let beside = click_at(window.x + 50.0, window.y + 120.0);
        assert_eq!(risk(&covered, &beside), Some(Ask::Countdown));
    }

    #[test]
    fn labels_are_matched_by_whole_words_and_stories_are_not_labels() {
        let button = |name: &str| {
            let on = [10.0, 10.0, 200.0, 40.0];
            let world = page(&[
                ("document web", "Home", None, WINDOW),
                ("button", name, Some(0), on),
            ]);
            risk(&world, &click("a1"))
        };
        for name in [
            "Post",
            "3 Replies. Reply",
            "Empty Trash",
            "Check out",
            "ORDER NOW",
        ] {
            assert_eq!(button(name), Some(Ask::Yes), "{name}");
        }
        for name in ["Posts", "Shared with me", "Next", "Sign in", "Clear search"] {
            assert_eq!(button(name), None, "{name}");
        }
        assert_eq!(button(""), Some(Ask::Countdown));
        let story = page(&[
            ("document web", "News", None, WINDOW),
            (
                "static",
                "Why nobody wants to pay for a share of the moon",
                Some(0),
                [10.0, 10.0, 200.0, 40.0],
            ),
        ]);
        assert_eq!(risk(&story, &click("a1")), None);
    }

    #[test]
    fn review_items_1_through_5_table() {
        let spot = |role: &str, name: &str, kind: Kind, dialog: bool| {
            Landing::On(Spot {
                id: Some("a1".into()),
                kind,
                role: role.into(),
                name: name.into(),
                dialog,
                secret: false,
            })
        };
        let unknown = Landing::Unknown("nothing has focus".into());
        let set_val = |v: &str| AgentAction::AxSetValue {
            id: "a1".into(),
            value: v.into(),
        };
        let cases: &[(&str, AgentAction, Landing, Option<Ask>)] = &[
            // 1. Typing / plain keys outside a field or terminal are at least Unknown.
            (
                "type # unknown",
                typed("#"),
                unknown.clone(),
                Some(Ask::Countdown),
            ),
            (
                "type hello unknown",
                typed("hello world"),
                unknown.clone(),
                Some(Ask::Countdown),
            ),
            (
                "type e on link",
                typed("e"),
                spot("link", "Home", Kind::Control, false),
                Some(Ask::Countdown),
            ),
            (
                "key # unknown",
                chord(&[], "#"),
                unknown.clone(),
                Some(Ask::Countdown),
            ),
            (
                "key e unknown",
                chord(&[], "e"),
                unknown.clone(),
                Some(Ask::Countdown),
            ),
            (
                "key e on link",
                chord(&[], "e"),
                spot("link", "Home", Kind::Control, false),
                Some(Ask::Countdown),
            ),
            (
                "shift+e on link",
                chord(&[Modifier::Shift], "e"),
                spot("link", "Home", Kind::Control, false),
                Some(Ask::Countdown),
            ),
            (
                "type e in field",
                typed("e"),
                spot("entry", "Email", Kind::Field, false),
                None,
            ),
            (
                "key e in terminal",
                chord(&[], "e"),
                spot("terminal", "foot", Kind::Field, false),
                None,
            ),
            (
                "type e in terminal",
                typed("ls"),
                spot("terminal", "foot", Kind::Field, false),
                None,
            ),
            ("nav Tab unknown", chord(&[], "Tab"), unknown.clone(), None),
            (
                "nav Down on link",
                chord(&[], "Down"),
                spot("link", "Home", Kind::Control, false),
                None,
            ),
            (
                "nav Escape unknown",
                chord(&[], "Escape"),
                unknown.clone(),
                None,
            ),
            (
                "nav Page_Down unknown",
                chord(&[], "Page_Down"),
                unknown.clone(),
                None,
            ),
            (
                "ctrl+c on link",
                chord(&[Modifier::Ctrl], "c"),
                spot("link", "Home", Kind::Control, false),
                None,
            ),
            // 2. Enter in message/chat/compose/mail boxes requires a yes.
            (
                "enter in Message #general",
                chord(&[], "Return"),
                spot("entry", "Message #general", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "newline in Message #general",
                typed("hi\n"),
                spot("entry", "Message #general", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in Type a message",
                chord(&[], "Return"),
                spot("textbox", "Type a message", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in Chat with Sam",
                chord(&[], "Return"),
                spot("entry", "Chat with Sam", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in Compose",
                chord(&[], "Return"),
                spot("textbox", "Compose", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in New email",
                chord(&[], "Return"),
                spot("textbox", "New email", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in Mail",
                chord(&[], "Return"),
                spot("entry", "Mail", Kind::Field, false),
                Some(Ask::Yes),
            ),
            (
                "enter in generic field",
                chord(&[], "Return"),
                spot("entry", "Notes", Kind::Field, false),
                Some(Ask::Countdown),
            ),
            (
                "enter in Search messages",
                chord(&[], "Return"),
                spot("entry", "Search messages", Kind::Field, false),
                None,
            ),
            // 3. ax_set_value on Unknown (or non-field) is Unknown.
            (
                "ax_set_value unknown",
                set_val("hi"),
                unknown.clone(),
                Some(Ask::Countdown),
            ),
            (
                "ax_set_value non-field",
                set_val("hi"),
                spot("button", "Save", Kind::Button, false),
                Some(Ask::Countdown),
            ),
            (
                "ax_set_value field",
                set_val("hi"),
                spot("entry", "Notes", Kind::Field, false),
                None,
            ),
            // 4. Dialog rule applies to links and plain boxes, not just buttons; choices stay harmless.
            (
                "dialog OK link",
                click("a1"),
                spot("link", "OK", Kind::Control, true),
                Some(Ask::Yes),
            ),
            (
                "dialog Yes plain box",
                click("a1"),
                spot("section", "Yes", Kind::Text, true),
                Some(Ask::Yes),
            ),
            (
                "dialog Cancel link",
                click("a1"),
                spot("link", "Cancel", Kind::Control, true),
                None,
            ),
            (
                "dialog checkbox",
                click("a1"),
                spot("check box", "Remember", Kind::Control, true),
                None,
            ),
            (
                "dialog tab",
                click("a1"),
                spot("page tab", "General", Kind::Control, true),
                None,
            ),
            (
                "dialog field",
                click("a1"),
                spot("entry", "Title", Kind::Field, true),
                None,
            ),
            // 5. Missed risky words + long links/menu items containing risky words.
            (
                "button Empty",
                click("a1"),
                spot("button", "Empty", Kind::Button, false),
                Some(Ask::Yes),
            ),
            (
                "button Clear all",
                click("a1"),
                spot("button", "Clear all", Kind::Button, false),
                Some(Ask::Yes),
            ),
            (
                "button Clear",
                click("a1"),
                spot("button", "Clear", Kind::Button, false),
                Some(Ask::Yes),
            ),
            (
                "button Clear search",
                click("a1"),
                spot("button", "Clear search", Kind::Button, false),
                None,
            ),
            (
                "menu Move to Bin",
                click("a1"),
                spot("menu item", "Move to Bin", Kind::Control, false),
                Some(Ask::Yes),
            ),
            (
                "button Book",
                click("a1"),
                spot("button", "Book", Kind::Button, false),
                Some(Ask::Yes),
            ),
            (
                "button Upgrade",
                click("a1"),
                spot("button", "Upgrade", Kind::Button, false),
                Some(Ask::Yes),
            ),
            (
                "menu Sign out",
                click("a1"),
                spot("menu item", "Sign out", Kind::Control, false),
                Some(Ask::Yes),
            ),
            (
                "long link delete",
                click("a1"),
                spot(
                    "link",
                    "Click here if you want to permanently delete this item",
                    Kind::Control,
                    false,
                ),
                Some(Ask::Yes),
            ),
            (
                "long menu item delete",
                click("a1"),
                spot(
                    "menu item",
                    "Please delete the selected message from this folder",
                    Kind::Control,
                    false,
                ),
                Some(Ask::Yes),
            ),
        ];
        for (label, action, landing, expected) in cases {
            let gate = SafetyGate::drive();
            let got = gate
                .risk(action, std::slice::from_ref(landing))
                .question()
                .map(|(ask, _)| ask);
            assert_eq!(got, *expected, "{label}");
        }
        // Terminal class with empty AT-SPI tree resolves as Field via landing::resolve.
        let mut world = World::new();
        world.now.tree = AxTree::default();
        world.now.window.as_mut().unwrap().class = "Alacritty".into();
        let resolved = landing::resolve(
            &chord(&[], "e"),
            RunMode::Drive,
            &world.now,
            &world.now,
            |_| Ok(AxTree::default()),
            || true,
        );
        assert!(matches!(resolved.as_slice(), [Landing::On(s)] if s.kind == Kind::Field));
        // Plain section box inside a dialog labeled "OK" resolves to Spot { Text, dialog: true }.
        let ok_box = page(&[
            ("dialog", "Confirm", None, [0.0, 0.0, 400.0, 200.0]),
            ("section", "OK", Some(0), [200.0, 140.0, 80.0, 30.0]),
        ]);
        assert_eq!(risk(&ok_box, &click("a1")), Some(Ask::Yes));
    }

    #[test]
    fn splitting_a_command_across_actions_does_not_hide_it() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        let enter = chord(&[], "Return");
        assert!(matches!(
            world.judge(&mut gate, &typed("su")),
            Verdict::Allow(_)
        ));
        let rest = ask(&world, &mut gate, &typed("do ls"));
        world.clock += Duration::from_secs(COUNTDOWN_SECS);
        let verdict = world.confirm(&mut gate, rest, None);
        assert!(matches!(verdict, Verdict::Allow(_)), "{verdict:?}");
        // Typing it was one thing, running it is another.
        let run = ask(&world, &mut gate, &enter);
        assert_eq!(run.ask(), Ask::Yes);
        let verdict = world.confirm(&mut gate, run, Some(Answer::Yes(world.clock + TOO_SOON)));
        assert!(matches!(verdict, Verdict::Allow(_)), "{verdict:?}");
        let typed = world.judge(&mut gate, &typed("do ls"));
        assert!(matches!(typed, Verdict::Allow(_)), "{typed:?}");
    }

    #[test]
    fn background_confirms_destructive_invokes_too() {
        let mut world = World::new();
        let mut gate = SafetyGate::background(APP);
        let verdict = world.judge(&mut gate, &click(fakes::DELETE));
        assert!(
            matches!(verdict, Verdict::NeedsConfirmation { .. }),
            "{verdict:?}"
        );
        world.armed.clear();
        let verdict = world.judge(&mut gate, &click(fakes::DELETE));
        assert_eq!(verdict, Verdict::Refuse(Refusal::NoStopChannel));
    }

    #[test]
    fn stale_targets_are_refused() {
        let stale = |world: &World, action: &AgentAction| match world
            .judge(&mut SafetyGate::drive(), action)
        {
            Verdict::Refuse(Refusal::Stale(why)) => why,
            other => panic!("{other:?}"),
        };

        let mut moved = World::new();
        moved.edit(|n| {
            if let (fakes::SAVE, Some(b)) = (n.id.as_str(), n.bounds.as_mut()) {
                b.x += 1.0;
            }
        });
        assert_eq!(
            stale(&moved, &click(fakes::SAVE)),
            Stale::Node(fakes::SAVE.into())
        );

        let mut refocused = World::new();
        refocused.edit(|n| n.focused = n.id == fakes::PASSWORD);
        assert_eq!(stale(&refocused, &typed("hi")), Stale::Focus);

        // Repaint one tile: a target on it goes stale, one elsewhere does not.
        let mut grid = TileGrid::default();
        let mut repainted = World::new();
        repainted.seen = fakes::snapshot(&mut grid);
        repainted.now = repainted.seen.clone();
        let save = locate(&Target::AxId(fakes::SAVE.into()), &repainted.seen).unwrap();
        let origin = repainted.seen.display.rect;
        let mut frame = repainted.seen.frame().clone();
        let (x, y) = ((save.x - origin.x) as u32, (save.y - origin.y) as u32);
        frame.fill(PixelRect { x, y, w: 1, h: 1 }, [9, 9, 9]);
        repainted.now = ScreenSnapshot::new(
            repainted.seen.displays.clone(),
            repainted.seen.display.clone(),
            repainted.seen.window.clone(),
            repainted.seen.tree.clone(),
            frame,
            &mut grid,
        );
        assert_eq!(stale(&repainted, &click(fakes::SAVE)), Stale::Tile);

        // A video there repaints all the time, but a page that was still loading has stopped.
        let mut later = repainted.now.frame().clone();
        later.fill(PixelRect { x, y, w: 1, h: 1 }, [7, 7, 7]);
        let mut video = World::new();
        (video.seen, video.now) = (repainted.seen.clone(), repainted.now.clone());
        video.seen.note_movement(later.clone());
        assert_eq!(stale(&video, &click(fakes::SAVE)), Stale::Tile);
        video.now.note_movement(later);
        let on_video = video.judge(&mut SafetyGate::drive(), &click(fakes::SAVE));
        assert!(matches!(on_video, Verdict::Allow(_)), "{on_video:?}");
        let by_point = AgentAction::Click {
            target: Target::Global(save),
            button: MouseButton::Left,
            count: ClickCount::ONE,
        };
        // Without controls, nothing tells a video from something new in its place.
        let mut bare = World::new();
        (bare.seen, bare.now) = (video.seen.clone(), video.now.clone());
        (bare.seen.tree, bare.now.tree) = Default::default();
        assert_eq!(stale(&bare, &by_point), Stale::Tile);
        video.edit(|n| {
            if n.id == fakes::SAVE {
                n.name = "Skip ad".into();
            }
        });
        assert_eq!(stale(&video, &by_point), Stale::Node(fakes::SAVE.into()));

        // A still popup beside a video, while the tree has not caught up with it.
        let beside = |frame: &Frame, shade| {
            let mut frame = frame.clone();
            let dot = PixelRect {
                x: x - TILE,
                y,
                w: 1,
                h: 1,
            };
            frame.fill(dot, [shade; 3]);
            frame
        };
        let mut popup = World::new();
        (popup.seen, popup.now) = (repainted.seen.clone(), repainted.now.clone());
        popup.seen.note_movement(beside(popup.seen.frame(), 7));
        popup.now.note_movement(beside(popup.now.frame(), 8));
        assert!(popup.seen.moves() && popup.now.moves());
        assert_eq!(stale(&popup, &click(fakes::SAVE)), Stale::Tile);
        let elsewhere = repainted.judge(&mut SafetyGate::drive(), &click(fakes::EMAIL));
        assert!(matches!(elsewhere, Verdict::Allow(_)), "{elsewhere:?}");
    }

    #[test]
    fn points_off_every_display_are_refused() {
        let world = World::new();
        let off = AgentAction::Click {
            target: Target::Global(GlobalPt {
                x: 2000.0,
                y: -211.0,
            }),
            button: MouseButton::Left,
            count: ClickCount::ONE,
        };
        assert_eq!(
            world.judge(&mut SafetyGate::drive(), &off),
            Verdict::Refuse(Refusal::Stale(Stale::OffDisplay))
        );
    }

    #[test]
    fn scroll_uses_visible_center_for_partially_offscreen_nodes() {
        let mut world = World::new();
        let display = world.seen.display.rect;
        // Center is below the display, while the top 200px remain visible.
        let mut tall = AxNode {
            id: "a_tall".into(),
            role: "panel".into(),
            name: "Feed".into(),
            bounds: Some(GlobalRect::new(
                display.x + 100.0,
                display.y + display.h - 200.0,
                300.0,
                1000.0,
            )),
            ..AxNode::default()
        };
        let mut away = AxNode {
            id: "a_away".into(),
            role: "panel".into(),
            name: "Far".into(),
            bounds: Some(GlobalRect::new(
                display.x + display.w + 50.0,
                display.y,
                100.0,
                100.0,
            )),
            ..AxNode::default()
        };
        tall.actions.clear();
        away.actions.clear();
        let mut nodes = world.now.tree.nodes().to_vec();
        nodes.push(tall);
        nodes.push(away);
        world.now.tree = AxTree::new(nodes, false);
        world.seen = world.now.clone();

        let p = locate_scroll(&Target::AxId("a_tall".into()), &world.seen).unwrap();
        assert_eq!(p.x, display.x + 250.0);
        assert_eq!(p.y, display.y + display.h - 100.0);
        assert_eq!(
            locate_scroll(&Target::AxId("a_away".into()), &world.seen),
            Err(Refusal::Stale(Stale::OffDisplay))
        );
    }

    #[test]
    fn french_risky_words_accents_and_english_false_positives() {
        let spot = |role: &str, name: &str, kind, dialog| {
            Landing::On(Spot {
                id: Some("a1".into()),
                kind,
                role: role.into(),
                name: name.into(),
                dialog,
                secret: false,
            })
        };
        let yes = Some(Ask::Yes);
        let cases: &[(&str, AgentAction, Landing, Option<Ask>)] = &[
            // Deletes / undoes (NFC, uppercase, unaccented, NFD).
            (
                "Supprimer",
                click("a1"),
                spot("button", "Supprimer", Kind::Button, false),
                yes,
            ),
            (
                "SUPPRIMER",
                click("a1"),
                spot("button", "SUPPRIMER", Kind::Button, false),
                yes,
            ),
            (
                "Écraser",
                click("a1"),
                spot("button", "Écraser", Kind::Button, false),
                yes,
            ),
            (
                "Ecraser",
                click("a1"),
                spot("button", "Ecraser", Kind::Button, false),
                yes,
            ),
            (
                "E\u{0301}craser",
                click("a1"),
                spot("button", "E\u{0301}craser", Kind::Button, false),
                yes,
            ),
            (
                "Détruire",
                click("a1"),
                spot("button", "Détruire", Kind::Button, false),
                yes,
            ),
            (
                "Vider la corbeille",
                click("a1"),
                spot("menu item", "Vider la corbeille", Kind::Control, false),
                yes,
            ),
            (
                "Effacer",
                click("a1"),
                spot("button", "Effacer", Kind::Button, false),
                yes,
            ),
            (
                "Effacer tout",
                click("a1"),
                spot("button", "Effacer tout", Kind::Button, false),
                yes,
            ),
            (
                "Effacer l'historique",
                click("a1"),
                spot("button", "Effacer l'historique", Kind::Button, false),
                yes,
            ),
            (
                "Réinitialiser",
                click("a1"),
                spot("button", "Réinitialiser", Kind::Button, false),
                yes,
            ),
            (
                "Désinstaller",
                click("a1"),
                spot("button", "Désinstaller", Kind::Button, false),
                yes,
            ),
            (
                "Révoquer",
                click("a1"),
                spot("button", "Révoquer", Kind::Button, false),
                yes,
            ),
            (
                "Redémarrer",
                click("a1"),
                spot("button", "Redémarrer", Kind::Button, false),
                yes,
            ),
            (
                "Éteindre",
                click("a1"),
                spot("button", "Éteindre", Kind::Button, false),
                yes,
            ),
            (
                "Abandonner les modifications",
                click("a1"),
                spot(
                    "button",
                    "Abandonner les modifications",
                    Kind::Button,
                    false,
                ),
                yes,
            ),
            // Others see it / account / access.
            (
                "Envoyer",
                click("a1"),
                spot("button", "Envoyer", Kind::Button, false),
                yes,
            ),
            (
                "ENVOYER",
                click("a1"),
                spot("button", "ENVOYER", Kind::Button, false),
                yes,
            ),
            (
                "Publier",
                click("a1"),
                spot("button", "Publier", Kind::Button, false),
                yes,
            ),
            (
                "Répondre",
                click("a1"),
                spot("button", "Répondre", Kind::Button, false),
                yes,
            ),
            (
                "Repondre",
                click("a1"),
                spot("button", "Repondre", Kind::Button, false),
                yes,
            ),
            (
                "Re\u{0301}pondre",
                click("a1"),
                spot("button", "Re\u{0301}pondre", Kind::Button, false),
                yes,
            ),
            (
                "Partager",
                click("a1"),
                spot("button", "Partager", Kind::Button, false),
                yes,
            ),
            (
                "Commenter",
                click("a1"),
                spot("button", "Commenter", Kind::Button, false),
                yes,
            ),
            (
                "Soumettre",
                click("a1"),
                spot("button", "Soumettre", Kind::Button, false),
                yes,
            ),
            (
                "Fusionner",
                click("a1"),
                spot("button", "Fusionner", Kind::Button, false),
                yes,
            ),
            (
                "Déployer",
                click("a1"),
                spot("button", "Déployer", Kind::Button, false),
                yes,
            ),
            (
                "S'abonner",
                click("a1"),
                spot("button", "S'abonner", Kind::Button, false),
                yes,
            ),
            (
                "S’abonner",
                click("a1"),
                spot("button", "S’abonner", Kind::Button, false),
                yes,
            ),
            (
                "Se désabonner",
                click("a1"),
                spot("button", "Se désabonner", Kind::Button, false),
                yes,
            ),
            (
                "Se déconnecter",
                click("a1"),
                spot("menu item", "Se déconnecter", Kind::Control, false),
                yes,
            ),
            (
                "DÉCONNEXION",
                click("a1"),
                spot("menu item", "DÉCONNEXION", Kind::Control, false),
                yes,
            ),
            (
                "De\u{0301}connexion",
                click("a1"),
                spot("menu item", "De\u{0301}connexion", Kind::Control, false),
                yes,
            ),
            (
                "Fermer le compte",
                click("a1"),
                spot("button", "Fermer le compte", Kind::Button, true),
                yes,
            ),
            (
                "Signaler comme spam",
                click("a1"),
                spot("menu item", "Signaler comme spam", Kind::Control, false),
                yes,
            ),
            (
                "Poster un commentaire",
                click("a1"),
                spot("button", "Poster un commentaire", Kind::Button, false),
                yes,
            ),
            (
                "Ne plus suivre",
                click("a1"),
                spot("button", "Ne plus suivre", Kind::Button, false),
                yes,
            ),
            // Costs money / booking / plan.
            (
                "Payer",
                click("a1"),
                spot("button", "Payer", Kind::Button, false),
                yes,
            ),
            (
                "Procéder au paiement",
                click("a1"),
                spot("button", "Procéder au paiement", Kind::Button, false),
                yes,
            ),
            (
                "Acheter",
                click("a1"),
                spot("button", "Acheter", Kind::Button, false),
                yes,
            ),
            (
                "Finaliser l'achat",
                click("a1"),
                spot("button", "Finaliser l'achat", Kind::Button, false),
                yes,
            ),
            (
                "Passer à la caisse",
                click("a1"),
                spot("button", "Passer à la caisse", Kind::Button, false),
                yes,
            ),
            (
                "Commander",
                click("a1"),
                spot("button", "Commander", Kind::Button, false),
                yes,
            ),
            (
                "Passer commande",
                click("a1"),
                spot("button", "Passer commande", Kind::Button, false),
                yes,
            ),
            (
                "Réserver",
                click("a1"),
                spot("button", "Réserver", Kind::Button, false),
                yes,
            ),
            (
                "Louer",
                click("a1"),
                spot("button", "Louer", Kind::Button, false),
                yes,
            ),
            (
                "Rembourser",
                click("a1"),
                spot("button", "Rembourser", Kind::Button, false),
                yes,
            ),
            (
                "Débiter",
                click("a1"),
                spot("button", "Débiter", Kind::Button, false),
                yes,
            ),
            (
                "Mettre à niveau",
                click("a1"),
                spot("button", "Mettre à niveau", Kind::Button, false),
                yes,
            ),
            (
                "Rétrograder",
                click("a1"),
                spot("button", "Rétrograder", Kind::Button, false),
                yes,
            ),
            (
                "Renouveler",
                click("a1"),
                spot("button", "Renouveler", Kind::Button, false),
                yes,
            ),
            (
                "Faire un don",
                click("a1"),
                spot("button", "Faire un don", Kind::Button, false),
                yes,
            ),
            (
                "Transférer",
                click("a1"),
                spot("button", "Transférer", Kind::Button, false),
                yes,
            ),
            (
                "Virement",
                click("a1"),
                spot("button", "Virement", Kind::Button, false),
                yes,
            ),
            (
                "Enchérir",
                click("a1"),
                spot("button", "Enchérir", Kind::Button, false),
                yes,
            ),
            (
                "Régler la facture",
                click("a1"),
                spot("button", "Régler la facture", Kind::Button, false),
                yes,
            ),
            // Final step.
            (
                "Confirmer",
                click("a1"),
                spot("button", "Confirmer", Kind::Button, false),
                yes,
            ),
            (
                "Approuver",
                click("a1"),
                spot("button", "Approuver", Kind::Button, false),
                yes,
            ),
            (
                "Valider",
                click("a1"),
                spot("button", "Valider", Kind::Button, false),
                yes,
            ),
            (
                "Autoriser",
                click("a1"),
                spot("button", "Autoriser", Kind::Button, false),
                yes,
            ),
            // French sending fields vs search fields on Enter/newline.
            (
                "Nouveau courriel",
                chord(&[], "Return"),
                spot("entry", "Nouveau courriel", Kind::Field, false),
                yes,
            ),
            (
                "Écrire à Marie",
                chord(&[], "Return"),
                spot("entry", "Écrire à Marie", Kind::Field, false),
                yes,
            ),
            (
                "Quoi de neuf ?",
                typed("salut\n"),
                spot("entry", "Quoi de neuf ?", Kind::Field, false),
                yes,
            ),
            (
                "Message #général",
                chord(&[], "Return"),
                spot("entry", "Message #général", Kind::Field, false),
                yes,
            ),
            (
                "Rechercher dans les messages",
                chord(&[], "Return"),
                spot("entry", "Rechercher dans les messages", Kind::Field, false),
                None,
            ),
            // French dialog back-out buttons.
            (
                "Annuler",
                click("a1"),
                spot("button", "Annuler", Kind::Button, true),
                None,
            ),
            (
                "Fermer",
                click("a1"),
                spot("button", "Fermer", Kind::Button, true),
                None,
            ),
            (
                "Peut-être plus tard",
                click("a1"),
                spot("button", "Peut-être plus tard", Kind::Button, true),
                None,
            ),
            // Guarded Effacer / Clear.
            (
                "Effacer la recherche",
                click("a1"),
                spot("button", "Effacer la recherche", Kind::Button, false),
                None,
            ),
            (
                "Effacer le filtre",
                click("a1"),
                spot("button", "Effacer le filtre", Kind::Button, false),
                None,
            ),
            (
                "Effacer les filtres",
                click("a1"),
                spot("button", "Effacer les filtres", Kind::Button, false),
                None,
            ),
            (
                "Clear filters",
                click("a1"),
                spot("button", "Clear filters", Kind::Button, false),
                None,
            ),
            // Whole-label and conjugated French phrases.
            (
                "Poster button",
                click("a1"),
                spot("button", "Poster", Kind::Button, false),
                yes,
            ),
            (
                "Poster link",
                click("a1"),
                spot("link", "Poster", Kind::Control, false),
                yes,
            ),
            (
                "Tweeter",
                click("a1"),
                spot("button", "Tweeter", Kind::Button, false),
                yes,
            ),
            (
                "Poster maintenant",
                click("a1"),
                spot("button", "Poster maintenant", Kind::Button, false),
                yes,
            ),
            (
                "J'achète",
                click("a1"),
                spot("button", "J'achète", Kind::Button, false),
                yes,
            ),
            (
                "J\u{2019}achète",
                click("a1"),
                spot("button", "J\u{2019}achète", Kind::Button, false),
                yes,
            ),
            (
                "J'achete",
                click("a1"),
                spot("button", "J'achete", Kind::Button, false),
                yes,
            ),
            (
                "Je confirme",
                click("a1"),
                spot("button", "Je confirme", Kind::Button, false),
                yes,
            ),
            (
                "Je confirme ma commande",
                click("a1"),
                spot("button", "Je confirme ma commande", Kind::Button, false),
                yes,
            ),
            (
                "Je valide",
                click("a1"),
                spot("button", "Je valide", Kind::Button, false),
                yes,
            ),
            (
                "J'envoie",
                click("a1"),
                spot("button", "J'envoie", Kind::Button, false),
                yes,
            ),
            (
                "Je paie",
                click("a1"),
                spot("button", "Je paie", Kind::Button, false),
                yes,
            ),
            // Harmless English and French labels that must not false-positive.
            (
                "Don't save",
                click("a1"),
                spot("button", "Don't save", Kind::Button, false),
                None,
            ),
            (
                "Don Smith",
                click("a1"),
                spot("link", "Don Smith", Kind::Control, false),
                None,
            ),
            (
                "Movie poster",
                click("a1"),
                spot("link", "Movie poster", Kind::Control, false),
                None,
            ),
            (
                "Poster board",
                click("a1"),
                spot("link", "Poster board", Kind::Control, false),
                None,
            ),
            (
                "Poster (L)",
                click("a1"),
                spot("link", "Poster (L)", Kind::Control, false),
                None,
            ),
            (
                "Noise suppression",
                click("a1"),
                spot("button", "Noise suppression", Kind::Button, false),
                None,
            ),
            (
                "Audio tweeter",
                click("a1"),
                spot("link", "Audio tweeter", Kind::Control, false),
                None,
            ),
            (
                "Essential oil diffuser",
                click("a1"),
                spot("link", "Essential oil diffuser", Kind::Control, false),
                None,
            ),
            (
                "Video player",
                click("a1"),
                spot("button", "Video player", Kind::Button, false),
                None,
            ),
            (
                "View invoice",
                click("a1"),
                spot("link", "View invoice", Kind::Control, false),
                None,
            ),
            (
                "Shark fin",
                click("a1"),
                spot("link", "Shark fin", Kind::Control, false),
                None,
            ),
            (
                "Retire later",
                click("a1"),
                spot("link", "Retire later", Kind::Control, false),
                None,
            ),
            (
                "Régler le volume",
                click("a1"),
                spot("button", "Régler le volume", Kind::Button, false),
                None,
            ),
            // French command word in typed text + Enter.
            (
                "supprimer fichier\\n",
                typed("supprimer fichier\n"),
                spot("entry", "Note", Kind::Field, false),
                yes,
            ),
        ];
        for (label, action, landing, expected) in cases {
            let gate = SafetyGate::drive();
            let got = gate
                .risk(action, std::slice::from_ref(landing))
                .question()
                .map(|(ask, _)| ask);
            assert_eq!(got, *expected, "{label}");
        }
    }
}
