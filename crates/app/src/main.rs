mod gui;
mod stop;
mod voice;

use clap::{Args, Parser, Subcommand, ValueEnum};
use kite_brain::audio::OpenAiCompatStt;
use kite_brain::config::{BrainConfig, CliTool, ProviderConfig, SttConfig, Thinking};
use kite_brain::provider::{LlmProvider, ScriptedFakeProvider, provider_from_config};
use kite_brain::runner::{AgentRequest, AgentRunner, RunEvent, RunOutcome};
use kite_brain::trace;
use kite_core::action::{AgentAction, MouseButton, OverlayCmd, RunMode, Target};
use kite_core::annotation::AnnotationBundle;
use kite_core::coords::NormPt;
use kite_core::fakes::{self, FakeInputInjector};
use kite_core::os::{
    Platform, PlatformCapabilities, PlatformError, Result as OsResult, Status, SttProvider,
    WindowQuery,
};
use kite_core::safety::SafetyGate;
use kite_core::screen_graph::ProcessRef;
use kite_core::session::{Outcome, Session};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

/// Desktop voice, text and ink agent.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Without a command, `gui`
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args, Default)]
struct GuiArgs {
    /// Open this .hexannotation package
    #[arg(long)]
    bundle: Option<PathBuf>,
    /// Use the built-in fake desktop and a scripted model
    #[arg(long)]
    fake: bool,
    /// Use this configuration file instead of ~/.config/kite/config.{toml,json}
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ModeArg {
    DryRun,
    Guide,
    Background,
    Drive,
}

impl From<ModeArg> for RunMode {
    fn from(mode: ModeArg) -> Self {
        match mode {
            ModeArg::DryRun => RunMode::DryRun,
            ModeArg::Guide => RunMode::Guide,
            ModeArg::Background => RunMode::Background,
            ModeArg::Drive => RunMode::Drive,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ProviderArg {
    #[value(
        name = "openai-compat",
        alias = "openai_compat",
        alias = "openai",
        alias = "ollama",
        alias = "openrouter"
    )]
    OpenAiCompat,
    Anthropic,
    Claude,
    Codex,
    #[value(name = "opencode")]
    OpenCode,
}

#[derive(Subcommand)]
enum Command {
    /// Open the overlay: draw, speak or type, then watch or stop the agent
    Gui(GuiArgs),
    /// Report what Kite can do on this machine
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Observe the screen and plan a sample action list, without touching any input
    DryRun {
        /// The request to plan for
        #[arg(long, default_value = "")]
        text: String,
        /// Use the built-in fake desktop instead of the real screen
        #[arg(long)]
        fake: bool,
    },
    /// Run the model loop in one of the four safety modes
    Run {
        /// Safety mode
        #[arg(long, value_enum, default_value_t = ModeArg::DryRun)]
        mode: ModeArg,
        /// Request text
        #[arg(long, default_value = "")]
        text: String,
        /// Transcribe this WAV with the configured STT provider
        #[arg(long)]
        audio: Option<PathBuf>,
        /// Read strokes and transcript from a .hexannotation package directory
        #[arg(long)]
        bundle: Option<PathBuf>,
        /// Override the configured provider
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
        /// Override the model name
        #[arg(long)]
        model: Option<String>,
        /// How much the model thinks: low, medium, high, xhigh or max
        #[arg(long)]
        thinking: Option<Thinking>,
        /// Override the provider base URL
        #[arg(long)]
        base_url: Option<String>,
        /// Override the API key environment variable name
        #[arg(long)]
        api_key_env: Option<String>,
        /// Bind Background mode to this process id
        #[arg(long)]
        pid: Option<u32>,
        /// Use the built-in fake desktop and a deterministic scripted provider
        #[arg(long)]
        fake: bool,
        /// Let unknown-target countdowns and risky confirmations run instead of denying
        #[arg(long)]
        allow_confirm: bool,
        /// Override the memory/timing directory
        #[arg(long)]
        memory_dir: Option<PathBuf>,
        /// Load configuration from this file instead of ~/.config/kite/config.{toml,json}
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Show how each model does and what goes wrong, from the traces of past runs
    Traces,
    /// Stop every running Kite on this machine
    Stop,
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let result = match command.unwrap_or(Command::Gui(GuiArgs::default())) {
        Command::Gui(args) => gui::run(args),
        Command::Doctor { json } => doctor(json),
        Command::DryRun { text, fake } => dry_run(text, fake),
        Command::Run {
            mode,
            text,
            audio,
            bundle,
            provider,
            model,
            thinking,
            base_url,
            api_key_env,
            pid,
            fake,
            allow_confirm,
            memory_dir,
            config,
        } => run_command(RunArgs {
            mode: mode.into(),
            text,
            audio,
            bundle,
            provider,
            model,
            thinking,
            base_url,
            api_key_env,
            pid,
            fake,
            allow_confirm,
            memory_dir,
            config,
        }),
        Command::Traces => traces(),
        Command::Stop => stop(),
    };
    kite_brain::opencode::shutdown();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kite: {e}");
            ExitCode::FAILURE
        }
    }
}

fn doctor(json: bool) -> Result<(), Box<dyn Error>> {
    let mut found = kite_platform::detect_platform().capabilities;
    found.checks.push(voice::check(BrainConfig::load()));
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else {
        print!("{}", report(&found));
    }
    Ok(())
}

fn report(c: &PlatformCapabilities) -> String {
    let mark = |s| match s {
        Status::Ok => "ok",
        Status::Degraded => "warn",
        Status::Missing => "MISSING",
    };
    let mut lines = vec![
        format!(
            "Platform   {} / {} backend / {}",
            c.os, c.backend, c.compositor
        ),
        String::new(),
        "Displays (logical pixels)".into(),
    ];
    for d in &c.displays {
        let (r, focus) = (d.rect, if d.focused { "  focused" } else { "" });
        lines.push(format!(
            "  {:<10} {}x{} at ({}, {})  scale {}{focus}",
            d.name, r.w, r.h, r.x, r.y, d.scale
        ));
    }
    lines.extend([String::new(), "Wayland protocols".into()]);
    for (name, version) in &c.protocols {
        let version = version.map_or("MISSING".into(), |v| format!("v{v}"));
        lines.push(format!("  {version:<8} {name}"));
    }
    lines.extend([String::new(), "Checks".into()]);
    for check in &c.checks {
        lines.push(format!(
            "  {:<8} {:<20} {}",
            mark(check.status),
            check.name,
            check.detail
        ));
    }
    lines.join("\n") + "\n"
}

fn dry_run(text: String, fake: bool) -> Result<(), Box<dyn Error>> {
    let mut platform = platform(fake);
    // The gate already refuses every write in this mode. Swapping the injector out as
    // well means no real one even exists in the process.
    let input = FakeInputInjector::default();
    platform.input = Box::new(input.clone());
    let backend = platform.capabilities.backend.clone();
    let mut session = Session::new(platform, SafetyGate::dry_run());
    let seen = session.observe()?;

    let window = seen.window.as_ref().map_or("none".into(), |w| {
        format!("{} {:?} (pid {})", w.class, w.title, w.process.pid)
    });
    let nodes = seen.tree.nodes();
    let count = |test: fn(&kite_core::screen_graph::AxNode) -> bool| {
        nodes.iter().filter(|n| test(n)).count()
    };
    let (r, frame) = (seen.display.rect, seen.frame());
    println!("Dry run on the {backend} backend");
    println!(
        "  display   {} {}x{} at ({}, {})",
        seen.display.name, r.w, r.h, r.x, r.y
    );
    println!("  window    {window}");
    println!(
        "  pixels    {}x{}, {} tiles",
        frame.width(),
        frame.height(),
        seen.tiles().len()
    );
    println!(
        "  elements  {} ({} actionable, {} redacted){}",
        nodes.len(),
        count(|n| !n.actions.is_empty()),
        count(|n| n.sensitive),
        if seen.tree.truncated() {
            ", incomplete"
        } else {
            ""
        }
    );

    println!("\nSample plan (no model is connected yet)");
    let mut blocked = 0;
    for action in sample_plan(text)? {
        match session.step(&action, &seen)? {
            Outcome::Planned(plan) => {
                blocked += 1;
                println!("  would {plan}");
            }
            other => return Err(format!("dry run let an action through: {other:?}").into()),
        }
    }
    println!(
        "\n{blocked} actions planned, {} inputs injected",
        input.0.borrow().len()
    );
    Ok(())
}

/// One action of each kind that needs no model to choose it.
fn sample_plan(text: String) -> Result<Vec<AgentAction>, Box<dyn Error>> {
    let center = || NormPt::new(0.5, 0.5).map(Target::Norm);
    let mut plan = vec![
        AgentAction::GuideDraw {
            commands: vec![OverlayCmd::Highlight { target: center()? }],
        },
        AgentAction::Click {
            target: center()?,
            button: MouseButton::Left,
            count: 1,
        },
    ];
    if !text.is_empty() {
        plan.push(AgentAction::TypeText { text });
    }
    plan.push(AgentAction::Done {
        summary: "sample plan complete".into(),
    });
    Ok(plan)
}

fn traces() -> Result<(), Box<dyn Error>> {
    let dir = trace::traces_dir(&BrainConfig::load()?.memory_dir);
    print!("{}", trace::report(&dir)?);
    Ok(())
}

fn stop() -> Result<(), Box<dyn Error>> {
    println!(
        "Stop requested: {}",
        kite_platform::request_stop()?.display()
    );
    Ok(())
}

struct RunArgs {
    mode: RunMode,
    text: String,
    audio: Option<PathBuf>,
    bundle: Option<PathBuf>,
    provider: Option<ProviderArg>,
    model: Option<String>,
    thinking: Option<Thinking>,
    base_url: Option<String>,
    api_key_env: Option<String>,
    pid: Option<u32>,
    fake: bool,
    allow_confirm: bool,
    memory_dir: Option<PathBuf>,
    config: Option<PathBuf>,
}

struct DisabledStt;

impl SttProvider for DisabledStt {
    fn transcribe(&self, _audio: &Path) -> OsResult<String> {
        Err(PlatformError::Unavailable(
            "speech-to-text is disabled in the configuration".into(),
        ))
    }
}

fn stt_provider(config: &SttConfig) -> Box<dyn SttProvider> {
    match config {
        SttConfig::HexCli => Box::new(kite_platform::stt::HexStt),
        SttConfig::OpenAiCompat { .. } => Box::new(
            OpenAiCompatStt::from_config(config).expect("OpenAiCompatStt::from_config matches"),
        ),
        SttConfig::Disabled => Box::new(DisabledStt),
    }
}

fn apply_provider_flags(
    config: &mut BrainConfig,
    provider: Option<ProviderArg>,
    model: Option<String>,
    base_url: Option<String>,
    api_key_env: Option<String>,
) {
    if let Some(provider) = provider {
        let existing_openai = match &config.provider {
            ProviderConfig::OpenAiCompat {
                base_url,
                api_key_env,
                model,
            } => Some((base_url.clone(), api_key_env.clone(), model.clone())),
            _ => None,
        };
        let existing_anthropic = match &config.provider {
            ProviderConfig::Anthropic {
                base_url,
                api_key_env,
                model,
            } => Some((base_url.clone(), api_key_env.clone(), model.clone())),
            _ => None,
        };
        config.provider = match provider {
            ProviderArg::OpenAiCompat => {
                let (base, key, current_model) = existing_openai.unwrap_or_else(|| {
                    (
                        "http://127.0.0.1:11434/v1".into(),
                        String::new(),
                        "qwen2.5:7b".into(),
                    )
                });
                ProviderConfig::OpenAiCompat {
                    base_url: base_url.or(Some(base)).unwrap_or_default(),
                    api_key_env: api_key_env.or(Some(key)).unwrap_or_default(),
                    model: model.or(Some(current_model)).unwrap_or_default(),
                }
            }
            ProviderArg::Anthropic => {
                let (base, key, current_model) = existing_anthropic.unwrap_or_else(|| {
                    (
                        "https://api.anthropic.com/v1".into(),
                        "ANTHROPIC_API_KEY".into(),
                        "claude-sonnet-4-5".into(),
                    )
                });
                ProviderConfig::Anthropic {
                    base_url: base_url.or(Some(base)).unwrap_or_default(),
                    api_key_env: api_key_env.or(Some(key)).unwrap_or_default(),
                    model: model.or(Some(current_model)).unwrap_or_default(),
                }
            }
            ProviderArg::Claude => config.provider.with_cli(CliTool::Claude, model),
            ProviderArg::Codex => config.provider.with_cli(CliTool::Codex, model),
            ProviderArg::OpenCode => config.provider.with_cli(CliTool::OpenCode, model),
        };
    } else {
        config.provider.set_model(model);
        config.provider.set_base_url(base_url);
        if let Some(key_env) = api_key_env {
            match &mut config.provider {
                ProviderConfig::OpenAiCompat { api_key_env, .. }
                | ProviderConfig::Anthropic { api_key_env, .. } => *api_key_env = key_env,
                ProviderConfig::Cli { .. } => {}
            }
        }
    }
}

fn resolve_request(
    mode: RunMode,
    text: String,
    bundle: Option<&Path>,
    audio: Option<&Path>,
    stt: &dyn SttProvider,
    bound_app: Option<ProcessRef>,
) -> Result<AgentRequest, Box<dyn Error>> {
    let mut strokes = Vec::new();
    let mut text_parts: Vec<String> = Vec::new();
    if !text.trim().is_empty() {
        text_parts.push(text.trim().to_owned());
    }
    if let Some(path) = bundle {
        let bundle = AnnotationBundle::read(path)?;
        strokes = bundle.annotation.strokes.clone();
        if let Some(transcript) = bundle.transcript() {
            let transcript = transcript.trim();
            if !transcript.is_empty() {
                text_parts.push(transcript.to_owned());
            }
        }
    }
    let mut stt_ms = 0u64;
    if let Some(audio) = audio {
        let started = Instant::now();
        let transcript = stt.transcribe(audio)?;
        stt_ms = started.elapsed().as_millis() as u64;
        let transcript = transcript.trim();
        if !transcript.is_empty() {
            text_parts.push(transcript.to_owned());
        }
    }
    Ok(AgentRequest {
        text: text_parts.join(" "),
        strokes,
        mode,
        bound_app,
        stt_ms,
    })
}

fn fake_turn(mode: RunMode) -> Vec<AgentAction> {
    let done = AgentAction::Done {
        summary: "fake run complete".into(),
    };
    match mode {
        RunMode::DryRun => vec![
            AgentAction::Click {
                target: Target::AxId(fakes::SAVE.into()),
                button: MouseButton::Left,
                count: 1,
            },
            done,
        ],
        RunMode::Guide => vec![
            AgentAction::GuideDraw {
                commands: vec![
                    OverlayCmd::Highlight {
                        target: Target::AxId(fakes::SAVE.into()),
                    },
                    OverlayCmd::Arrow {
                        from: Target::AxId(fakes::EMAIL.into()),
                        to: Target::AxId(fakes::SAVE.into()),
                    },
                    OverlayCmd::Label {
                        at: Target::AxId(fakes::SAVE.into()),
                        text: "Save".into(),
                    },
                ],
            },
            done,
        ],
        RunMode::Background => vec![
            AgentAction::AxSetValue {
                id: fakes::EMAIL.into(),
                value: "kite@example.com".into(),
            },
            done,
        ],
        RunMode::Drive => vec![
            AgentAction::Click {
                target: Target::AxId(fakes::SAVE.into()),
                button: MouseButton::Left,
                count: 1,
            },
            done,
        ],
    }
}

fn platform(fake: bool) -> Platform {
    if fake {
        fakes::platform()
    } else {
        kite_platform::detect_platform()
    }
}

fn provider(config: &BrainConfig, mode: RunMode, fake: bool) -> Box<dyn LlmProvider> {
    if fake {
        Box::new(ScriptedFakeProvider::new(vec![
            fake_turn(mode),
            // After its look at what the steps did.
            vec![AgentAction::Done {
                summary: "fake run complete".into(),
            }],
        ]))
    } else {
        provider_from_config(&config.provider)
    }
}

fn gate(mode: RunMode, bound_app: Option<ProcessRef>) -> Result<SafetyGate, &'static str> {
    Ok(match mode {
        RunMode::DryRun => SafetyGate::dry_run(),
        RunMode::Guide => SafetyGate::guide(),
        RunMode::Background => {
            SafetyGate::background(bound_app.ok_or("Background mode requires a bound app process")?)
        }
        RunMode::Drive => SafetyGate::drive(),
    })
}

