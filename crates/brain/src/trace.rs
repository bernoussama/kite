//! A record of each run on this computer: what was asked, what the model saw and did, and what
//! went wrong. Typed text is only counted, but the pictures show whatever was on the screen.

use crate::config::{BrainConfig, ProviderConfig};
use crate::provider::TurnRequest;
use crate::runner::{AgentRequest, RunEvent, describe_action};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const STEPS: &str = "trace.jsonl";
const MAX_LISTED: usize = 10;

pub fn traces_dir(memory: &Path) -> PathBuf {
    memory.join("traces")
}

/// One run's folder. A trace that cannot be written never gets in the way of the run.
pub struct Trace {
    folder: Option<(PathBuf, File)>,
    started: Instant,
}

impl Trace {
    pub fn start(config: &BrainConfig, request: &AgentRequest) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_millis();
        let folder = config.traces.then(|| {
            let dir = traces_dir(&config.memory_dir).join(now.to_string());
            create(&dir).map(|file| (dir, file))
        });
        let trace = Self {
            folder: folder.transpose().unwrap_or_else(|e| {
                eprintln!("kite: this run is not traced: {e}");
                None
            }),
            started: Instant::now(),
        };
        trace.step(json!({
            "step": "start",
            "kite": env!("CARGO_PKG_VERSION"),
            "unix_ms": now as u64,
            "text": request.text,
            "stt_ms": request.stt_ms,
            "strokes": request.strokes.len(),
            "mode": request.mode,
            "model": model(config),
        }));
        trace
    }

    /// What the model is about to be asked, with the pictures it gets.
    pub fn turn(&self, request: &TurnRequest) {
        let Some((dir, _)) = &self.folder else { return };
        let ms = self.started.elapsed().as_millis();
        let mut pictures = Vec::new();
        for (name, jpeg) in request.pictures() {
            let name = format!("{ms}-{name}");
            if private(&dir.join(&name)).is_ok_and(|mut f| f.write_all(jpeg).is_ok()) {
                pictures.push(name);
            }
        }
        self.step(json!({
            "step": "turn",
            "told": request.history.last().map(|turn| &turn.text),
            "controls": request.ax_summary,
            "pictures": pictures,
        }));
    }

    pub fn event(&self, event: &RunEvent) {
        self.step(match event {
            // `turn` says more.
            RunEvent::Observing | RunEvent::Observed(_) | RunEvent::Thinking => return,
            RunEvent::GuideDraw(marks) => json!({"step": "drew", "marks": marks}),
            RunEvent::ActionPlanned(a) => json!({"step": "planned", "action": describe_action(a)}),
            RunEvent::ActionExecuted(a, on) => {
                json!({"step": "did", "action": describe_action(a), "on": on})
            }
            RunEvent::CountdownStarted { reason, .. } => {
                json!({"step": "countdown", "reason": reason})
            }
            RunEvent::ApprovalAsked { reason, .. } => json!({"step": "asked", "reason": reason}),
            RunEvent::Refused(why) => json!({"step": "refused", "why": why.to_string()}),
            RunEvent::Done(summary) => json!({"step": "done", "summary": summary}),
            RunEvent::Error(why) => json!({"step": "error", "why": why}),
        });
    }

    pub fn end(&self, outcome: &str) {
        self.step(json!({"step": "end", "outcome": outcome}));
    }

    /// Record a redacted raw reply that failed to parse, kept separate from `"error"` so
    /// [`report`] does not double-count it.
    pub fn raw_reply(&self, why: &str, raw: &str) {
        self.step(json!({"step": "raw_reply", "why": why, "raw": raw}));
    }

    fn step(&self, mut step: Value) {
        let Some((_, file)) = &self.folder else {
            return;
        };
        step["ms"] = (self.started.elapsed().as_millis() as u64).into();
        let mut file = file;
        let _ = file.write_all(format!("{step}\n").as_bytes());
    }
}

fn create(dir: &Path) -> io::Result<File> {
    let mut folder = DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(dir)?;
    private(&dir.join(STEPS))
}

