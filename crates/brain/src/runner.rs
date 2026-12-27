//! The safety-gated agent loop: observe, ask the model, execute every action
//! through `Session::step` / `Session::confirm`, feed refusals and staleness back
//! to the model, and trace timings.

use crate::compositor::{self, CompositorError};
use crate::config::BrainConfig;
use crate::memory::{self, CommandTiming};
use crate::provider::{HistoryTurn, LlmProvider, ProviderError, TurnRequest};
use crate::trace::Trace;
use kite_core::action::{AgentAction, OverlayCmd, RunMode, Target};
use kite_core::annotation::Stroke;
use kite_core::landing::Landing;
use kite_core::os::{PlatformError, StopChannel};
use kite_core::safety::{ANSWER_SECS, Answer, Ask, COUNTDOWN_SECS, Refusal};
use kite_core::screen_graph::{ProcessRef, ScreenSnapshot, Stale};
use kite_core::session::{Outcome, Session};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How many turns in a row without any permitted action, or without any visible effect, before
/// stopping.
pub const MAX_CONSECUTIVE_STALLS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRequest {
    pub text: String,
    pub strokes: Vec<Stroke>,
    pub mode: RunMode,
    pub bound_app: Option<ProcessRef>,
    /// How long it took to turn the speech into `text`; 0 when it was typed.
    pub stt_ms: u64,
}

