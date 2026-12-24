//! The one place that decides whether an action may touch the machine.
//!
//! Backends only accept a [`Permit`], and only this module can create one.

use crate::action::{AgentAction, Modifier, OverlayCmd, RunMode, Target};
use crate::coords::{GlobalPt, norm_to_global};
use crate::os::{AxOp, InputOp, StopChannel};
use crate::screen_graph::{AxNode, ProcessRef, ScreenSnapshot, Stale};
use std::time::{Duration, Instant};

pub const COUNTDOWN_SECS: u64 = 5;

/// Proof that the gate approved exactly this operation. Not cloneable, so it is
/// spent when a backend consumes it.
#[derive(Debug, PartialEq)]
pub struct Permit<T>(T);

impl<T> Permit<T> {
    pub fn into_op(self) -> T {
        self.0
    }
}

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
    #[error("invalid action: {0}")]
    Invalid(String),
}

/// A destructive action waiting out its countdown.
#[derive(Debug, PartialEq)]
pub struct Ticket {
    action: AgentAction,
    reason: String,
    ready_at: Instant,
}

impl Ticket {
    pub fn ready_at(&self) -> Instant {
        self.ready_at
    }
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow(Allowed),
    /// Dry run: what would have happened.
    Plan(String),
    NeedsConfirmation {
        countdown_secs: u64,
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
        self.decide(action, ctx, None)
    }

    /// Re-judge a destructive action after its countdown. Every other check runs
    /// again: the screen or the stop state may have changed while waiting.
    pub fn confirm(&mut self, ticket: Ticket, ctx: &GateContext) -> Verdict {
        if ctx.stopped.is_none() && ctx.clock < ticket.ready_at {
            return Verdict::Refuse(Refusal::CountdownRunning);
        }
        self.decide(&ticket.action, ctx, Some(&ticket.reason))
    }

    fn decide(
        &mut self,
        action: &AgentAction,
        ctx: &GateContext,
        confirmed: Option<&str>,
    ) -> Verdict {
        if self.policy == Policy::DryRun {
            return Verdict::Plan(self.plan(action, ctx.seen));
        }
        let allowed = match self.permit(action, ctx) {
            Ok(allowed) => allowed,
            Err(refusal) => return Verdict::Refuse(refusal),
        };
        if let Some(reason) = self.destructive(action, ctx.now) {
            // A countdown nobody can interrupt is not a safeguard.
            if ctx.armed.is_empty() {
                return Verdict::Refuse(Refusal::NoStopChannel);
            }
            if confirmed != Some(reason.as_str()) {
                return Verdict::NeedsConfirmation {
                    countdown_secs: COUNTDOWN_SECS,
                    ticket: Ticket {
                        action: action.clone(),
                        reason: reason.clone(),
                        ready_at: ctx.clock + Duration::from_secs(COUNTDOWN_SECS),
                    },
                    reason,
                };
            }
        }
        match action {
            AgentAction::TypeText { text } => self.typed.push_str(text),
            AgentAction::KeyChord { key, .. } if is_enter(key) => self.typed.clear(),
            _ => {}
        }
        Verdict::Allow(allowed)
    }

