use clap::{Parser, Subcommand};
use kite_core::action::{AgentAction, MouseButton, OverlayCmd, Target};
use kite_core::coords::NormPt;
use kite_core::fakes::{self, FakeInputInjector};
use kite_core::os::{PlatformCapabilities, Status};
use kite_core::safety::SafetyGate;
use kite_core::session::{Outcome, Session};
use std::error::Error;
use std::process::ExitCode;

/// Desktop voice, text and ink agent.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
    /// Stop every running Kite on this machine
    Stop,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Doctor { json } => doctor(json),
        Command::DryRun { text, fake } => dry_run(text, fake),
        Command::Stop => stop(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kite: {e}");
            ExitCode::FAILURE
        }
    }
}

fn doctor(json: bool) -> Result<(), Box<dyn Error>> {
    let found = kite_platform::detect_platform().capabilities;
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
    let mut platform = if fake {
        fakes::platform()
    } else {
        kite_platform::detect_platform()
    };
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

fn stop() -> Result<(), Box<dyn Error>> {
    println!(
        "Stop requested: {}",
        kite_platform::request_stop()?.display()
    );
    Ok(())
}
