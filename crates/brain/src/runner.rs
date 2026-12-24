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
use kite_core::os::{PlatformError, StopChannel};
use kite_core::safety::{COUNTDOWN_SECS, Refusal};
use kite_core::screen_graph::{ProcessRef, ScreenSnapshot};
use kite_core::session::{Outcome, Session};
use std::sync::Arc;
use std::time::Instant;

/// How many turns without any permitted action before stopping.
pub const MAX_CONSECUTIVE_STALLS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRequest {
    pub text: String,
    pub strokes: Vec<Stroke>,
    pub mode: RunMode,
    pub bound_app: Option<ProcessRef>,
}

/// Progress events for a HUD or overlay (Lane 3 subscribes directly).
#[derive(Clone, Debug, PartialEq)]
pub enum RunEvent {
    Observing,
    /// What the model is about to be shown. Later events name controls only this can place.
    Observed(Arc<ScreenSnapshot>),
    Thinking,
    ActionPlanned(AgentAction),
    ActionExecuted(AgentAction),
    GuideDraw(Vec<OverlayCmd>),
    CountdownStarted {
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
    MaxTurns,
}

impl RunOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Done(_) => "done",
            Self::Stopped(_) => "stopped",
            Self::RepeatedRefusals => "repeated_refusals",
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

pub struct AgentRunner {
    provider: Box<dyn LlmProvider>,
    config: BrainConfig,
    stt_ms: u64,
}

impl AgentRunner {
    pub fn new(provider: Box<dyn LlmProvider>, config: BrainConfig) -> Self {
        Self {
            provider,
            config,
            stt_ms: 0,
        }
    }

    pub fn with_stt_ms(mut self, stt_ms: u64) -> Self {
        self.stt_ms = stt_ms;
        self
    }

