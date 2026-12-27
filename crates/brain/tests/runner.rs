//! End-to-end loop tests over the deterministic fake desktop and scripted provider.

use kite_brain::config::BrainConfig;
use kite_brain::memory::{CommandTiming, history_path};
use kite_brain::provider::ScriptedFakeProvider;
use kite_brain::runner::{
    AgentRequest, AgentRunner, Conversation, RunEvent, RunOutcome, RunSummary,
};
use kite_brain::trace;
use kite_core::action::{AgentAction, MouseButton, OverlayCmd, RunMode, Target};
use kite_core::coords::GlobalPt;
use kite_core::fakes::{
    self, APP, DELETE, EMAIL, FAKE_SECRET, FakeAccessibility, FakeInputInjector, FakeScreenCapture,
    FakeStopMonitor, PASSWORD, SAVE,
};
use kite_core::os::{AxOp, InputOp, StopChannel};
use kite_core::safety::{Answer, Refusal, SafetyGate};
use kite_core::screen_graph::{PixelRect, Stale};
use kite_core::session::Session;
use std::cell::RefCell;
use std::rc::Rc;

struct Rig {
    session: Session,
    screen: FakeScreenCapture,
    ax: FakeAccessibility,
    input: FakeInputInjector,
    stop: FakeStopMonitor,
    memory: tempfile::TempDir,
}

impl Rig {
    fn new(gate: SafetyGate) -> Self {
        let screen = FakeScreenCapture::default();
        let ax = FakeAccessibility::default();
        let input = FakeInputInjector::default();
        let stop = FakeStopMonitor::default();
        let mut platform = fakes::platform();
        platform.capture = Box::new(screen.clone());
        platform.accessibility = Box::new(ax.clone());
        platform.input = Box::new(input.clone());
        platform.stop = Box::new(stop.clone());
        Self {
            session: Session::new(platform, gate),
            screen,
            ax,
            input,
            stop,
            memory: tempfile::tempdir().unwrap(),
        }
    }

    fn config(&self) -> BrainConfig {
        BrainConfig {
            memory_dir: self.memory.path().to_path_buf(),
            ..BrainConfig::default()
        }
    }
}

fn click(id: &str) -> AgentAction {
    AgentAction::Click {
        target: Target::AxId(id.into()),
        button: MouseButton::Left,
        count: 1,
    }
}

/// A click on a spot of the window that has nothing in it.
fn nowhere() -> AgentAction {
    AgentAction::Click {
        target: Target::Global(GlobalPt {
            x: 2700.0,
            y: 400.0,
        }),
        button: MouseButton::Left,
        count: 1,
    }
}

fn done(summary: &str) -> AgentAction {
    AgentAction::Done {
        summary: summary.into(),
    }
}

fn run(
    rig: &mut Rig,
    config: BrainConfig,
    provider: &ScriptedFakeProvider,
    request: AgentRequest,
) -> (RunSummary, Vec<RunEvent>) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let mut runner = AgentRunner::new(Box::new(provider.clone()), config);
    let summary = runner
        .run(&mut rig.session, request, move |event| {
            sink.borrow_mut().push(event);
        })
        .unwrap();
    let events = events.borrow().clone();
    (summary, events)
}

fn request(text: &str, mode: RunMode) -> AgentRequest {
    AgentRequest {
        text: text.into(),
        strokes: vec![],
        mode,
        bound_app: None,
        stt_ms: 0,
    }
}

fn last_timing(rig: &Rig) -> CommandTiming {
    let text = std::fs::read_to_string(history_path(rig.memory.path())).unwrap();
    let line = text.lines().last().unwrap();
    serde_json::from_str(line).unwrap()
}