fn private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn model(config: &BrainConfig) -> String {
    let mut name = match &config.provider {
        ProviderConfig::OpenAiCompat { model, .. } | ProviderConfig::Anthropic { model, .. } => {
            model.clone()
        }
        ProviderConfig::Cli { tool, model } => {
            let model = model.as_deref().unwrap_or("default");
            format!("{} {model}", tool.program())
        }
    };
    if let Some(level) = config.thinking {
        let _ = write!(name, ", {} thinking", level.name());
    }
    name
}

#[derive(Default)]
struct ModelRuns {
    runs: usize,
    done: usize,
    turns: usize,
    model_ms: u64,
    /// Until the first step ran, over the runs that had one.
    first_ms: u64,
    acted: usize,
}

/// How each model does and what most often goes wrong, over every trace in `dir`.
pub fn report(dir: &Path) -> io::Result<String> {
    let mut runs: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    runs.sort();
    let mut models: BTreeMap<String, ModelRuns> = BTreeMap::new();
    let mut problems: BTreeMap<String, usize> = BTreeMap::new();
    let mut unfinished = Vec::new();
    for run in runs.iter().rev() {
        let Ok(steps) = fs::read_to_string(run.join(STEPS)) else {
            continue;
        };
        let (mut name, mut text, mut asked) = (String::new(), String::new(), None);
        let (mut outcome, mut tally) = ("interrupted".to_owned(), ModelRuns::default());
        // A run cut short can leave half a line.
        for step in steps.lines().filter_map(|l| serde_json::from_str(l).ok()) {
            let step: Value = step;
            let get = |key: &str| step[key].as_str().unwrap_or_default().to_owned();
            let ms = step["ms"].as_u64().unwrap_or_default();
            let kind = get("step");
            // Whatever follows a turn first is the model's answer.
            if let Some(asked) = asked.take() {
                tally.model_ms += ms.saturating_sub(asked);
            }
            match kind.as_str() {
                "start" => (name, text) = (get("model"), get("text")),
                "turn" => {
                    tally.turns += 1;
                    asked = Some(ms);
                }
                "did" if tally.acted == 0 && !get("action").starts_with("done(") => {
                    tally.first_ms = ms;
                    tally.acted = 1;
                }
                "refused" | "error" => {
                    // The same problem with another number or control is the same problem.
                    let why = get("why").replace(|c: char| c.is_ascii_digit(), "#");
                    let why: String = why.chars().take(100).collect();
                    *problems.entry(format!("{kind}: {why}")).or_default() += 1;
                }
                "end" => outcome = get("outcome"),
                _ => {}
            }
        }
        let model = models.entry(name).or_default();
        model.runs += 1;
        model.done += usize::from(outcome == "done");
        model.turns += tally.turns;
        model.model_ms += tally.model_ms;
        model.first_ms += tally.first_ms;
        model.acted += tally.acted;
        if outcome != "done" {
            unfinished.push(format!("{}  {outcome}: {text:?}", run.display()));
        }
    }

    if models.is_empty() {
        return Ok(format!("No traces in {} yet\n", dir.display()));
    }
    let mut out = format!("Traces in {}\n\n", dir.display());
    let _ = writeln!(out, "  runs  done  turns/run  s/turn  s to 1st step  model");
    for (name, m) in &models {
        let turns = m.turns as f64 / m.runs as f64;
        let secs = m.model_ms as f64 / 1000.0 / m.turns.max(1) as f64;
        let first = m.first_ms as f64 / 1000.0 / m.acted.max(1) as f64;
        let done = 100 * m.done / m.runs;
        let _ = writeln!(
            out,
            "{:6} {done:4}% {turns:10.1} {secs:7.1} {first:14.1}  {name}",
            m.runs
        );
    }
    let mut problems: Vec<_> = problems.into_iter().collect();
    problems.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    if !problems.is_empty() {
        out.push_str("\nMost common problems\n");
    }
    for (why, count) in problems.iter().take(MAX_LISTED) {
        let _ = writeln!(out, "{count:6}  {why}");
    }
    if !unfinished.is_empty() {
        out.push_str("\nLatest runs that did not finish\n");
    }
    for run in unfinished.iter().take(MAX_LISTED) {
        let _ = writeln!(out, "  {run}");
    }
    Ok(out)
}