    pub fn set_stt_ms(&mut self, stt_ms: u64) {
        self.stt_ms = stt_ms;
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
        let system = memory::system_prompt(&self.config.memory_dir, &base_instructions(req.mode));
        let mut history = vec![HistoryTurn::user(initial_user_text(&req))];
        let mut turns = 0usize;
        let mut executed = 0usize;
        let mut planned = 0usize;
        let mut refused = 0usize;
        let mut first_action_ms: Option<u64> = None;
        let mut stalled_turns = 0usize;
        let mut outcome: Option<RunOutcome> = None;

        while turns < self.config.max_turns && outcome.is_none() {
            // Without this a stop between turns would send one more screenshot out.
            if let Some(channel) = session.platform.stop.poll() {
                on_event(RunEvent::Refused(Refusal::Stopped(channel)));
                outcome = Some(RunOutcome::Stopped(channel));
                break;
            }
            on_event(RunEvent::Observing);
            let seen = match session.observe() {
                Ok(seen) => Arc::new(seen),
                Err(err) => {
                    on_event(RunEvent::Error(err.to_string()));
                    let _ = finish_timing(
                        &trace,
                        &self.config,
                        self.stt_ms,
                        first_action_ms,
                        turns,
                        started,
                        "error",
                    );
                    return Err(BrainError::Platform(err));
                }
            };
            on_event(RunEvent::Observed(seen.clone()));
            let composed = match compositor::compose(
                seen.frame(),
                &req.strokes,
                self.config.image_max_width,
            ) {
                Ok(composed) => composed,
                Err(err) => {
                    on_event(RunEvent::Error(err.to_string()));
                    let _ = finish_timing(
                        &trace,
                        &self.config,
                        self.stt_ms,
                        first_action_ms,
                        turns,
                        started,
                        "error",
                    );
                    return Err(BrainError::Compositor(err));
                }
            };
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
            let stream = match self.provider.stream_turn(&request) {
                Ok(stream) => stream,
                Err(err) => {
                    on_event(RunEvent::Error(err.to_string()));
                    let _ = finish_timing(
                        &trace,
                        &self.config,
                        self.stt_ms,
                        first_action_ms,
                        turns,
                        started,
                        "error",
                    );
                    return Err(BrainError::Provider(err));
                }
            };
            turns += 1;

            let mut actions: Vec<AgentAction> = Vec::new();
            let mut protocol_errors: Vec<String> = Vec::new();
            for item in stream {
                if let Some(channel) = session.platform.stop.poll() {
                    on_event(RunEvent::Refused(Refusal::Stopped(channel)));
                    outcome = Some(RunOutcome::Stopped(channel));
                    break;
                }
                match item {
                    Ok(action) => {
                        if first_action_ms.is_none() {
                            first_action_ms = Some(started.elapsed().as_millis() as u64);
                        }
                        on_event(RunEvent::ActionPlanned(action.clone()));
                        actions.push(action);
                    }
                    Err(err) => {
                        on_event(RunEvent::Error(err.to_string()));
                        protocol_errors.push(err.to_string());
                    }
                }
            }

            if outcome.is_some() {
                break;
            }

            let mut turn_executed = 0usize;
            let mut turn_planned = 0usize;
            let mut summaries: Vec<String> = Vec::new();
            let mut feedback: Vec<String> = protocol_errors
                .iter()
                .map(|err| format!("Malformed model output: {err}"))
                .collect();
            let mut aborted = false;

            for action in &actions {
                if aborted {
                    break;
                }
                match apply_action(session, &seen, action, &self.config, &mut on_event) {
                    Ok(Applied::Executed { guide, done }) => {
                        executed += 1;
                        turn_executed += 1;
                        if let Some(commands) = guide {
                            on_event(RunEvent::GuideDraw(commands));
                        }
                        on_event(RunEvent::ActionExecuted(action.clone()));
                        summaries.push(format!("executed {}", describe_action(action)));
                        if let Some(summary) = done {
                            on_event(RunEvent::Done(summary.clone()));
                            outcome = Some(RunOutcome::Done(summary));
                            break;
                        }
                    }
                    Ok(Applied::Planned { done }) => {
                        planned += 1;
                        turn_planned += 1;
                        on_event(RunEvent::ActionExecuted(action.clone()));
                        summaries.push(format!("planned {}", describe_action(action)));
                        if let Some(summary) = done {
                            on_event(RunEvent::Done(summary.clone()));
                            outcome = Some(RunOutcome::Done(summary));
                            break;
                        }
                    }
                    Ok(Applied::Refused { refusal, denied }) => {
                        refused += 1;
                        on_event(RunEvent::Refused(refusal.clone()));
                        feedback.push(format!(
                            "Action {} was refused: {refusal}.",
                            describe_action(action)
                        ));
                        match &refusal {
                            Refusal::Stopped(channel) => {
                                outcome = Some(RunOutcome::Stopped(*channel));
                                aborted = true;
                            }
                            Refusal::Stale(stale) => {
                                feedback.push(format!(
                                    "The screen changed and the observation is stale ({stale}). Remaining actions in that batch were aborted; re-examine the fresh observation before retrying."
                                ));
                                aborted = true;
                            }
                            _ => {
                                if denied {
                                    feedback.push(
                                        "Destructive action confirmation was denied in headless mode; remaining actions in that batch were aborted."
                                            .into(),
                                    );
                                    aborted = true;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        on_event(RunEvent::Error(err.to_string()));
                        let _ = finish_timing(
                            &trace,
                            &self.config,
                            self.stt_ms,
                            first_action_ms,
                            turns,
                            started,
                            "error",
                        );
                        return Err(BrainError::Platform(err));
                    }
                }
            }

            if outcome.is_some() {
                break;
            }

            if !actions.is_empty() {
                let assistant = if summaries.is_empty() {
                    format!(
                        "Planned actions: {}",
                        actions
                            .iter()
                            .map(describe_action)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                } else {
                    format!("Actions and outcomes: {}", summaries.join("; "))
                };
                history.push(HistoryTurn::assistant(assistant));
            }
            if actions.is_empty() && protocol_errors.is_empty() {
                feedback.push(
                    "No actions were returned. Call the emit_actions tool with at least one JSON action, and use done when finished."
                        .into(),
                );
            }
            let mut next = feedback.join("\n");
            if !next.is_empty() {
                next.push('\n');
            }
            next.push_str(
                "Use the fresh observation to decide the next actions, or emit done when the task is complete.",
            );
            history.push(HistoryTurn::user(next));

            let progressed = turn_executed + turn_planned > 0;
            if progressed {
                stalled_turns = 0;
            } else {
                stalled_turns += 1;
                if stalled_turns >= MAX_CONSECUTIVE_STALLS {
                    let message = format!(
                        "Stopped after {stalled_turns} consecutive turn(s) without a permitted action."
                    );
                    on_event(RunEvent::Error(message));
                    outcome = Some(RunOutcome::RepeatedRefusals);
                    break;
                }
            }
        }

        let final_outcome = match outcome {
            Some(outcome) => outcome,
            None => {
                on_event(RunEvent::Error(format!(
                    "Model did not finish within {} turn(s).",
                    self.config.max_turns
                )));
                RunOutcome::MaxTurns
            }
        };
        let total_ms = match finish_timing(
            &trace,
            &self.config,
            self.stt_ms,
            first_action_ms,
            turns,
            started,
            final_outcome.label(),
        ) {
            Ok(total_ms) => total_ms,
            Err(err) => {
                on_event(RunEvent::Error(err.to_string()));
                return Err(err);
            }
        };
        Ok(RunSummary {
            outcome: final_outcome,
            turns,
            executed,
            planned,
            refused,
            first_action_ms,
            total_ms,
        })
    }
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

fn apply_action(
    session: &mut Session,
    seen: &ScreenSnapshot,
    action: &AgentAction,
    config: &BrainConfig,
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
    resolve_outcome(session, seen, action, outcome, config, emit)
}

fn resolve_outcome(
    session: &mut Session,
    seen: &ScreenSnapshot,
    action: &AgentAction,
    outcome: Outcome,
    config: &BrainConfig,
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
        Outcome::NeedsConfirmation {
            countdown_secs,
            reason,
            ticket,
        } => {
            emit(RunEvent::CountdownStarted {
                secs: countdown_secs,
                reason: reason.clone(),
            });
            if config.headless_deny_confirm {
                return Ok(Applied::Refused {
                    refusal: Refusal::Invalid(format!(
                        "confirmation denied in headless mode: {reason}"
                    )),
                    denied: true,
                });
            }
            let confirmed = match session.confirm(ticket, seen) {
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
                other => resolve_outcome(session, seen, action, other, config, emit),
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
            "Mode: Drive. Pointer, keyboard and accessibility actions are allowed. Destructive actions wait out a 5 second stop-interruptible countdown."
        }
    };
    format!(
        "You are Kite, a desktop voice, text and ink agent.\n{mode_rule}\n\
         Reply only by calling the emit_actions tool with a JSON object {{\"actions\":[...]}}.\n\
         Action types: ax_invoke, ax_set_value, click, drag, scroll, type_text, key_chord, guide_draw, wait, done.\n\
         Targets are {{\"ax_id\":\"a12\"}} from the accessibility summary, or {{\"norm\":{{\"x\":0.0,\"y\":0.0}}}} (0..1 on the captured display), or global coordinates.\n\
         Prefer accessibility targets over coordinates. Batches run in order; finish with a done action.\n\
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

fn finish_timing(
    trace: &Trace,
    config: &BrainConfig,
    stt_ms: u64,
    first_action_ms: Option<u64>,
    turns: usize,
    started: Instant,
    outcome: &str,
) -> Result<u64, BrainError> {
    trace.end(outcome);
    let total_ms = started.elapsed().as_millis() as u64;
    let timing = CommandTiming {
        stt_ms,
        first_action_ms,
        total_ms,
        turns,
        outcome: outcome.to_owned(),
    };
    memory::append_timing(&config.memory_dir, &timing).map_err(BrainError::Io)?;
    Ok(total_ms)
}

/// Sanity constant exposed for tests: the destructive countdown is 5 seconds.
pub const DESTRUCTIVE_COUNTDOWN_SECS: u64 = COUNTDOWN_SECS;