#[test]
fn a_run_leaves_a_trace_without_typed_text_and_shows_up_in_the_report() {
    let mut rig = Rig::new(SafetyGate::guide());
    let typed = AgentAction::TypeText {
        text: "hunter2".into(),
    };
    let provider = ScriptedFakeProvider::new(vec![vec![typed.clone()], vec![done("ok")]]);
    let config = rig.config();
    let asked = request("click save", RunMode::Guide);
    run(&mut rig, config.clone(), &provider, asked.clone());

    let dir = trace::traces_dir(rig.memory.path());
    let folder = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
    let steps = std::fs::read_to_string(folder.path().join("trace.jsonl")).unwrap();
    assert!(steps.contains("click save") && steps.contains("type_text(7 chars)"));
    assert!(!steps.contains("hunter2"));
    let files = std::fs::read_dir(folder.path()).unwrap().count();
    assert_eq!(files, 3, "the steps and a picture for each turn");
    let report = trace::report(&dir).unwrap();
    assert!(report.contains("100%") && report.contains("Guide mode does not permit"));

    let off = BrainConfig {
        traces: false,
        ..config
    };
    let provider = ScriptedFakeProvider::new(vec![vec![done("ok")]]);
    run(&mut rig, off, &provider, asked);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn dry_run_plans_every_action_and_injects_nothing() {
    let mut rig = Rig::new(SafetyGate::dry_run());
    let provider = ScriptedFakeProvider::new(vec![vec![
        click(SAVE),
        AgentAction::AxSetValue {
            id: EMAIL.into(),
            value: "new@example.com".into(),
        },
        done("planned"),
    ]]);
    let config = rig.config();
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("click save", RunMode::DryRun),
    );
    assert_eq!(summary.outcome, RunOutcome::Done("planned".into()));
    assert_eq!(summary.planned, 3);
    assert_eq!(summary.executed, 0);
    assert_eq!(summary.refused, 0);
    assert_eq!(summary.turns, 1);
    assert!(rig.input.0.borrow().is_empty());
    assert!(rig.ax.0.borrow().performed.is_empty());
    assert_eq!(provider.request_count(), 1);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::ActionPlanned(_)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::Done(s) if s == "planned"))
    );
    assert!(!events.iter().any(|e| matches!(e, RunEvent::Refused(_))));

    let timing = last_timing(&rig);
    assert_eq!(timing.turns, 1);
    assert_eq!(timing.outcome, "done");
    assert!(timing.first_action_ms.is_some());
}

#[test]
fn guide_draws_and_refuses_a_sneaked_click() {
    let mut rig = Rig::new(SafetyGate::guide());
    let overlay = vec![OverlayCmd::Highlight {
        target: Target::AxId(SAVE.into()),
    }];
    let provider = ScriptedFakeProvider::new(vec![vec![
        AgentAction::GuideDraw {
            commands: overlay.clone(),
        },
        click(SAVE),
        done("guided"),
    ]]);
    let config = rig.config();
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("show me save", RunMode::Guide),
    );
    assert_eq!(summary.outcome, RunOutcome::Done("guided".into()));
    assert_eq!(summary.refused, 1);
    assert_eq!(summary.executed, 2);
    assert_eq!(
        events.iter().find(|e| matches!(e, RunEvent::GuideDraw(_))),
        Some(&RunEvent::GuideDraw(overlay))
    );
    assert!(events.contains(&RunEvent::Refused(Refusal::Mode(RunMode::Guide))));
    assert!(rig.input.0.borrow().is_empty());
    assert!(rig.ax.0.borrow().performed.is_empty());
}

#[test]
fn background_acts_through_ax_only_and_refuses_pointer_input() {
    let mut rig = Rig::new(SafetyGate::background(APP));
    let steps = vec![
        AgentAction::AxSetValue {
            id: EMAIL.into(),
            value: "new@example.com".into(),
        },
        click(SAVE),
    ];
    let provider = ScriptedFakeProvider::new(vec![steps, vec![done("updated email")]]);
    let mut req = request("update the email", RunMode::Background);
    req.bound_app = Some(APP);
    let config = rig.config();
    let (summary, events) = run(&mut rig, config, &provider, req);
    assert_eq!(summary.outcome, RunOutcome::Done("updated email".into()));
    assert_eq!(summary.refused, 1);
    assert_eq!(summary.executed, 2);
    assert!(rig.input.0.borrow().is_empty());
    let ax = rig.ax.0.borrow();
    assert!(matches!(
        ax.performed.as_slice(),
        [AxOp::SetValue { id, value }] if id == EMAIL && value == "new@example.com"
    ));
    assert!(
        ax.nodes
            .iter()
            .find(|n| n.id == EMAIL)
            .and_then(|n| n.value.as_deref())
            == Some("new@example.com")
    );
    assert!(events.contains(&RunEvent::Refused(Refusal::Mode(RunMode::Background))));
}