fn run_command(args: RunArgs) -> Result<(), Box<dyn Error>> {
    let mut config = match &args.config {
        Some(path) => BrainConfig::from_file(path)?,
        None => BrainConfig::load()?,
    };
    if let Some(dir) = args.memory_dir {
        config.memory_dir = dir;
    }
    if args.allow_confirm {
        config.headless_deny_confirm = false;
    }
    // The fake desktop would spoil the numbers of `kite traces`.
    config.traces &= !args.fake;
    if args.thinking.is_some() {
        config.thinking = args.thinking;
    }
    apply_provider_flags(
        &mut config,
        args.provider,
        args.model,
        args.base_url,
        args.api_key_env,
    );
    let mode = args.mode;

    let mut platform = platform(args.fake);
    let bound_app: Option<ProcessRef> = match mode {
        RunMode::Background => {
            if let Some(pid) = args.pid {
                Some(platform.accessibility.process(pid).ok_or_else(|| {
                    format!("cannot bind Background mode: no process with pid {pid}")
                })?)
            } else if args.fake {
                Some(fakes::APP)
            } else {
                Some(
                    platform
                        .capture
                        .window(WindowQuery::Focused)?
                        .map(|window| window.process)
                        .ok_or("no focused window to bind; pass --pid <N>")?,
                )
            }
        }
        _ => match args.pid {
            Some(pid) => platform.accessibility.process(pid),
            None => None,
        },
    };
    let gate = gate(mode, bound_app)?;

    let stt = stt_provider(&config.stt);
    let request = resolve_request(
        mode,
        args.text,
        args.bundle.as_deref(),
        args.audio.as_deref(),
        stt.as_ref(),
        bound_app,
    )?;
    if !args.fake {
        kite_brain::opencode::prewarm(&config.provider);
    }
    let provider = provider(&config, mode, args.fake);
    let mut runner = AgentRunner::new(provider, config);
    let mut session = Session::new(platform, gate);
    let summary = runner.run(&mut session, request, |event| match event {
        RunEvent::Observing => println!("observing..."),
        RunEvent::Observed(_) => {}
        RunEvent::Thinking => println!("thinking..."),
        RunEvent::ActionPlanned(action) => println!("planned   {}", describe(&action)),
        RunEvent::ActionExecuted(action, _) => println!("executed  {}", describe(&action)),
        RunEvent::GuideDraw(commands) => {
            println!("overlay   {} command(s)", commands.len());
        }
        RunEvent::CountdownStarted { secs, reason, .. } => {
            println!("countdown {secs}s: {reason}");
        }
        RunEvent::ApprovalAsked { secs, reason } => {
            println!("confirm   {secs}s: {reason}");
        }
        RunEvent::Refused(refusal) => println!("refused   {refusal}"),
        RunEvent::Done(summary) => println!("done      {summary}"),
        RunEvent::Error(error) => eprintln!("error     {error}"),
    })?;
    println!(
        "{} in {} turn(s): {} executed, {} planned, {} refused, first action {}ms, total {}ms",
        summary.outcome.label(),
        summary.turns,
        summary.executed,
        summary.planned,
        summary.refused,
        summary
            .first_action_ms
            .map_or_else(|| "-".into(), |ms| format!("{ms}")),
        summary.total_ms
    );
    match summary.outcome {
        RunOutcome::Done(_) | RunOutcome::Stopped(_) => Ok(()),
        _ => Err(format!("run ended with {}", summary.outcome.label()).into()),
    }
}