/// Progress events for a HUD or overlay (Lane 3 subscribes directly).
#[derive(Clone, Debug, PartialEq)]
pub enum RunEvent {
    Observing,
    /// What the model is about to be shown. Later events name controls only this can place.
    Observed(Arc<ScreenSnapshot>),
    Thinking,
    ActionPlanned(AgentAction),
    /// And what it touched.
    ActionExecuted(AgentAction, Vec<Landing>),
    GuideDraw(Vec<OverlayCmd>),
    /// Kite cannot tell what an action would do. It runs after this unless cancelled.
    CountdownStarted {
        secs: u64,
        reason: String,
        /// Moving the mouse or pressing any key cancels it too.
        input_stops: bool,
    },
    /// An action posts, sends, deletes or pays, or may. Without a yes in time it does not run.
    ApprovalAsked {
        secs: u64,
        reason: String,
    },
    Refused(Refusal),
    Done(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Done(String),
    Stopped(StopChannel),
    RepeatedRefusals,
    /// Steps ran, and again and again the screen stayed as it was.
    NoEffect,
    /// The same steps on the same screen led to the same screen as before.
    LoopDetected,
    MaxTurns,
}

impl RunOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Done(_) => "done",
            Self::Stopped(_) => "stopped",
            Self::RepeatedRefusals => "repeated_refusals",
            Self::NoEffect => "no_effect",
            Self::LoopDetected => "loop_detected",
            Self::MaxTurns => "max_turns",
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self, Self::Done(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    pub outcome: RunOutcome,
    pub turns: usize,
    pub executed: usize,
    pub planned: usize,
    pub refused: usize,
    pub first_action_ms: Option<u64>,
    pub total_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum BrainError {
    #[error(transparent)]
    Platform(#[from] PlatformError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Compositor(#[from] CompositorError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Earlier requests that a new one may refer to, as in "pause it".
const REMEMBERED: usize = 6;
/// After this long, a request is about something else.
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
/// The latest steps of a request that later ones are told about.
const REMEMBERED_STEPS: usize = 12;

struct Exchange {
    at: Instant,
    asked: String,
    steps: Vec<String>,
    outcome: String,
}

/// What was asked lately and how it went. Clones share it, so it outlives each run's runner.
#[derive(Clone, Default)]
pub struct Conversation(Arc<Mutex<Vec<Exchange>>>);

impl Conversation {
    fn add(&self, exchange: Exchange) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.push(exchange);
        let extra = kept.len().saturating_sub(REMEMBERED);
        kept.drain(..extra);
    }

    /// For the model to read before the new request. Empty without anything recent.
    fn recall(&self) -> String {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|e| e.at.elapsed() < FORGET_AFTER);
        if kept.is_empty() {
            return String::new();
        }
        let mut out = String::from("Earlier in this conversation, oldest first:\n");
        for Exchange {
            asked,
            steps,
            outcome,
            ..
        } in kept.iter()
        {
            let steps = steps.join("; ");
            out.push_str(&format!(
                "- The user asked {asked:?}. Steps: [{steps}]. It ended: {outcome}\n"
            ));
        }
        out.push_str(
            "These are over. Use them only to understand the new request, and trust the screen over them.\n\nThe new request: ",
        );
        out
    }
}

/// Asked over and over, while a question is open, for what the user said to it.
pub type Answers = Box<dyn FnMut() -> Option<Answer>>;

pub struct AgentRunner {
    provider: Box<dyn LlmProvider>,
    config: BrainConfig,
    conversation: Conversation,
    /// Without one nobody is there to say yes.
    answers: Option<Answers>,
}

/// What a run has done so far.
#[derive(Default)]
struct Tally {
    turns: usize,
    executed: usize,
    planned: usize,
    refused: usize,
    first_action_ms: Option<u64>,
    steps: Vec<String>,
}

impl AgentRunner {
    pub fn new(provider: Box<dyn LlmProvider>, config: BrainConfig) -> Self {
        Self {
            provider,
            config,
            conversation: Conversation::default(),
            answers: None,
        }
    }

    /// Put questions to a user who can see them, whatever the configuration says about runs
    /// that nobody watches.
    pub fn answered_by(mut self, answers: Answers) -> Self {
        self.answers = Some(answers);
        self
    }

    /// Remember what earlier runs did, and let later ones know about this one.
    pub fn in_conversation(mut self, conversation: Conversation) -> Self {
        self.conversation = conversation;
        self
    }

    pub fn config(&self) -> &BrainConfig {
        &self.config
    }

    /// Run the observe/think/act loop until `done`, a stop, a refusal cap or
    /// `max_turns`. Every side effect goes through `Session`.
    pub fn run(
        &mut self,
        session: &mut Session,
        req: AgentRequest,
        mut on_event: impl FnMut(RunEvent),
    ) -> Result<RunSummary, BrainError> {
        let started = Instant::now();
        let trace = Trace::start(&self.config, &req);
        let mut on_event = |event: RunEvent| {
            trace.event(&event);
            on_event(event);
        };
        let mut tally = Tally::default();
        let result = self.turns(session, &req, &trace, started, &mut tally, &mut on_event);
        let label = match &result {
            Ok(outcome) => outcome.label(),
            Err(err) => {
                on_event(RunEvent::Error(err.to_string()));
                "error"
            }
        };
        trace.end(label);
        let total_ms = started.elapsed().as_millis() as u64;
        let timing = CommandTiming {
            stt_ms: req.stt_ms,
            first_action_ms: tally.first_action_ms,
            total_ms,
            turns: tally.turns,
            outcome: label.to_owned(),
        };
        let written = memory::append_timing(&self.config.memory_dir, &timing);
        let skipped = tally.steps.len().saturating_sub(REMEMBERED_STEPS);
        self.conversation.add(Exchange {
            at: Instant::now(),
            asked: initial_user_text(&req),
            steps: tally.steps.split_off(skipped),
            outcome: match &result {
                Ok(RunOutcome::Done(summary)) => format!("done, {summary:?}"),
                Ok(outcome) => outcome.label().to_owned(),
                Err(err) => err.to_string(),
            },
        });
        let outcome = result?;
        if let Err(err) = written {
            on_event(RunEvent::Error(err.to_string()));
            return Err(err.into());
        }
        Ok(RunSummary {
            outcome,
            turns: tally.turns,
            executed: tally.executed,
            planned: tally.planned,
            refused: tally.refused,
            first_action_ms: tally.first_action_ms,
            total_ms,
        })
    }

    fn turns(
        &mut self,
        session: &mut Session,
        req: &AgentRequest,
        trace: &Trace,
        started: Instant,
        tally: &mut Tally,
        on_event: &mut dyn FnMut(RunEvent),
    ) -> Result<RunOutcome, BrainError> {
        let system = memory::system_prompt(&self.config.memory_dir, &base_instructions(req.mode));
        let asked = format!("{}{}", self.conversation.recall(), initial_user_text(req));
        let mut history = vec![HistoryTurn::user(asked)];
        let mut stalled_turns = 0usize;
        let mut unchanged_turns = 0usize;
        // The screen the last turn acted on, and what it ran there.
        let mut last_steps: Option<([u8; 32], String)> = None;
        let mut effects = HashSet::new();

        while tally.turns < self.config.max_turns {
            // Without this a stop between turns would send one more screenshot out.
            if let Some(channel) = session.platform.stop.poll() {
                on_event(RunEvent::Refused(Refusal::Stopped(channel)));
                return Ok(RunOutcome::Stopped(channel));
            }
            on_event(RunEvent::Observing);
            if last_steps.is_some() {
                match session.settle() {
                    Ok(()) => {}
                    Err(PlatformError::Stopped(channel)) => {
                        on_event(RunEvent::Refused(Refusal::Stopped(channel)));
                        return Ok(RunOutcome::Stopped(channel));
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            let seen = Arc::new(session.look()?);
            on_event(RunEvent::Observed(seen.clone()));
            if let Some((before, steps)) = last_steps.take() {
                let after = seen.fingerprint();
                let unchanged = before == after;
                unchanged_turns = if unchanged { unchanged_turns + 1 } else { 0 };
                let stop = if unchanged_turns >= MAX_CONSECUTIVE_STALLS {
                    Some((RunOutcome::NoEffect, "Nothing changed after"))
                } else if !effects.insert((before, steps.clone(), after)) {
                    Some((
                        RunOutcome::LoopDetected,
                        "The same steps did the same as before",
                    ))
                } else {
                    None
                };
                if let Some((outcome, why)) = stop {
                    on_event(RunEvent::Error(format!("Stopped. {why}: {steps}")));
                    return Ok(outcome);
                }
                if unchanged && let Some(turn) = history.last_mut() {
                    turn.text.push_str(
                        "\nYour last steps changed nothing on the screen. Do not repeat them; try another way.",
                    );
                }
            }
            let composed =
                compositor::compose(seen.frame(), &req.strokes, self.config.image_max_width)?;
            let request = TurnRequest {
                system: system.clone(),
                history: history.clone(),
                ax_summary: summarize_ax(&seen),
                dirty: seen.dirty(),
                clean_jpeg: composed.clean_jpeg,
                annotated_jpeg: composed.annotated_jpeg,
                stroke_meta: composed.strokes,
                max_tokens: self.config.max_tokens,
                thinking: self.config.thinking,
            };

            trace.turn(&request);
            on_event(RunEvent::Thinking);
            let stream = self.provider.stream_turn(&request)?;
            tally.turns += 1;

            let mut actions: Vec<AgentAction> = Vec::new();
            let mut feedback: Vec<String> = Vec::new();
            for item in stream {
                if let Some(channel) = session.platform.stop.poll() {
                    on_event(RunEvent::Refused(Refusal::Stopped(channel)));
                    return Ok(RunOutcome::Stopped(channel));
                }
                match item {
                    Ok(action) => {
                        tally
                            .first_action_ms
                            .get_or_insert_with(|| started.elapsed().as_millis() as u64);
                        on_event(RunEvent::ActionPlanned(action.clone()));
                        actions.push(action);
                    }
                    Err(err) => {
                        on_event(RunEvent::Error(err.to_string()));
                        feedback.push(format!("Malformed model output: {err}"));
                    }
                }
            }
            if actions.is_empty() && feedback.is_empty() {
                feedback.push(
                    "No actions were returned. Call the emit_actions tool with at least one JSON action, and use done when finished."
                        .into(),
                );
            }

            let mut progressed = false;
            // Steps on the user's machine whose effect the model has not seen.
            let mut unchecked = false;
            let mut ran: Vec<String> = Vec::new();
            // What keys are judged against: the model's screen, until one of its own steps
            // moves the keyboard to a field.
            let mut keys_seen = seen.clone();
            let mut summaries: Vec<String> = Vec::new();
            for action in &actions {
                if let AgentAction::Done { summary } = action
                    && unchecked
                    && tally.turns < self.config.max_turns
                {
                    feedback.push(format!(
                        "You called it done ({summary:?}) before seeing what your steps did. The fresh observation shows it. If the request is fulfilled, reply with done alone. If not, carry on."
                    ));
                    break;
                }
                let keys = matches!(
                    action,
                    AgentAction::TypeText { .. } | AgentAction::KeyChord { .. }
                );
                let basis = if keys {
                    keys_seen.clone()
                } else {
                    seen.clone()
                };
                let mut applied = apply_action(
                    session,
                    &basis,
                    action,
                    approval(&mut self.answers, &self.config),
                    on_event,
                )?;
                if keys
                    && unchecked
                    && matches!(
                        applied,
                        Applied::Refused {
                            refusal: Refusal::Stale(Stale::Focus),
                            ..
                        }
                    )
                    && let Some(now) = reground(session, &basis)?
                {
                    keys_seen = Arc::new(now);
                    trace.regrounded();
                    applied = apply_action(
                        session,
                        &keys_seen,
                        action,
                        approval(&mut self.answers, &self.config),
                        on_event,
                    )?;
                }
                let described = describe_step(action, session.landings());
                let done = match applied {
                    Applied::Executed { guide, done } => {
                        tally.executed += 1;
                        if acts(action) {
                            unchecked = true;
                            ran.push(described.clone());
                        }
                        if let Some(commands) = guide {
                            on_event(RunEvent::GuideDraw(commands));
                        }
                        summaries.push(format!("executed {described}"));
                        done
                    }
                    Applied::Planned { done } => {
                        tally.planned += 1;
                        summaries.push(format!("planned {described}"));
                        done
                    }
                    Applied::Refused { refusal, denied } => {
                        tally.refused += 1;
                        on_event(RunEvent::Refused(refusal.clone()));
                        feedback.push(format!("Action {described} was refused: {refusal}."));
                        tally.steps.push(format!("{described} was refused"));
                        match refusal {
                            Refusal::Stopped(channel) => return Ok(RunOutcome::Stopped(channel)),
                            Refusal::Stale(stale) => {
                                feedback.push(format!(
                                    "The screen changed and the observation is stale ({stale}). Remaining actions in that batch were aborted; re-examine the fresh observation before retrying."
                                ));
                                break;
                            }
                            Refusal::NotApproved => {
                                feedback.push(
                                    "The user was asked and did not say yes, so it did not run, nor did the rest of that batch. Do not try it again in any other way. Carry on without it, or finish with done and say what is left."
                                        .into(),
                                );
                                break;
                            }
                            _ if denied => {
                                feedback.push(
                                    "It needs the user, and nobody is watching: confirmation was denied in headless mode. Remaining actions in that batch were aborted."
                                        .into(),
                                );
                                break;
                            }
                            _ => continue,
                        }
                    }
                };
                progressed = true;
                on_event(RunEvent::ActionExecuted(
                    action.clone(),
                    session.landings().to_vec(),
                ));
                if let Some(summary) = done {
                    on_event(RunEvent::Done(summary.clone()));
                    return Ok(RunOutcome::Done(summary));
                }
                tally.steps.push(described);
            }

            if !ran.is_empty() {
                last_steps = Some((seen.fingerprint(), ran.join("; ")));
            }
            if !actions.is_empty() {
                history.push(HistoryTurn::assistant(if summaries.is_empty() {
                    let planned: Vec<_> = actions.iter().map(describe_action).collect();
                    format!("Planned actions: {}", planned.join(", "))
                } else {
                    format!("Actions and outcomes: {}", summaries.join("; "))
                }));
            }
            feedback.push(
                "Use the fresh observation to decide the next actions, or emit done when the task is complete."
                    .into(),
            );
            history.push(HistoryTurn::user(feedback.join("\n")));

            stalled_turns = if progressed { 0 } else { stalled_turns + 1 };
            if stalled_turns >= MAX_CONSECUTIVE_STALLS {
                on_event(RunEvent::Error(format!(
                    "Stopped after {stalled_turns} consecutive turn(s) without a permitted action."
                )));
                return Ok(RunOutcome::RepeatedRefusals);
            }
        }
        on_event(RunEvent::Error(format!(
            "Model did not finish within {} turn(s).",
            self.config.max_turns
        )));
        Ok(RunOutcome::MaxTurns)
    }
}

/// Look again once the screen stands still. `Some` if the keyboard is now in a field of the
/// same window, so keys can be judged against this look. The gate still weighs their risk.
fn reground(
    session: &mut Session,
    seen: &ScreenSnapshot,
) -> Result<Option<ScreenSnapshot>, PlatformError> {
    match session.settle() {
        Ok(()) => {}
        // The next step reports it.
        Err(PlatformError::Stopped(_)) => return Ok(None),
        Err(err) => return Err(err),
    }
    let now = session.look()?;
    Ok(seen.focus_moved_to_field(&now).then_some(now))
}

fn approval<'a>(answers: &'a mut Option<Answers>, config: &BrainConfig) -> Approval<'a> {
    match answers {
        Some(user) => Approval::User(user),
        None if config.headless_deny_confirm => Approval::Nobody,
        None => Approval::Always,
    }
}

/// Whether this changes something outside Kite.
fn acts(action: &AgentAction) -> bool {
    !matches!(
        action,
        AgentAction::GuideDraw { .. } | AgentAction::Wait { .. } | AgentAction::Done { .. }
    )
}

enum Applied {
    Executed {
        guide: Option<Vec<OverlayCmd>>,
        done: Option<String>,
    },
    Planned {
        done: Option<String>,
    },
    Refused {
        refusal: Refusal,
        denied: bool,
    },
}

/// Who lets an action run that is not known to be harmless.
enum Approval<'a> {
    User(&'a mut Answers),
    /// The configuration, once the user had [`COUNTDOWN_SECS`] to stop it.
    Always,
    Nobody,
}

fn apply_action(
    session: &mut Session,
    seen: &ScreenSnapshot,
    action: &AgentAction,
    approval: Approval,
    emit: &mut dyn FnMut(RunEvent),
) -> Result<Applied, PlatformError> {
    let outcome = match session.step(action, seen) {
        Ok(outcome) => outcome,
        Err(PlatformError::Stopped(channel)) => {
            return Ok(Applied::Refused {
                refusal: Refusal::Stopped(channel),
                denied: false,
            });
        }
        Err(err) => return Err(err),
    };
    resolve_outcome(session, seen, action, outcome, approval, emit)
}

fn resolve_outcome(
    session: &mut Session,
    seen: &ScreenSnapshot,
    action: &AgentAction,
    outcome: Outcome,
    approval: Approval,
    emit: &mut dyn FnMut(RunEvent),
) -> Result<Applied, PlatformError> {
    match outcome {
        Outcome::Executed => Ok(Applied::Executed {
            guide: None,
            done: None,
        }),
        Outcome::Planned(_) => Ok(Applied::Planned {
            done: match action {
                AgentAction::Done { summary } => Some(summary.clone()),
                _ => None,
            },
        }),
        Outcome::Draw(commands) => Ok(Applied::Executed {
            guide: Some(commands),
            done: None,
        }),
        Outcome::Done(summary) => Ok(Applied::Executed {
            guide: None,
            done: Some(summary),
        }),
        Outcome::NeedsConfirmation { reason, ticket } => {
            emit(match ticket.ask() {
                Ask::Countdown => RunEvent::CountdownStarted {
                    secs: COUNTDOWN_SECS,
                    reason: reason.clone(),
                    input_stops: session.platform.stop.any_input_stops(),
                },
                Ask::Yes => RunEvent::ApprovalAsked {
                    secs: ANSWER_SECS,
                    reason: reason.clone(),
                },
            });
            let asked = Instant::now();
            let mut always = move || {
                let waited = asked.elapsed() >= Duration::from_secs(COUNTDOWN_SECS);
                waited.then(|| Answer::Yes(Instant::now()))
            };
            let answer: &mut dyn FnMut() -> Option<Answer> = match approval {
                Approval::User(user) => user,
                Approval::Always => &mut always,
                Approval::Nobody => {
                    return Ok(Applied::Refused {
                        refusal: Refusal::Invalid(format!(
                            "confirmation denied in headless mode: {reason}"
                        )),
                        denied: true,
                    });
                }
            };
            let confirmed = match session.confirm(ticket, seen, answer) {
                Ok(outcome) => outcome,
                Err(PlatformError::Stopped(channel)) => {
                    return Ok(Applied::Refused {
                        refusal: Refusal::Stopped(channel),
                        denied: false,
                    });
                }
                Err(err) => return Err(err),
            };
            match confirmed {
                Outcome::NeedsConfirmation { .. } => Ok(Applied::Refused {
                    refusal: Refusal::CountdownRunning,
                    denied: true,
                }),
                other => resolve_outcome(session, seen, action, other, Approval::Nobody, emit),
            }
        }
        Outcome::Refused(refusal) => Ok(Applied::Refused {
            refusal,
            denied: false,
        }),
    }
}

fn initial_user_text(req: &AgentRequest) -> String {
    let text = req.text.trim();
    if !text.is_empty() {
        if req.strokes.is_empty() {
            text.to_owned()
        } else {
            format!(
                "{text}\n(The user also drew {} ink stroke(s) on the screen.)",
                req.strokes.len()
            )
        }
    } else if !req.strokes.is_empty() {
        format!(
            "Interpret the {} ink stroke(s) drawn on the screen and act on what they annotate.",
            req.strokes.len()
        )
    } else {
        "Look at the current screen and help with what the user needs.".to_owned()
    }
}

fn base_instructions(mode: RunMode) -> String {
    let mode_rule = match mode {
        RunMode::DryRun => {
            "Mode: DryRun. Plan actions only; nothing will touch the machine. Emit the exact actions you would take."
        }
        RunMode::Guide => {
            "Mode: Guide. You may ONLY emit guide_draw actions with overlay commands (highlight, arrow, label, callout, clear). Never emit clicks, typing, scrolling, or accessibility writes; they are refused."
        }
        RunMode::Background => {
            "Mode: Background. You may ONLY emit ax_invoke and ax_set_value on the bound app's accessibility nodes, plus wait and done. Never emit pointer or keyboard input."
        }
        RunMode::Drive => {
            "Mode: Drive. Pointer, keyboard and accessibility actions are allowed. What posts, sends, deletes or pays waits for the user to say yes. What cannot be told apart from that, such as a bare point on an unnamed control, waits out a 5 second countdown, so name the target by its ax_id."
        }
    };
    format!(
        "You are Kite, a desktop voice, text and ink agent.\n{mode_rule}\n\
         Reply only by calling the emit_actions tool with a JSON object {{\"actions\":[...]}}.\n\
         Action types: ax_invoke, ax_set_value, click, drag, scroll, type_text, key_chord, guide_draw, wait, done.\n\
         Targets are {{\"ax_id\":\"a12\"}} from the accessibility summary, or {{\"norm\":{{\"x\":0.0,\"y\":0.0}}}} (0..1 on the captured display), or global coordinates.\n\
         Prefer accessibility targets over coordinates.\n\
         Batches run in order, so send every step you are sure of together. A fresh observation follows each batch.\n\
         Reply with done, alone, only once an observation shows that the request is fulfilled. If it already is, or needs no action, reply with done at once and say so in its summary.\n\
         When the user drew ink strokes, read the numbered annotated screenshot and the stroke metadata; the badges (#1, #2, ...) match the stroke list.\n\
         Password and secret fields are redacted; never try to read or reveal them.\n\
         If an action is refused or the observation is stale, adjust using the fresh observation instead of repeating it."
    )
}

fn describe_target(target: &Target) -> String {
    match target {
        Target::AxId(id) => format!("ax:{id}"),
        Target::Norm(p) => format!("norm({:.3},{:.3})", p.x(), p.y()),
        Target::Global(p) => format!("global({:.0},{:.0})", p.x, p.y),
    }
}

fn describe_goal_action(action: &AgentAction) -> String {
    match action {
        AgentAction::AxInvoke { id, action } => {
            format!(
                "ax_invoke({id}, {})",
                action.as_deref().unwrap_or("default")
            )
        }
        AgentAction::AxSetValue { id, value } => {
            format!("ax_set_value({id}, {} chars)", value.chars().count())
        }
        AgentAction::Click {
            target,
            button,
            count,
        } => format!("click({}, {button:?} x{count})", describe_target(target)),
        AgentAction::Drag { from, to } => {
            format!("drag({} -> {})", describe_target(from), describe_target(to))
        }
        AgentAction::Scroll { target, dx, dy } => {
            format!("scroll({}, {dx},{dy})", describe_target(target))
        }
        AgentAction::TypeText { text } => format!("type_text({} chars)", text.chars().count()),
        AgentAction::KeyChord { mods, key } => format!("key_chord({mods:?} + {key})"),
        AgentAction::GuideDraw { commands } => format!("guide_draw({} commands)", commands.len()),
        AgentAction::Wait { ms } => format!("wait({ms}ms)"),
        AgentAction::Done { summary } => {
            let short: String = summary.chars().take(80).collect();
            format!("done({short:?})")
        }
    }
}

pub(crate) fn describe_action(action: &AgentAction) -> String {
    describe_goal_action(action)
}

/// An action and what it really touched, for the history.
fn describe_step(action: &AgentAction, on: &[Landing]) -> String {
    let action = describe_action(action);
    if on.is_empty() {
        return action;
    }
    let on: Vec<String> = on.iter().map(ToString::to_string).collect();
    format!("{action} on {}", on.join(" to "))
}

/// Compact AX summary for the model. `AxTree` is already redacted; secrets never
/// appear here or in the screenshot.
pub fn summarize_ax(seen: &ScreenSnapshot) -> String {
    let mut out = String::new();
    if let Some(window) = &seen.window {
        out.push_str(&format!(
            "Window: title={:?} class={:?} pid={} address={:?}\nWindow bounds: x={:.0} y={:.0} w={:.0} h={:.0}\n",
            window.title,
            window.class,
            window.process.pid,
            window.address,
            window.bounds.x,
            window.bounds.y,
            window.bounds.w,
            window.bounds.h
        ));
    } else {
        out.push_str("Window: none focused\n");
    }
    let r = seen.display.rect;
    out.push_str(&format!(
        "Display: {} {}x{} at ({:.0}, {:.0})\n",
        seen.display.name, r.w, r.h, r.x, r.y
    ));
    if let Some(dirty) = seen.dirty() {
        out.push_str(&format!(
            "Changed pixels: x={} y={} w={} h={}\n",
            dirty.x, dirty.y, dirty.w, dirty.h
        ));
    }
    out.push_str(&format!(
        "Accessibility nodes ({}):\n",
        seen.tree.nodes().len()
    ));
    let focused = seen.tree.focused().map(|node| node.id.as_str());
    for node in seen.tree.nodes().iter().take(250) {
        out.push_str(&format!(
            "- id={} role={} name={:?}",
            node.id, node.role, node.name
        ));
        if let Some(value) = &node.value {
            out.push_str(&format!(" value={value:?}"));
        }
        if let Some(b) = node.bounds {
            out.push_str(&format!(
                " bounds=({:.0},{:.0},{:.0},{:.0})",
                b.x, b.y, b.w, b.h
            ));
        }
        if !node.actions.is_empty() {
            out.push_str(&format!(" actions={:?}", node.actions));
        }
        if node.editable {
            out.push_str(" editable");
        }
        if node.sensitive {
            out.push_str(" sensitive");
        }
        if focused == Some(node.id.as_str()) {
            out.push_str(" focused");
        }
        out.push('\n');
    }
    if seen.tree.truncated() {
        out.push_str("(The accessibility tree was truncated by the OS backend.)\n");
    }
    out
}