#[test]
fn drive_runs_actions_and_stops_mid_batch_when_the_stop_monitor_fires() {
    let mut rig = Rig::new(SafetyGate::drive());
    let provider = ScriptedFakeProvider::new(vec![vec![
        click(SAVE),
        click(EMAIL),
        done("should not run"),
    ]]);
    let stop = rig.stop.clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let mut runner = AgentRunner::new(Box::new(provider.clone()), rig.config());
    let summary = runner
        .run(
            &mut rig.session,
            request("click save", RunMode::Drive),
            move |event| {
                if let RunEvent::ActionExecuted(action, _) = &event
                    && matches!(action, AgentAction::Click { target: Target::AxId(id), .. } if id == SAVE)
                {
                    stop.0.borrow_mut().fired = Some(StopChannel::StopFile);
                }
                sink.borrow_mut().push(event);
            },
        )
        .unwrap();
    assert_eq!(summary.outcome, RunOutcome::Stopped(StopChannel::StopFile));
    assert_eq!(summary.executed, 1);
    assert_eq!(summary.refused, 1);
    assert_eq!(summary.turns, 1);
    let ops = rig.input.0.borrow().clone();
    assert_eq!(ops.len(), 1, "only the first click ran: {ops:?}");
    assert!(matches!(
        ops[0],
        InputOp::Click { at, button: MouseButton::Left, count: 1 }
            if at.x == 2140.0 && at.y == 116.0
    ));
    let events = events.borrow().clone();
    assert!(events.contains(&RunEvent::Refused(Refusal::Stopped(StopChannel::StopFile))));
    assert!(!events.iter().any(|e| matches!(e, RunEvent::Done(_))));
    assert_eq!(last_timing(&rig).outcome, "stopped");
}

#[test]
fn drive_aborts_stale_batch_feeds_it_back_and_reobserves() {
    let mut rig = Rig::new(SafetyGate::drive());
    let provider = ScriptedFakeProvider::new(vec![
        vec![click(SAVE), click(EMAIL), done("fresh")],
        vec![done("after stale")],
    ]);
    let screen = rig.screen.clone();
    provider.set_hook(move |index, _request| {
        if index == 0 {
            screen.0.borrow_mut().window.as_mut().unwrap().address = "0xpopup".into();
        }
    });
    let config = rig.config();
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("click save", RunMode::Drive),
    );
    assert_eq!(summary.outcome, RunOutcome::Done("after stale".into()));
    assert_eq!(summary.turns, 2);
    assert_eq!(summary.refused, 1);
    assert_eq!(provider.request_count(), 2);
    assert!(rig.input.0.borrow().is_empty());
    assert!(events.contains(&RunEvent::Refused(Refusal::Stale(Stale::Window))));
    let requests = provider.requests();
    let second = &requests[1];
    assert!(second.ax_summary.contains("0xpopup"));
    assert!(
        second
            .history
            .iter()
            .any(|turn| turn.text.to_lowercase().contains("stale")),
        "{:?}",
        second.history
    );
    assert!(
        !second
            .history
            .iter()
            .any(|turn| turn.text.contains("should not"))
    );
    let timing = last_timing(&rig);
    assert_eq!(timing.turns, 2);
    assert_eq!(timing.outcome, "done");
}

#[test]
fn drive_headless_confirmation_is_denied_without_sleeping() {
    let mut rig = Rig::new(SafetyGate::drive());
    let mut config = rig.config();
    config.headless_deny_confirm = true;
    let provider = ScriptedFakeProvider::new(vec![
        vec![click(DELETE), done("should not run")],
        vec![done("cancelled")],
    ]);
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("delete account", RunMode::Drive),
    );
    assert_eq!(rig.stop.0.borrow().questions, 0, "nobody was there to ask");
    assert_eq!(summary.outcome, RunOutcome::Done("cancelled".into()));
    assert_eq!(summary.turns, 2);
    assert_eq!(summary.refused, 1);
    assert!(rig.input.0.borrow().is_empty());
    assert!(events.iter().any(|e| matches!(
        e,
        RunEvent::ApprovalAsked { reason, .. } if reason.contains("Delete account")
    )));
    assert!(events.iter().any(|e| matches!(e, RunEvent::Refused(_))));
    let requests = provider.requests();
    assert!(
        requests[1]
            .history
            .iter()
            .any(|turn| turn.text.contains("denied in headless mode")),
        "{:?}",
        requests[1].history
    );
}