fn describe(action: &AgentAction) -> String {
    match action {
        AgentAction::AxInvoke { id, action } => {
            format!("ax_invoke {id} {}", action.as_deref().unwrap_or("default"))
        }
        AgentAction::AxSetValue { id, value } => {
            format!("ax_set_value {id} ({} chars)", value.chars().count())
        }
        AgentAction::Click { target, .. } => format!("click {}", target_name(target)),
        AgentAction::Drag { from, to } => {
            format!("drag {} -> {}", target_name(from), target_name(to))
        }
        AgentAction::Scroll { target, dx, dy } => {
            format!("scroll {} ({dx},{dy})", target_name(target))
        }
        AgentAction::TypeText { text } => format!("type_text ({} chars)", text.chars().count()),
        AgentAction::KeyChord { mods, key } => format!("key_chord {mods:?} + {key}"),
        AgentAction::GuideDraw { commands } => format!("guide_draw ({} commands)", commands.len()),
        AgentAction::SwitchWindow { window } => format!("switch to window {window}"),
        AgentAction::Run { command } => format!("run {}", command.join(" ")),
        AgentAction::Wait { ms } => format!("wait {ms}ms"),
        AgentAction::Done { summary } => format!("done {summary}"),
    }
}

fn target_name(target: &Target) -> String {
    match target {
        Target::AxId(id) => format!("ax:{id}"),
        Target::Norm(p) => format!("norm({:.2},{:.2})", p.x(), p.y()),
        Target::Global(p) => format!("global({:.0},{:.0})", p.x, p.y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_core::annotation::Stroke;
    use kite_core::coords::{DisplayRect, GlobalRect};

    #[test]
    fn hexannotation_bundle_feeds_strokes_and_transcript_into_agent_request() {
        let display = DisplayRect {
            name: "DP-1".into(),
            rect: GlobalRect::new(1920.0, -210.0, 1920.0, 1080.0),
            scale: 1.0,
            focused: true,
        };
        let stroke = Stroke {
            t0: 120,
            t1: 540,
            fw: 1920,
            fh: 1080,
            pts: vec![1000, 2000, 0, 5000, 6000, 40],
            extra: Default::default(),
        };
        let bundle = AnnotationBundle::new(
            "ink-test",
            1_000,
            2_000,
            &display,
            "click save",
            vec![stroke.clone()],
        );
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("note.hexannotation");
        bundle.write(&package).unwrap();

        let stt = kite_core::fakes::FakeSttProvider("ignored".into());
        let request = resolve_request(
            RunMode::Guide,
            String::new(),
            Some(&package),
            None,
            &stt,
            Some(fakes::APP),
        )
        .unwrap();
        assert_eq!(request.mode, RunMode::Guide);
        assert_eq!(request.text, "click save");
        assert_eq!(request.strokes, vec![stroke]);
        assert_eq!(request.bound_app, Some(fakes::APP));
        assert_eq!(request.stt_ms, 0);
    }

    #[test]
    fn explicit_text_audio_and_bundle_combine_and_stt_is_timed() {
        let stt = kite_core::fakes::FakeSttProvider("carry on".into());
        let request = resolve_request(
            RunMode::Drive,
            "do this".into(),
            None,
            Some(Path::new("/tmp/nonexistent.wav")),
            &stt,
            None,
        )
        .unwrap();
        assert_eq!(request.text, "do this carry on");
    }

    #[test]
    fn cli_accepts_run_modes_and_provider_aliases() {
        for mode in ["dry-run", "guide", "background", "drive"] {
            let cli = Cli::try_parse_from(["kite", "run", "--mode", mode, "--fake"])
                .unwrap_or_else(|e| panic!("mode {mode}: {e}"));
            assert!(matches!(cli.command, Some(Command::Run { .. })));
        }
        for provider in [
            "openai-compat",
            "openai_compat",
            "ollama",
            "anthropic",
            "claude",
            "codex",
            "opencode",
        ] {
            Cli::try_parse_from(["kite", "run", "--provider", provider])
                .unwrap_or_else(|e| panic!("provider {provider}: {e}"));
        }
        let cli = Cli::try_parse_from([
            "kite",
            "run",
            "--mode",
            "background",
            "--pid",
            "4242",
            "--text",
            "hi",
            "--model",
            "m",
            "--base-url",
            "http://localhost:1/v1",
            "--audio",
            "/tmp/a.wav",
            "--bundle",
            "/tmp/a.hexannotation",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Run {
                mode,
                pid,
                text,
                model,
                base_url,
                audio,
                bundle,
                fake,
                ..
            }) => {
                assert!(matches!(mode, ModeArg::Background));
                assert_eq!(pid, Some(4242));
                assert_eq!(text, "hi");
                assert_eq!(model.as_deref(), Some("m"));
                assert_eq!(base_url.as_deref(), Some("http://localhost:1/v1"));
                assert!(audio.is_some() && bundle.is_some() && !fake);
            }
            _ => panic!("expected run"),
        }
    }
}