    /// Mode, stop, process and freshness rules. Destructiveness is judged separately.
    fn permit(&self, action: &AgentAction, ctx: &GateContext) -> Result<Allowed, Refusal> {
        if let Some(channel) = ctx.stopped {
            return Err(Refusal::Stopped(channel));
        }
        let wrong_mode = || Refusal::Mode(self.mode());
        match action {
            AgentAction::Done { summary } => return Ok(Allowed::Done(summary.clone())),
            AgentAction::Wait { ms } => return Ok(Allowed::Wait(Duration::from_millis(*ms))),
            AgentAction::GuideDraw { commands } => {
                return match self.policy {
                    Policy::Guide | Policy::Drive => Ok(Allowed::Overlay(commands.clone())),
                    _ => Err(wrong_mode()),
                };
            }
            _ => {}
        }

        let ax = matches!(
            action,
            AgentAction::AxInvoke { .. } | AgentAction::AxSetValue { .. }
        );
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
        let input = |op| Ok(Allowed::Input(Permit(op)));
        match action {
            AgentAction::AxInvoke { id, action } => {
                ctx.seen.check_node(ctx.now, id)?;
                let offered = ctx.now.tree.get(id).map_or(&[][..], |n| &n.actions);
                let chosen = match action {
                    Some(wanted) => offered.iter().find(|a| *a == wanted),
                    None => offered.first(),
                };
                let action = chosen
                    .ok_or_else(|| Refusal::Invalid(format!("{id} does not offer that action")))?
                    .clone();
                Ok(Allowed::Ax(Permit(AxOp::Invoke {
                    id: id.clone(),
                    action,
                })))
            }
            AgentAction::AxSetValue { id, value } => {
                ctx.seen.check_node(ctx.now, id)?;
                Ok(Allowed::Ax(Permit(AxOp::SetValue {
                    id: id.clone(),
                    value: value.clone(),
                })))
            }
            AgentAction::Click {
                target,
                button,
                count,
            } => {
                if !(1..=3).contains(count) {
                    return Err(Refusal::Invalid(format!("click count {count}")));
                }
                input(InputOp::Click {
                    at: point(target)?,
                    button: *button,
                    count: *count,
                })
            }
            AgentAction::Drag { from, to } => input(InputOp::Drag {
                from: point(from)?,
                to: point(to)?,
            }),
            AgentAction::Scroll { target, dx, dy } => input(InputOp::Scroll {
                at: point(target)?,
                dx: *dx,
                dy: *dy,
            }),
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

    /// Why this action needs a countdown, if it does.
    fn destructive(&self, action: &AgentAction, snap: &ScreenSnapshot) -> Option<String> {
        let node = |id: &str| snap.tree.get(id);
        let under = |target: &Target| match target {
            Target::AxId(id) => node(id),
            _ => snap.tree.at(locate(target, snap).ok()?),
        };
        let label = |n: Option<&AxNode>| -> Option<String> {
            let n = n?;
            if n.sensitive {
                return Some("targets a password or secret field".into());
            }
            labels(n, snap)
                .iter()
                .find_map(|l| destructive_word(l).map(|w| format!("target is labelled \"{w}\"")))
        };
        let text = |t: &str| destructive_word(t).map(|w| format!("text contains \"{w}\""));
        match action {
            AgentAction::AxInvoke { id, action } => label(node(id)).or_else(|| {
                destructive_word(action.as_deref()?).map(|w| format!("action is \"{w}\""))
            }),
            AgentAction::AxSetValue { id, value } => label(node(id)).or_else(|| text(value)),
            AgentAction::Click { target, .. } => label(under(target)),
            AgentAction::Drag { from, to } => label(under(from)).or_else(|| label(under(to))),
            AgentAction::TypeText { text: new } => {
                if snap.tree.focused().is_some_and(|n| n.sensitive) {
                    return Some("types into a password or secret field".into());
                }
                text(&format!("{}{new}", self.typed))
            }
            AgentAction::KeyChord { mods, key } => destructive_chord(mods, key).or_else(|| {
                if !is_enter(key) {
                    return None;
                }
                // Enter commits whatever is on the line or activates the focused control.
                text(&self.typed).or_else(|| label(snap.tree.focused()))
            }),
            _ => None,
        }
    }

    fn plan(&self, action: &AgentAction, snap: &ScreenSnapshot) -> String {
        let at = |t: &Target| match locate(t, snap) {
            Ok(p) => {
                let node = match t {
                    Target::AxId(id) => snap.tree.get(id),
                    _ => snap.tree.at(p),
                };
                let on = node.map_or(String::new(), |n| format!(" on {} {:?}", n.role, n.name));
                format!("({:.0}, {:.0}){on}", p.x, p.y)
            }
            Err(e) => format!("<{e}>"),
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
            AgentAction::AxInvoke { id, action } => {
                format!(
                    "invoke {} on {id}",
                    action.as_deref().unwrap_or("default action")
                )
            }
            AgentAction::AxSetValue { id, value } => {
                format!("set {id} to {}", shown(value, secret(snap.tree.get(id))))
            }
            AgentAction::Click {
                target,
                button,
                count,
            } => {
                format!("{button:?} click x{count} at {}", at(target))
            }
            AgentAction::Drag { from, to } => format!("drag {} to {}", at(from), at(to)),
            AgentAction::Scroll { target, dx, dy } => {
                format!("scroll ({dx}, {dy}) at {}", at(target))
            }
            AgentAction::TypeText { text } => {
                format!("type {}", shown(text, secret(snap.tree.focused())))
            }
            AgentAction::KeyChord { mods, key } => format!("press {mods:?} + {key}"),
            AgentAction::GuideDraw { commands } => {
                format!("draw {} overlay item(s)", commands.len())
            }
            AgentAction::Wait { ms } => format!("wait {ms} ms"),
            AgentAction::Done { summary } => format!("done: {summary}"),
        };
        match self.destructive(action, snap) {
            Some(reason) => format!("{what} [Drive would count down {COUNTDOWN_SECS}s: {reason}]"),
            None => what,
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

/// The words a user would read on this element: its own, its contents' when it is an
/// unnamed control, and those of the control it sits in. An unnamed container is not
/// described by what it holds, or blank space beside a delete button would count.
fn labels<'a>(node: &'a AxNode, snap: &'a ScreenSnapshot) -> Vec<&'a str> {
    let mut found = vec![node.name.as_str()];
    if node.name.trim().is_empty() && !node.actions.is_empty() {
        found.extend(snap.tree.children(&node.id).map(|c| c.name.as_str()));
    }
    let mut at = node;
    for _ in 0..4 {
        let Some(parent) = at.parent.as_deref().and_then(|p| snap.tree.get(p)) else {
            break;
        };
        if !parent.actions.is_empty() {
            found.push(&parent.name);
        }
        at = parent;
    }
    found
}

fn destructive_word(text: &str) -> Option<&'static str> {
    const WORDS: [&str; 10] = [
        "delete", "remove", "send", "pay", "buy", "purchase", "submit", "rm", "sudo", "drop",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .find_map(|word| WORDS.into_iter().find(|w| word.eq_ignore_ascii_case(w)))
}

fn is_enter(key: &str) -> bool {
    ["return", "enter", "kp_enter", "iso_enter", "\n", "\r"].contains(&key.to_lowercase().as_str())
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
    use crate::fakes::{self, APP};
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

        fn ctx(&self) -> GateContext<'_> {
            GateContext {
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
            count: 1,
        }
    }

    fn invoke(id: &str) -> AgentAction {
        AgentAction::AxInvoke {
            id: id.into(),
            action: None,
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
            invoke(fakes::SAVE),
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
                dx: 0,
                dy: 1,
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
                matches!(gate.evaluate(&action, &world.ctx()), Verdict::Plan(_)),
                "{action:?}"
            );
        }
    }

    #[test]
    fn dry_run_plan_flags_destructive_actions_and_hides_secrets() {
        let mut world = World::new();
        let mut gate = SafetyGate::dry_run();
        let Verdict::Plan(plan) = gate.evaluate(&click(fakes::DELETE), &world.ctx()) else {
            panic!()
        };
        assert!(plan.contains("Drive would count down 5s"), "{plan}");

        world.edit(|n| n.focused = n.id == fakes::PASSWORD);
        world.seen = world.now.clone();
        let Verdict::Plan(plan) = gate.evaluate(&typed("hunter2"), &world.ctx()) else {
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
            gate.evaluate(&draw, &world.ctx()),
            Verdict::Allow(Allowed::Overlay(_))
        ));
        for action in writes() {
            assert_eq!(
                gate.evaluate(&action, &world.ctx()),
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
            let verdict = gate.evaluate(&action, &world.ctx());
            if matches!(
                action,
                AgentAction::AxInvoke { .. } | AgentAction::AxSetValue { .. }
            ) {
                assert!(
                    matches!(verdict, Verdict::Allow(Allowed::Ax(_))),
                    "{action:?}: {verdict:?}"
                );
            } else {
                assert_eq!(verdict, Verdict::Refuse(Refusal::Mode(RunMode::Background)));
            }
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
            gate.evaluate(&invoke(fakes::SAVE), &world.ctx()),
            Verdict::Allow(_)
        ));

        for holder in [Some(recycled), None] {
            world.bound_process = holder;
            let verdict = gate.evaluate(&invoke(fakes::SAVE), &world.ctx());
            assert_eq!(verdict, Verdict::Refuse(Refusal::WrongProcess));
        }
        world.bound_process = Some(recycled);
        let mut other = SafetyGate::background(recycled);
        let verdict = other.evaluate(&invoke(fakes::SAVE), &world.ctx());
        assert_eq!(verdict, Verdict::Refuse(Refusal::WrongProcess));
    }

    #[test]
    fn drive_needs_an_armed_stop_channel_and_obeys_it() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        world.armed.clear();
        let refused = gate.evaluate(&click(fakes::SAVE), &world.ctx());
        assert_eq!(refused, Verdict::Refuse(Refusal::NoStopChannel));

        world.armed.push(StopChannel::Signal);
        let allowed = gate.evaluate(&click(fakes::SAVE), &world.ctx());
        assert!(
            matches!(allowed, Verdict::Allow(Allowed::Input(_))),
            "{allowed:?}"
        );

        world.stopped = Some(StopChannel::Signal);
        let stopped = gate.evaluate(&click(fakes::SAVE), &world.ctx());
        assert_eq!(
            stopped,
            Verdict::Refuse(Refusal::Stopped(StopChannel::Signal))
        );
    }

    #[test]
    fn destructive_actions_wait_out_a_countdown_that_can_be_stopped() {
        let mut world = World::new();
        let mut gate = SafetyGate::drive();
        let mut ask = |world: &World| match gate.evaluate(&click(fakes::DELETE), &world.ctx()) {
            Verdict::NeedsConfirmation {
                countdown_secs,
                ticket,
                ..
            } => (countdown_secs, ticket),
            other => panic!("{other:?}"),
        };
        let (secs, early) = ask(&world);
        let (_, stopped) = ask(&world);
        let (_, moved) = ask(&world);
        let (_, patient) = ask(&world);
        assert_eq!(secs, 5);

        world.clock += Duration::from_millis(4_999);
        assert_eq!(
            gate.confirm(early, &world.ctx()),
            Verdict::Refuse(Refusal::CountdownRunning)
        );

        world.clock += Duration::from_millis(1);
        world.stopped = Some(StopChannel::PhysicalInput);
        let verdict = gate.confirm(stopped, &world.ctx());
        assert_eq!(
            verdict,
            Verdict::Refuse(Refusal::Stopped(StopChannel::PhysicalInput))
        );
        world.stopped = None;

        let before = world.now.clone();
        world.now.window.as_mut().unwrap().address = "0xother".into();
        let verdict = gate.confirm(moved, &world.ctx());
        assert_eq!(verdict, Verdict::Refuse(Refusal::Stale(Stale::Window)));
        world.now = before;

        let verdict = gate.confirm(patient, &world.ctx());
        assert!(
            matches!(verdict, Verdict::Allow(Allowed::Input(_))),
            "{verdict:?}"
        );
    }

    #[test]
    fn destructive_classifier() {
        let world = World::new();
        let needs = |action: &AgentAction| {
            matches!(
                SafetyGate::drive().evaluate(action, &world.ctx()),
                Verdict::NeedsConfirmation { .. }
            )
        };
        // The delete button's own label child, hit by coordinates.
        let label = world
            .seen
            .tree
            .get(fakes::DELETE)
            .unwrap()
            .bounds
            .unwrap()
            .center();
        let by_point = AgentAction::Click {
            target: Target::Global(label),
            button: MouseButton::Left,
            count: 1,
        };
        for action in [
            click(fakes::DELETE),
            by_point,
            click(fakes::PASSWORD),
            typed("sudo reboot"),
            typed("rm -rf build"),
            typed("DROP TABLE users"),
            chord(&[], "Delete"),
            chord(&[Modifier::Ctrl], "Return"),
            chord(&[Modifier::Alt], "F4"),
        ] {
            assert!(needs(&action), "should confirm {action:?}");
        }
        for action in [
            click(fakes::SAVE),
            typed("farm dropdown payload"),
            chord(&[], "Return"),
            #[cfg(not(target_os = "macos"))]
            chord(&[Modifier::Super], "Return"),
            chord(&[Modifier::Ctrl], "c"),
        ] {
            assert!(!needs(&action), "should not confirm {action:?}");
        }
    }

    #[test]
    fn unnamed_controls_take_their_contents_label_but_containers_do_not() {
        let mut world = World::new();
        world.edit(|n| {
            if n.id == "a6" {
                n.name = "Delete account".into();
            } else if n.id == fakes::DELETE || n.id == "a1" {
                n.name.clear();
            }
        });
        world.seen = world.now.clone();
        let mut gate = SafetyGate::drive();
        let verdict = gate.evaluate(&click(fakes::DELETE), &world.ctx());
        assert!(
            matches!(verdict, Verdict::NeedsConfirmation { .. }),
            "{verdict:?}"
        );
        let blank = AgentAction::Click {
            target: Target::Global(GlobalPt {
                x: 2700.0,
                y: 400.0,
            }),
            button: MouseButton::Left,
            count: 1,
        };
        let verdict = gate.evaluate(&blank, &world.ctx());
        assert!(matches!(verdict, Verdict::Allow(_)), "{verdict:?}");
    }

    #[test]
    fn splitting_a_command_across_actions_does_not_hide_it() {
        let world = World::new();
        let mut gate = SafetyGate::drive();
        let mut ask = |a: AgentAction| gate.evaluate(&a, &world.ctx());
        assert!(matches!(ask(typed("su")), Verdict::Allow(_)));
        assert!(matches!(
            ask(typed("do ls")),
            Verdict::NeedsConfirmation { .. }
        ));
        assert!(matches!(ask(chord(&[], "Return")), Verdict::Allow(_)));
        assert!(matches!(ask(typed("do ls")), Verdict::Allow(_)));
    }

    #[test]
    fn background_confirms_destructive_invokes_too() {
        let mut world = World::new();
        let mut gate = SafetyGate::background(APP);
        let verdict = gate.evaluate(&invoke(fakes::DELETE), &world.ctx());
        assert!(
            matches!(verdict, Verdict::NeedsConfirmation { .. }),
            "{verdict:?}"
        );
        world.armed.clear();
        let verdict = gate.evaluate(&invoke(fakes::DELETE), &world.ctx());
        assert_eq!(verdict, Verdict::Refuse(Refusal::NoStopChannel));
    }

    #[test]
    fn stale_targets_are_refused() {
        let stale = |world: &World, action: &AgentAction| match SafetyGate::drive()
            .evaluate(action, &world.ctx())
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
        let on_video = SafetyGate::drive().evaluate(&click(fakes::SAVE), &video.ctx());
        assert!(matches!(on_video, Verdict::Allow(_)), "{on_video:?}");
        let by_point = AgentAction::Click {
            target: Target::Global(save),
            button: MouseButton::Left,
            count: 1,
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
        let elsewhere = SafetyGate::drive().evaluate(&click(fakes::EMAIL), &repainted.ctx());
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
            count: 1,
        };
        assert_eq!(
            SafetyGate::drive().evaluate(&off, &world.ctx()),
            Verdict::Refuse(Refusal::Stale(Stale::OffDisplay))
        );
    }
}