#[test]
fn drive_confirmation_calls_session_confirm_and_obeys_stop() {
    let mut rig = Rig::new(SafetyGate::drive());
    let mut config = rig.config();
    config.headless_deny_confirm = false;
    let provider = ScriptedFakeProvider::new(vec![
        vec![nowhere(), done("should not run")],
        vec![done("unused")],
    ]);
    let stop = rig.stop.clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let mut runner = AgentRunner::new(Box::new(provider.clone()), config);
    let summary = runner
        .run(
            &mut rig.session,
            request("delete account", RunMode::Drive),
            move |event| {
                if matches!(event, RunEvent::CountdownStarted { .. }) {
                    stop.0.borrow_mut().fired = Some(StopChannel::StopFile);
                }
                sink.borrow_mut().push(event);
            },
        )
        .unwrap();
    assert!(rig.stop.0.borrow().ignored < 5, "it waited on");
    assert_eq!(summary.outcome, RunOutcome::Stopped(StopChannel::StopFile));
    assert_eq!(summary.turns, 1);
    assert!(rig.input.0.borrow().is_empty());
    assert_eq!(provider.request_count(), 1);
    let events = events.borrow().clone();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::CountdownStarted { secs: 5, .. }))
    );
    assert!(events.contains(&RunEvent::Refused(Refusal::Stopped(StopChannel::StopFile))));
}

#[test]
fn repeated_refusals_and_max_turns_stop_and_write_timing() {
    let mut rig = Rig::new(SafetyGate::guide());
    let provider = ScriptedFakeProvider::new((0..5).map(|_| vec![click(SAVE)]).collect::<Vec<_>>());
    let config = rig.config();
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("do it", RunMode::Guide),
    );
    assert_eq!(summary.outcome, RunOutcome::RepeatedRefusals);
    assert_eq!(summary.turns, 3);
    assert_eq!(summary.refused, 3);
    assert_eq!(provider.request_count(), 3);
    assert!(events.iter().any(|e| matches!(e, RunEvent::Error(_))));
    assert_eq!(last_timing(&rig).outcome, "repeated_refusals");

    let mut rig = Rig::new(SafetyGate::guide());
    let mut config = rig.config();
    config.max_turns = 2;
    let provider = ScriptedFakeProvider::new(vec![
        vec![AgentAction::GuideDraw {
            commands: vec![OverlayCmd::Clear],
        }],
        vec![AgentAction::GuideDraw {
            commands: vec![OverlayCmd::Clear],
        }],
        vec![done("unreached")],
    ]);
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("keep going", RunMode::Guide),
    );
    assert_eq!(summary.outcome, RunOutcome::MaxTurns);
    assert_eq!(summary.turns, 2);
    assert_eq!(summary.executed, 2);
    assert_eq!(provider.request_count(), 2);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::Error(msg) if msg.contains("2 turn")))
    );
    let timing = last_timing(&rig);
    assert_eq!(timing.turns, 2);
    assert_eq!(timing.outcome, "max_turns");
}

#[test]
fn scripted_provider_never_receives_password_secrets_or_unredacted_pixels() {
    let mut rig = Rig::new(SafetyGate::drive());
    // Paint the password field with bright magenta on the "real" screen.
    rig.screen.0.borrow_mut().frame.fill(
        PixelRect {
            x: 120,
            y: 210,
            w: 200,
            h: 32,
        },
        [255, 0, 255],
    );
    let provider = ScriptedFakeProvider::new(vec![vec![done("ok")]]);
    let mut request = request("change the password", RunMode::Drive);
    request.bound_app = Some(APP);
    let config = rig.config();
    let (summary, _events) = run(&mut rig, config, &provider, request);
    assert!(summary.outcome.is_done());
    let captured = provider.last_request().unwrap();
    assert!(!captured.system.contains(FAKE_SECRET));
    assert!(!captured.ax_summary.contains(FAKE_SECRET));
    assert!(
        captured.ax_summary.contains("[redacted]"),
        "{}",
        captured.ax_summary
    );
    for turn in &captured.history {
        assert!(!turn.text.contains(FAKE_SECRET), "{:?}", turn);
    }
    // Password node is redacted in the summary and marked sensitive.
    let password_line = captured
        .ax_summary
        .lines()
        .find(|line| line.contains(&format!("id={PASSWORD}")))
        .unwrap();
    assert!(password_line.contains("sensitive"), "{password_line}");
    assert!(password_line.contains("[redacted]"), "{password_line}");

    let image = image::load_from_memory_with_format(&captured.clean_jpeg, image::ImageFormat::Jpeg)
        .unwrap()
        .to_rgb8();
    assert_eq!(image.dimensions(), (1280, 720));
    // Scaled password rect was x=80..213, y=140..161 before redaction; it must be black.
    for y in [148, 152, 156] {
        for x in [100, 146, 190] {
            let px = image.get_pixel(x, y).0;
            assert!(
                px.iter().all(|&c| c < 20),
                "password pixel ({x},{y}) was {px:?}"
            );
        }
    }
    // Magenta from the unredacted screen must not survive anywhere.
    let magenta = image
        .pixels()
        .filter(|p| p.0[0] > 180 && p.0[2] > 180 && p.0[1] < 90)
        .count();
    assert_eq!(magenta, 0);
    // An ordinary background pixel is the fake desktop's grey.
    let bg = image.get_pixel(700, 500).0;
    assert!(bg.iter().all(|&c| c > 15 && c < 60), "{bg:?}");
    // Timing logs contain no request or secret text.
    let history = std::fs::read_to_string(history_path(rig.memory.path())).unwrap();
    assert!(!history.contains(FAKE_SECRET));
    assert!(!history.contains("change the password"));
}

#[test]
fn timing_file_accumulates_runs_with_stt_ms() {
    let mut rig = Rig::new(SafetyGate::dry_run());
    let provider = ScriptedFakeProvider::new(vec![vec![done("one")], vec![done("two")]]);
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let mut runner = AgentRunner::new(Box::new(provider.clone()), rig.config());
    let summary = runner
        .run(
            &mut rig.session,
            AgentRequest {
                stt_ms: 37,
                ..request("first", RunMode::DryRun)
            },
            move |event| sink.borrow_mut().push(event),
        )
        .unwrap();
    assert!(summary.outcome.is_done());
    let timing = last_timing(&rig);
    assert_eq!(timing.stt_ms, 37);
    assert!(timing.first_action_ms.is_some());
    assert!(timing.total_ms >= timing.first_action_ms.unwrap());
}

#[test]
fn malformed_model_output_is_fed_back_and_recovered() {
    let mut rig = Rig::new(SafetyGate::dry_run());
    let provider = ScriptedFakeProvider::default();
    provider.push_raw_turn(vec![Err(kite_brain::provider::ProviderError::Protocol(
        "malformed action JSON: expected value".into(),
    ))]);
    provider.push_turn(vec![done("recovered")]);
    let config = rig.config();
    let (summary, events) = run(
        &mut rig,
        config,
        &provider,
        request("hello", RunMode::DryRun),
    );
    assert_eq!(summary.outcome, RunOutcome::Done("recovered".into()));
    assert_eq!(summary.turns, 2);
    assert!(events.iter().any(|event| matches!(
        event,
        RunEvent::Error(message) if message.contains("malformed action JSON")
    )));
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .history
            .iter()
            .any(|turn| turn.text.contains("Malformed model output")),
        "{:?}",
        requests[1].history
    );
    assert_eq!(last_timing(&rig).outcome, "done");
}

#[test]
fn a_stop_while_the_model_answers_ends_the_run_there() {
    // Once with an action still to come, once with an answer that contains none.
    for turn in [vec![click(SAVE)], vec![]] {
        let mut rig = Rig::new(SafetyGate::drive());
        let provider = ScriptedFakeProvider::new(vec![turn, vec![done("too late")]]);
        let stop = rig.stop.clone();
        let mut runner = AgentRunner::new(Box::new(provider.clone()), rig.config());
        let summary = runner
            .run(
                &mut rig.session,
                request("save", RunMode::Drive),
                move |event| {
                    if event == RunEvent::Thinking {
                        stop.0.borrow_mut().fired = Some(StopChannel::User);
                    }
                },
            )
            .unwrap();
        assert_eq!(summary.outcome, RunOutcome::Stopped(StopChannel::User));
        assert_eq!(provider.request_count(), 1, "nothing more is sent out");
        assert!(rig.input.0.borrow().is_empty());
    }
}

#[test]
fn done_counts_only_after_a_look_at_what_the_steps_did() {
    let mut rig = Rig::new(SafetyGate::drive());
    let provider = ScriptedFakeProvider::new(vec![
        vec![click(SAVE), done("saved")],
        vec![click(EMAIL), done("really saved")],
        vec![done("checked")],
    ]);
    let config = rig.config();
    let asked = request("save it", RunMode::Drive);
    let (summary, events) = run(&mut rig, config, &provider, asked);
    assert_eq!(summary.outcome, RunOutcome::Done("checked".into()));
    assert_eq!(rig.input.0.borrow().len(), 2);
    let ends = events.iter().filter(|e| matches!(e, RunEvent::Done(_)));
    assert_eq!(ends.count(), 1);
    let requests = provider.requests();
    let told = &requests[1].history.last().unwrap().text;
    assert!(told.contains("\"saved\""), "{told}");

    // The last turn allowed cannot be followed by a look, so its word is taken.
    let provider = ScriptedFakeProvider::new(vec![vec![click(SAVE), done("saved")]]);
    let config = BrainConfig {
        max_turns: 1,
        ..rig.config()
    };
    let asked = request("save it", RunMode::Drive);
    let (summary, _) = run(&mut rig, config, &provider, asked);
    assert_eq!(summary.outcome, RunOutcome::Done("saved".into()));
}

#[test]
fn a_run_knows_what_was_asked_and_done_before_it() {
    let mut rig = Rig::new(SafetyGate::drive());
    let conversation = Conversation::default();
    let mut asked = Vec::new();
    for n in 1..=8 {
        let provider = ScriptedFakeProvider::new(vec![vec![click(SAVE)], vec![done("saved")]]);
        AgentRunner::new(Box::new(provider.clone()), rig.config())
            .in_conversation(conversation.clone())
            .run(
                &mut rig.session,
                request(&format!("request {n}"), RunMode::Drive),
                |_| {},
            )
            .unwrap();
        asked.push(provider.requests()[0].history[0].text.clone());
    }
    assert_eq!(asked[0], "request 1", "nothing came before it");
    assert!(asked[1].ends_with("request 2"));
    for part in ["request 1", "click(ax:", "\"saved\""] {
        assert!(asked[1].contains(part), "{part} in {}", asked[1]);
    }
    assert!(asked[7].contains("request 2") && !asked[7].contains("request 1\""));
}

#[test]
fn what_an_action_touched_is_the_same_in_the_history_and_the_trace() {
    let mut rig = Rig::new(SafetyGate::drive());
    let provider = ScriptedFakeProvider::new(vec![
        vec![click(DELETE), done("not yet")],
        vec![click(SAVE)],
        vec![done("saved")],
    ]);
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let config = rig.config();
    let mut runner = AgentRunner::new(Box::new(provider.clone()), config)
        .answered_by(Box::new(|| Some(Answer::No)));
    let summary = runner
        .run(
            &mut rig.session,
            request("tidy up", RunMode::Drive),
            move |event| sink.borrow_mut().push(event),
        )
        .unwrap();
    assert_eq!(summary.outcome, RunOutcome::Done("saved".into()));
    assert_eq!(rig.input.0.borrow().len(), 1);
    let requests = provider.requests();
    let told = |turn: usize, words: &str| {
        let history = &requests[turn].history;
        assert!(
            history.iter().any(|t| t.text.contains(words)),
            "{history:?}"
        );
    };
    told(1, "on button \"Delete account\"");
    told(1, "did not say yes");
    told(2, "on button \"Save\"");
    let traces = rig.memory.path().join("traces");
    let run = std::fs::read_dir(traces).unwrap().next().unwrap().unwrap();
    let trace = std::fs::read_to_string(run.path().join("trace.jsonl")).unwrap();
    let did = trace.lines().find(|l| l.contains("\"did\"")).unwrap();
    assert!(did.contains(r#""name":"Save""#), "{did}");
}

/// Run one batch that clicks Save, then types, where the click leaves the keyboard on `focus`
/// in the window at `window`.
fn click_then_type(focus: &'static str, window: &'static str) -> (RunSummary, Vec<InputOp>) {
    let mut rig = Rig::new(SafetyGate::drive());
    set_focus(&rig.ax, SAVE);
    let typed = AgentAction::TypeText { text: "me".into() };
    let provider = ScriptedFakeProvider::new(vec![vec![click(SAVE), typed], vec![done("ok")]]);
    let (ax, screen) = (rig.ax.clone(), rig.screen.clone());
    let mut runner = AgentRunner::new(Box::new(provider), rig.config());
    let summary = runner
        .run(
            &mut rig.session,
            request("type me", RunMode::Drive),
            move |event| {
                if matches!(
                    event,
                    RunEvent::ActionExecuted(AgentAction::Click { .. }, _)
                ) {
                    set_focus(&ax, focus);
                    screen.0.borrow_mut().window.as_mut().unwrap().address = window.into();
                }
            },
        )
        .unwrap();
    let ops = rig.input.0.borrow().clone();
    (summary, ops)
}

fn set_focus(ax: &FakeAccessibility, id: &str) {
    for node in &mut ax.0.borrow_mut().nodes {
        node.focused = node.id == id;
    }
}

#[test]
fn keys_follow_kites_own_step_only_into_a_field_of_the_same_window() {
    let (summary, ops) = click_then_type(EMAIL, "0xfake");
    assert_eq!(summary.refused, 0);
    assert!(
        matches!(ops.as_slice(), [_, InputOp::TypeText(t)] if t == "me"),
        "{ops:?}"
    );

    for (focus, window) in [(DELETE, "0xfake"), (EMAIL, "0xother")] {
        let (summary, ops) = click_then_type(focus, window);
        assert_eq!(summary.refused, 1, "{focus} {window}");
        assert_eq!(ops.len(), 1, "nothing was typed into {focus} {window}");
    }
}

#[test]
fn a_run_stops_when_its_steps_change_nothing_or_go_in_circles() {
    let drive = |turns: Vec<Vec<AgentAction>>, toggles: bool| {
        let mut rig = Rig::new(SafetyGate::drive());
        let provider = ScriptedFakeProvider::new(turns);
        let screen = rig.screen.clone();
        let mut lit = false;
        let mut runner = AgentRunner::new(Box::new(provider), rig.config());
        runner
            .run(
                &mut rig.session,
                request("save", RunMode::Drive),
                move |event| {
                    if toggles && matches!(event, RunEvent::ActionExecuted(..)) {
                        lit = !lit;
                        let corner = PixelRect {
                            x: 0,
                            y: 0,
                            w: 8,
                            h: 8,
                        };
                        let color = [if lit { 255 } else { 32 }; 3];
                        screen.0.borrow_mut().frame.fill(corner, color);
                    }
                },
            )
            .unwrap()
    };
    let same = vec![vec![click(SAVE)]; 6];
    let dead = drive(same.clone(), false);
    assert_eq!((dead.outcome, dead.executed), (RunOutcome::LoopDetected, 2));

    let different = vec![
        vec![click(SAVE)],
        vec![click(EMAIL)],
        vec![click(SAVE), click(SAVE)],
        vec![done("never asked")],
    ];
    let dead = drive(different, false);
    assert_eq!((dead.outcome, dead.turns), (RunOutcome::NoEffect, 3));

    // Off to on, on to off, and then off to on again.
    let circling = drive(same, true);
    assert_eq!(
        (circling.outcome, circling.executed),
        (RunOutcome::LoopDetected, 3)
    );
}
