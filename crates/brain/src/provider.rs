//! LLM providers: OpenAI-compatible Chat Completions (streaming), Anthropic
//! Messages (streaming), `claude` / `codex` / `opencode` CLI subprocesses, and a scripted fake
//! for deterministic tests.

use crate::compositor::StrokeMeta;
use crate::config::{CliTool, ProviderConfig, Thinking};
pub use crate::protocol::TOOL_NAME;
use crate::protocol::{self, AnthropicSseParser, OpenAiSseParser, ProtocolEvent};
use base64::Engine;
use kite_core::action::{AgentAction, RunMode};
use kite_core::screen_graph::PixelRect;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTurn {
    pub role: Role,
    pub text: String,
}

impl HistoryTurn {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            text: text.into(),
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            text: text.into(),
        }
    }
}

/// Everything a provider needs for one model turn.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnRequest {
    pub mode: RunMode,
    pub system: String,
    pub history: Vec<HistoryTurn>,
    pub ax_summary: String,
    pub dirty: Option<PixelRect>,
    pub clean_jpeg: Vec<u8>,
    pub annotated_jpeg: Option<Vec<u8>>,
    pub stroke_meta: Vec<StrokeMeta>,
    /// Room for the answer.
    pub max_tokens: u32,
    pub thinking: Option<Thinking>,
}

/// Thinking counts towards the token limit, so it gets room besides the answer's.
const THINKING_TOKENS: u32 = 16_000;

#[derive(Clone, Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider HTTP error: {0}")]
    Http(String),
    #[error("provider returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("missing API key environment variable {0}")]
    MissingKey(String),
    #[error("provider protocol error: {0}")]
    Protocol(String),
    #[error("provider protocol error: {message}")]
    ProtocolRaw { message: String, raw: String },
    #[error("provider CLI error: {0}")]
    Cli(String),
}

pub type ActionResult = Result<AgentAction, ProviderError>;

pub trait LlmProvider {
    /// Stream actions for one turn as they arrive.
    fn stream_turn<'a>(
        &'a self,
        request: &TurnRequest,
    ) -> Result<Box<dyn Iterator<Item = ActionResult> + 'a>, ProviderError>;
}

pub fn provider_from_config(config: &ProviderConfig) -> Box<dyn LlmProvider> {
    match config {
        ProviderConfig::OpenAiCompat {
            base_url,
            api_key_env,
            model,
        } => Box::new(OpenAiCompatProvider::new(
            base_url.clone(),
            api_key_env.clone(),
            model.clone(),
        )),
        ProviderConfig::Anthropic {
            base_url,
            api_key_env,
            model,
        } => Box::new(AnthropicProvider::new(
            base_url.clone(),
            api_key_env.clone(),
            model.clone(),
        )),
        ProviderConfig::Cli { tool, model } => Box::new(CliProvider::new(*tool, model.clone())),
    }
}

/// The observation block sent with each turn.
impl TurnRequest {
    /// The pictures to send with [`observation_text`], in its order, each with a file name.
    pub(crate) fn pictures(&self) -> impl Iterator<Item = (&'static str, &[u8])> {
        let annotated = self.annotated_jpeg.as_deref().unwrap_or_default();
        [
            ("clean.jpg", self.clean_jpeg.as_slice()),
            ("annotated.jpg", annotated),
        ]
        .into_iter()
        .filter(|(_, jpeg)| !jpeg.is_empty())
    }
}

fn anthropic_image(jpeg: &[u8]) -> Value {
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": "image/jpeg", "data": data}
    })
}

pub fn observation_text(req: &TurnRequest) -> String {
    let mut text = String::from("Current observation:\n");
    text.push_str(req.ax_summary.trim());
    text.push('\n');
    if let Some(dirty) = req.dirty {
        text.push_str(&format!(
            "\nDirty rect (pixels): x={} y={} w={} h={}\n",
            dirty.x, dirty.y, dirty.w, dirty.h
        ));
    }
    if !req.stroke_meta.is_empty() {
        text.push_str(&format!(
            "\nUser ink annotations: {} stroke(s). The numbered badges on the annotated image match this metadata (normalized bbox [x0, y0, x1, y1]):\n",
            req.stroke_meta.len()
        ));
        for meta in &req.stroke_meta {
            text.push_str(&format!(
                "  #{}: bbox=[{:.4}, {:.4}, {:.4}, {:.4}] points={} t={}..{}ms\n",
                meta.index + 1,
                meta.bbox[0],
                meta.bbox[1],
                meta.bbox[2],
                meta.bbox[3],
                meta.points,
                meta.t0,
                meta.t1
            ));
        }
    }
    if req.clean_jpeg.is_empty() && req.annotated_jpeg.is_none() {
        text.push_str("\nNo screenshot is attached.\n");
    } else if req.annotated_jpeg.is_some() {
        text.push_str(
            "\nImages follow: the clean screenshot first, then the same screen annotated with the user's numbered ink strokes.\n",
        );
    } else {
        text.push_str("\nThe attached image is the screenshot of the current screen.\n");
    }
    text
}

fn api_key(env_name: &str) -> Result<Option<String>, ProviderError> {
    let name = env_name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        _ => Err(ProviderError::MissingKey(name.to_owned())),
    }
}

fn snippet(text: &str, max: usize) -> String {
    let single = text.replace(['\r', '\n'], " ");
    if single.chars().count() <= max {
        single
    } else {
        let mut out: String = single.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn data_url(jpeg: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
    format!("data:image/jpeg;base64,{encoded}")
}

fn role_str(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

fn events_into_results(events: Vec<ProtocolEvent>) -> Vec<ActionResult> {
    events
        .into_iter()
        .map(|event| match event {
            ProtocolEvent::Action(action) => Ok(action),
            ProtocolEvent::Error {
                message,
                raw: Some(raw),
            } => Err(ProviderError::ProtocolRaw { message, raw }),
            ProtocolEvent::Error { message, raw: None } => Err(ProviderError::Protocol(message)),
        })
        .collect()
}

fn openai_messages(req: &TurnRequest) -> Vec<Value> {
    let mut messages = vec![json!({"role": "system", "content": req.system})];
    for turn in &req.history {
        messages.push(json!({
            "role": role_str(turn.role),
            "content": turn.text,
        }));
    }
    let obs = observation_text(req);
    let mut has_image = false;
    let mut parts = vec![json!({"type": "text", "text": obs})];
    if !req.clean_jpeg.is_empty() {
        has_image = true;
        parts.push(json!({
            "type": "image_url",
            "image_url": {"url": data_url(&req.clean_jpeg)}
        }));
    }
    if let Some(annotated) = &req.annotated_jpeg
        && !annotated.is_empty()
    {
        has_image = true;
        parts.push(json!({
            "type": "image_url",
            "image_url": {"url": data_url(annotated)}
        }));
    }
    if has_image {
        messages.push(json!({"role": "user", "content": parts}));
    } else {
        messages.push(json!({"role": "user", "content": obs}));
    }
    messages
}

fn anthropic_messages(req: &TurnRequest) -> Vec<Value> {
    let mut messages: Vec<Value> = req
        .history
        .iter()
        .map(|turn| {
            json!({
                "role": role_str(turn.role),
                "content": [{"type": "text", "text": turn.text}]
            })
        })
        .collect();
    let mut blocks = vec![json!({"type": "text", "text": observation_text(req)})];
    blocks.extend(req.pictures().map(|(_, jpeg)| anthropic_image(jpeg)));
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.extend(blocks);
        return messages;
    }
    messages.push(json!({"role": "user", "content": blocks}));
    messages
}

fn chat_endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_owned()
    } else {
        format!("{base}/chat/completions")
    }
}

fn messages_endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/messages") {
        base.to_owned()
    } else {
        format!("{base}/messages")
    }
}

fn http_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

trait StreamParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<ProtocolEvent>;
    fn finish(&mut self) -> Vec<ProtocolEvent>;
}

impl StreamParser for OpenAiSseParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<ProtocolEvent> {
        OpenAiSseParser::feed(self, chunk)
    }
    fn finish(&mut self) -> Vec<ProtocolEvent> {
        OpenAiSseParser::finish(self)
    }
}

impl StreamParser for AnthropicSseParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<ProtocolEvent> {
        AnthropicSseParser::feed(self, chunk)
    }
    fn finish(&mut self) -> Vec<ProtocolEvent> {
        AnthropicSseParser::finish(self)
    }
}

struct SseStreamIter<P: StreamParser> {
    reader: Box<dyn Read>,
    parser: P,
    pending: VecDeque<ActionResult>,
    done: bool,
}

impl<P: StreamParser> SseStreamIter<P> {
    fn new(reader: Box<dyn Read>, parser: P) -> Self {
        Self {
            reader,
            parser,
            pending: VecDeque::new(),
            done: false,
        }
    }

    fn push_events(&mut self, events: Vec<ProtocolEvent>) {
        for event in events {
            self.pending.push_back(match event {
                ProtocolEvent::Action(action) => Ok(action),
                ProtocolEvent::Error {
                    message,
                    raw: Some(raw),
                } => Err(ProviderError::ProtocolRaw { message, raw }),
                ProtocolEvent::Error { message, raw: None } => {
                    Err(ProviderError::Protocol(message))
                }
            });
        }
    }
}

impl<P: StreamParser> Iterator for SseStreamIter<P> {
    type Item = ActionResult;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.pending.pop_front() {
                return Some(item);
            }
            if self.done {
                return None;
            }
            let mut buf = [0u8; 2048];
            match self.reader.read(&mut buf) {
                Ok(0) => {
                    self.done = true;
                    let events = self.parser.finish();
                    self.push_events(events);
                }
                Ok(n) => {
                    let events = self.parser.feed(&buf[..n]);
                    self.push_events(events);
                }
                Err(err) => {
                    self.done = true;
                    self.pending.push_back(Err(ProviderError::Http(format!(
                        "stream read failed: {err}"
                    ))));
                }
            }
        }
    }
}

fn read_json_or_sse_body<P: StreamParser>(
    bytes: &[u8],
    mut parser: P,
    json_parse: fn(&[u8]) -> Vec<ProtocolEvent>,
) -> Vec<ActionResult> {
    let looks_sse = bytes
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(5)
        .collect::<Vec<_>>()
        .starts_with(b"data:");
    let events = if looks_sse {
        let mut events = parser.feed(bytes);
        events.extend(parser.finish());
        events
    } else {
        json_parse(bytes)
    };
    events_into_results(events)
}

/// OpenAI-compatible `/chat/completions` provider.
pub struct OpenAiCompatProvider {
    base_url: String,
    api_key_env: String,
    model: String,
    client: reqwest::blocking::Client,
}

impl OpenAiCompatProvider {
    pub fn new(
        base_url: impl Into<String>,
        api_key_env: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key_env: api_key_env.into(),
            model: model.into(),
            client: http_client(),
        }
    }

    pub fn request_body(&self, request: &TurnRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            "stream": true,
            "messages": openai_messages(request),
            "tools": [protocol::openai_tool_for(request.mode)],
        });
        if let Some(level) = request.thinking {
            body["reasoning_effort"] = level.name().into();
            // OpenAI's reasoning models refuse `max_tokens`.
            let limit = request.max_tokens.saturating_add(THINKING_TOKENS);
            body["max_completion_tokens"] = limit.into();
        } else {
            body["max_tokens"] = request.max_tokens.into();
        }
        body
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

impl LlmProvider for OpenAiCompatProvider {
    fn stream_turn<'a>(
        &'a self,
        request: &TurnRequest,
    ) -> Result<Box<dyn Iterator<Item = ActionResult> + 'a>, ProviderError> {
        let body = self.request_body(request);
        let mut builder = self
            .client
            .post(chat_endpoint(&self.base_url))
            .header("content-type", "application/json")
            .json(&body);
        if let Some(key) = api_key(&self.api_key_env)? {
            builder = builder.bearer_auth(key);
        }
        let response = builder
            .send()
            .map_err(|err| ProviderError::Http(format!("request failed: {err}")))?;
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = response.text().unwrap_or_default();
            return Err(ProviderError::Status {
                status: code,
                body: snippet(&text, 400),
            });
        }
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        if is_sse {
            return Ok(Box::new(SseStreamIter::new(
                Box::new(response),
                OpenAiSseParser::new(),
            )));
        }
        let bytes = response
            .bytes()
            .map_err(|err| ProviderError::Http(format!("reading response failed: {err}")))?;
        let results = read_json_or_sse_body(
            &bytes,
            OpenAiSseParser::new(),
            protocol::parse_openai_response,
        );
        Ok(Box::new(results.into_iter()))
    }
}

/// Anthropic `/messages` provider.
pub struct AnthropicProvider {
    base_url: String,
    api_key_env: String,
    model: String,
    client: reqwest::blocking::Client,
}

impl AnthropicProvider {
    pub fn new(
        base_url: impl Into<String>,
        api_key_env: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key_env: api_key_env.into(),
            model: model.into(),
            client: http_client(),
        }
    }

    pub fn request_body(&self, request: &TurnRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            // Current Claude models think even when not asked to.
            "max_tokens": request.max_tokens.saturating_add(THINKING_TOKENS),
            "stream": true,
            "system": request.system,
            "messages": anthropic_messages(request),
            "tools": [protocol::anthropic_tool_for(request.mode)],
        });
        if let Some(level) = request.thinking {
            body["thinking"] = json!({"type": "adaptive"});
            body["output_config"] = json!({"effort": level.name()});
        }
        body
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

impl LlmProvider for AnthropicProvider {
    fn stream_turn<'a>(
        &'a self,
        request: &TurnRequest,
    ) -> Result<Box<dyn Iterator<Item = ActionResult> + 'a>, ProviderError> {
        let body = self.request_body(request);
        let mut builder = self
            .client
            .post(messages_endpoint(&self.base_url))
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        if let Some(key) = api_key(&self.api_key_env)? {
            builder = builder.header("x-api-key", key);
        }
        let response = builder
            .send()
            .map_err(|err| ProviderError::Http(format!("request failed: {err}")))?;
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = response.text().unwrap_or_default();
            return Err(ProviderError::Status {
                status: code,
                body: snippet(&text, 400),
            });
        }
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        if is_sse {
            return Ok(Box::new(SseStreamIter::new(
                Box::new(response),
                AnthropicSseParser::new(),
            )));
        }
        let bytes = response
            .bytes()
            .map_err(|err| ProviderError::Http(format!("reading response failed: {err}")))?;
        let results = read_json_or_sse_body(
            &bytes,
            AnthropicSseParser::new(),
            protocol::parse_anthropic_response,
        );
        Ok(Box::new(results.into_iter()))
    }
}

/// A coding agent's CLI, used only as a model.
///
/// Whatever is on the screen reaches the prompt, so a page can try to give it orders. It gets
/// no tools of its own: only Kite may act, through its safety gate.
pub struct CliProvider {
    tool: CliTool,
    model: Option<String>,
}

const CLI_TIMEOUT: Duration = Duration::from_secs(180);
const CLI_LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// An agent that may do nothing, in a session that is never shared. Added to the user's own
/// configuration for one process, so their accounts and models still work.
const OPENCODE_CONFIG: &str = r#"{"share":"disabled","agent":{"kite":{"mode":"primary","prompt":"You control a desktop only through the JSON you answer with.","permission":{"*":"deny"}}}}"#;

impl CliProvider {
    pub fn new(tool: CliTool, model: Option<String>) -> Self {
        Self { tool, model }
    }

    pub fn tool(&self) -> CliTool {
        self.tool
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn prompt(&self, request: &TurnRequest) -> String {
        let mut prompt = String::new();
        prompt.push_str(request.system.trim_end());
        prompt.push_str("\n\nConversation:\n");
        for turn in &request.history {
            let who = match turn.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
            };
            prompt.push_str(&format!("{who}: {}\n", turn.text));
        }
        prompt.push('\n');
        prompt.push_str(&observation_text(request));
        let names = kite_core::action::action_names(request.mode).join(", ");
        let units = kite_core::action::action_units_note();
        prompt.push_str(&format!(
            "\nRespond with ONLY one JSON object of the form {{\"actions\":[...]}} matching the emit_actions schema. \
             Valid action types are {names}. {units} \
             Reply with done, alone, once the observation shows that the request is fulfilled. No prose, no markdown fences.\n"
        ));
        prompt.push_str("Action schema:\n");
        prompt.push_str(&protocol::actions_schema_for(request.mode).to_string());
        prompt.push('\n');
        prompt
    }

    /// The command and what it reads from stdin. The prompt never goes in the arguments, which
    /// other users of the machine can list.
    fn command(
        &self,
        request: &TurnRequest,
        dir: &Path,
    ) -> Result<(Command, String), ProviderError> {
        let mut command = Command::new(self.tool.program());
        // Away from any project, whose instructions and settings these tools would load.
        command.current_dir(dir);
        let mut input = self.prompt(request);
        match self.tool {
            CliTool::Claude => {
                command.args(["--print", "--verbose", "--no-session-persistence"]);
                command.args(["--input-format", "stream-json"]);
                command.args(["--output-format", "stream-json"]);
                command.args(["--tools", "", "--strict-mcp-config"]);
                let mut content = vec![json!({"type": "text", "text": input})];
                content.extend(request.pictures().map(|(_, jpeg)| anthropic_image(jpeg)));
                let message = json!({"role": "user", "content": content});
                input = json!({"type": "user", "message": message}).to_string() + "\n";
            }
            CliTool::Codex => {
                command.args(["exec", "--skip-git-repo-check", "--ephemeral"]);
                // The user's configuration can add tools that act, and lift the sandbox.
                command.args(["--ignore-user-config", "--sandbox", "read-only"]);
                for feature in ["shell_tool", "apps", "plugins", "multi_agent"] {
                    command.args(["--disable", feature]);
                }
                for path in write_pictures(request, dir)? {
                    command.arg("--image").arg(path);
                }
            }
            CliTool::OpenCode => {
                command.env("OPENCODE_CONFIG_CONTENT", OPENCODE_CONFIG);
                // The background service would not see that configuration.
                command.args(["run", "--standalone", "--agent", "kite", "--format", "json"]);
                command.args(["--archived", "--title", "Kite", "--session"]);
                command.arg(opencode_session(dir));
                for path in write_pictures(request, dir)? {
                    command.arg("--file").arg(path);
                }
            }
        }
        let mut model = self.model.clone();
        if let Some(level) = request.thinking.map(Thinking::name) {
            match self.tool {
                CliTool::Claude => {
                    command.args(["--effort", level]);
                }
                CliTool::Codex => {
                    command.arg("-c");
                    command.arg(format!("model_reasoning_effort=\"{level}\""));
                }
                // The level is part of the model's name, replacing any level typed there.
                CliTool::OpenCode => {
                    let name = model.as_deref().and_then(|m| m.split('#').next());
                    let name = name.ok_or_else(|| {
                        ProviderError::Cli("choose an OpenCode model to set its thinking".into())
                    })?;
                    model = Some(format!("{name}#{level}"));
                }
            }
        }
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        if self.tool == CliTool::Codex {
            command.arg("-");
        }
        Ok((command, input))
    }
}

impl LlmProvider for CliProvider {
    fn stream_turn<'a>(
        &'a self,
        request: &TurnRequest,
    ) -> Result<Box<dyn Iterator<Item = ActionResult> + 'a>, ProviderError> {
        let temp = tempfile::Builder::new()
            .prefix("kite")
            .tempdir()
            .map_err(|err| ProviderError::Cli(format!("cannot create temp dir: {err}")))?;
        let (command, input) = self.command(request, temp.path())?;
        let output = run_cli(self.tool, command, Some(&input), CLI_TIMEOUT);
        if self.tool == CliTool::OpenCode {
            // It saves every session, screenshots included, and has no option not to.
            let mut delete = Command::new(self.tool.program());
            delete.args(["session", "delete", "--standalone"]);
            delete.arg(opencode_session(temp.path()));
            let _ = run_cli(self.tool, delete, None, CLI_LIST_TIMEOUT);
        }
        let text = cli_reply(self.tool, &output?);
        if text.trim().is_empty() {
            return Err(ProviderError::Cli(format!(
                "{} produced no output",
                self.tool.program()
            )));
        }
        let events = protocol::parse_actions_text(&text);
        let results = events_into_results(events);
        Ok(Box::new(results.into_iter()))
    }
}

/// The models a CLI offers, by the names its `--model` takes.
pub fn cli_models(tool: CliTool) -> Result<Vec<String>, ProviderError> {
    let mut command = Command::new(tool.program());
    match tool {
        // Claude Code cannot list models; these names always mean the latest of each.
        CliTool::Claude => return Ok(["fable", "opus", "sonnet", "haiku"].map(Into::into).into()),
        CliTool::Codex => command.args(["debug", "models"]),
        CliTool::OpenCode => command.args(["models", "--standalone"]),
    };
    let output = run_cli(tool, command, None, CLI_LIST_TIMEOUT)?;
    let models = if tool == CliTool::Codex {
        codex_models(&output)?
    } else {
        output.lines().map(|l| l.trim().to_owned()).collect()
    };
    Ok(models.into_iter().filter(|m| !m.is_empty()).collect())
}

fn codex_models(catalogue: &str) -> Result<Vec<String>, ProviderError> {
    #[derive(Deserialize)]
    struct Catalogue {
        models: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        slug: String,
        #[serde(default)]
        visibility: String,
    }
    let catalogue: Catalogue = serde_json::from_str(catalogue)
        .map_err(|err| ProviderError::Cli(format!("cannot read codex's models: {err}")))?;
    let visible = catalogue
        .models
        .into_iter()
        .filter(|m| m.visibility != "hide");
    Ok(visible.map(|m| m.slug).collect())
}

/// Kite picks the session's id, so it can delete the session however the run ended.
fn opencode_session(dir: &Path) -> String {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    format!("ses_{name}")
}

fn write_pictures(request: &TurnRequest, dir: &Path) -> Result<Vec<PathBuf>, ProviderError> {
    let write = |(name, jpeg): (&str, &[u8])| {
        let path = dir.join(name);
        write_private(&path, jpeg).map(|()| path)
    };
    request.pictures().map(write).collect()
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), ProviderError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|err| ProviderError::Cli(format!("cannot write {}: {err}", path.display())))?;
    file.write_all(bytes)
        .map_err(|err| ProviderError::Cli(format!("cannot write {}: {err}", path.display())))?;
    Ok(())
}

/// The model's answer, or the CLI's error, in what it printed.
fn cli_reply(tool: CliTool, stdout: &str) -> String {
    let events = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let text = |value: &Value| value.as_str().map(str::to_owned);
    match tool {
        CliTool::Codex => stdout.trim().to_owned(),
        CliTool::Claude => events
            .filter_map(|event| text(&event["result"]))
            .next_back()
            .unwrap_or_default(),
        CliTool::OpenCode => events
            .filter_map(|event| match event["type"].as_str() {
                Some("text") => text(&event["part"]["text"]),
                Some("error") => text(&event["error"]["message"]),
                _ => None,
            })
            .collect(),
    }
}

fn run_cli(
    tool: CliTool,
    mut command: Command,
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<String, ProviderError> {
    let name = tool.program();
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| ProviderError::Cli(format!("cannot run {name}: {err}")))?;
    if let Some(data) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            let data = data.as_bytes().to_vec();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
    } else {
        drop(child.stdin.take());
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let err_thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProviderError::Cli(format!(
                        "{name} timed out after {}s",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                return Err(ProviderError::Cli(format!("waiting for {name}: {err}")));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    let stdout_text = String::from_utf8_lossy(&stdout).into_owned();
    if !status.success() {
        // Codex starts with a banner and ends with the error.
        let stderr_text = String::from_utf8_lossy(&stderr);
        let last_line = stderr_text.lines().rfind(|line| !line.trim().is_empty());
        let detail = match (tool, cli_reply(tool, &stdout_text)) {
            (CliTool::Claude | CliTool::OpenCode, reply) if !reply.is_empty() => reply,
            _ => last_line.unwrap_or(&stdout_text).to_owned(),
        };
        return Err(ProviderError::Cli(format!(
            "{name} failed ({status}): {}",
            snippet(&detail, 400)
        )));
    }
    Ok(stdout_text)
}

type TurnHook = Rc<RefCell<Box<dyn FnMut(usize, &TurnRequest)>>>;

#[derive(Default)]
struct FakeState {
    turns: VecDeque<Vec<ActionResult>>,
    requests: Vec<TurnRequest>,
    hook: Option<TurnHook>,
}

/// Deterministic queued-turn provider that records every request it receives.
#[derive(Clone, Default)]
pub struct ScriptedFakeProvider {
    state: Rc<RefCell<FakeState>>,
}

impl ScriptedFakeProvider {
    pub fn new(turns: impl IntoIterator<Item = Vec<AgentAction>>) -> Self {
        let provider = Self::default();
        for turn in turns {
            provider.push_turn(turn);
        }
        provider
    }

    pub fn push_turn(&self, actions: Vec<AgentAction>) {
        self.state
            .borrow_mut()
            .turns
            .push_back(actions.into_iter().map(Ok).collect());
    }

    pub fn push_raw_turn(&self, items: Vec<ActionResult>) {
        self.state.borrow_mut().turns.push_back(items);
    }

    /// Called with `(request_index, request)` before the turn's queued actions
    /// are yielded, so tests can change the fake screen between observe and act.
    pub fn set_hook(&self, hook: impl FnMut(usize, &TurnRequest) + 'static) {
        self.state.borrow_mut().hook = Some(Rc::new(RefCell::new(Box::new(hook))));
    }

    pub fn requests(&self) -> Vec<TurnRequest> {
        self.state.borrow().requests.clone()
    }

    pub fn request_count(&self) -> usize {
        self.state.borrow().requests.len()
    }

    pub fn last_request(&self) -> Option<TurnRequest> {
        self.state.borrow().requests.last().cloned()
    }

    pub fn remaining_turns(&self) -> usize {
        self.state.borrow().turns.len()
    }
}

impl LlmProvider for ScriptedFakeProvider {
    fn stream_turn<'a>(
        &'a self,
        request: &TurnRequest,
    ) -> Result<Box<dyn Iterator<Item = ActionResult> + 'a>, ProviderError> {
        let (index, hook) = {
            let mut state = self.state.borrow_mut();
            state.requests.push(request.clone());
            (state.requests.len() - 1, state.hook.clone())
        };
        if let Some(hook) = hook {
            let mut borrow = hook.borrow_mut();
            (*borrow)(index, request);
        }
        let items = {
            let mut state = self.state.borrow_mut();
            state.turns.pop_front().unwrap_or_else(|| {
                vec![Err(ProviderError::Protocol(
                    "scripted fake provider has no more turns".into(),
                ))]
            })
        };
        Ok(Box::new(items.into_iter()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderConfig;

    fn request() -> TurnRequest {
        TurnRequest {
            mode: RunMode::Drive,
            system: "You are Kite.".into(),
            history: vec![HistoryTurn::user("click save")],
            ax_summary: "window \"Settings\"".into(),
            dirty: Some(PixelRect {
                x: 1,
                y: 2,
                w: 3,
                h: 4,
            }),
            clean_jpeg: vec![1, 2, 3],
            annotated_jpeg: Some(vec![4, 5, 6]),
            stroke_meta: vec![StrokeMeta {
                index: 0,
                bbox: [0.1, 0.2, 0.3, 0.4],
                points: 2,
                t0: 10,
                t1: 20,
            }],
            max_tokens: 512,
            thinking: None,
        }
    }

    #[test]
    fn openai_request_body_has_system_history_tool_and_both_images() {
        let provider = OpenAiCompatProvider::new("http://localhost:9/v1/", "", "test-model");
        let body = provider.request_body(&request());
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["tools"][0]["function"]["name"], TOOL_NAME);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "click save");
        let parts = messages[2]["content"].as_array().unwrap();
        let text = parts[0]["text"].as_str().unwrap();
        assert!(text.contains("Settings"), "{text}");
        assert!(text.contains("Dirty rect"), "{text}");
        assert!(text.contains("#1"), "{text}");
        assert!(text.contains("0.1000"), "{text}");
        assert_eq!(parts[1]["type"], "image_url");
        assert!(
            parts[1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/jpeg;base64,")
        );
        assert_eq!(parts[2]["type"], "image_url");
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn text_only_openai_body_uses_string_content() {
        let provider = OpenAiCompatProvider::new("http://localhost:9/v1", "", "m");
        let mut req = request();
        req.clean_jpeg.clear();
        req.annotated_jpeg = None;
        req.stroke_meta.clear();
        let body = provider.request_body(&req);
        let content = &body["messages"][2]["content"];
        assert!(content.is_string(), "{content}");
        assert!(content.as_str().unwrap().contains("No screenshot"));
    }

    #[test]
    fn anthropic_body_merges_observation_into_trailing_user_turn() {
        let provider = AnthropicProvider::new("http://localhost:9/v1", "", "claude-test");
        let body = provider.request_body(&request());
        assert_eq!(body["system"], "You are Kite.");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["name"], TOOL_NAME);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages.len(),
            1,
            "history user turn is merged with observation"
        );
        let content = messages[0]["content"].as_array().unwrap();
        assert!(content[0]["text"].as_str().unwrap().contains("click save"));
        assert!(
            content
                .iter()
                .any(|b| b["text"].as_str().is_some_and(|t| t.contains("Settings")))
        );
        let images: Vec<_> = content.iter().filter(|b| b["type"] == "image").collect();
        assert_eq!(images.len(), 2);
        assert_eq!(images[0]["source"]["media_type"], "image/jpeg");
        assert_eq!(images[0]["source"]["type"], "base64");
    }

    #[test]
    fn provider_from_config_builds_each_variant() {
        let _ = provider_from_config(&ProviderConfig::default());
        let _ = provider_from_config(&ProviderConfig::Anthropic {
            base_url: "https://api.anthropic.com/v1".into(),
            api_key_env: "ANTHROPIC_API_KEY".into(),
            model: "m".into(),
        });
        let cli = provider_from_config(&ProviderConfig::Cli {
            tool: CliTool::Codex,
            model: Some("gpt".into()),
        });
        let _ = cli;
    }

    #[test]
    fn fake_provider_records_requests_and_runs_hook() {
        let fake = ScriptedFakeProvider::new(vec![vec![AgentAction::Wait {
            ms: kite_core::action::WaitMs::new(1).unwrap(),
        }]]);
        let seen = Rc::new(RefCell::new(0usize));
        let seen_clone = seen.clone();
        fake.set_hook(move |_index, req| {
            assert!(req.system.contains("Kite"));
            *seen_clone.borrow_mut() += 1;
        });
        let req = request();
        let items: Vec<_> = fake.stream_turn(&req).unwrap().collect();
        assert_eq!(items.len(), 1);
        assert!(items[0].is_ok());
        assert_eq!(*seen.borrow(), 1);
        assert_eq!(fake.request_count(), 1);
        assert_eq!(
            fake.last_request().unwrap().ax_summary,
            "window \"Settings\""
        );
        let exhausted: Vec<_> = fake.stream_turn(&req).unwrap().collect();
        assert!(matches!(exhausted[0], Err(ProviderError::Protocol(_))));
    }

    #[test]
    fn a_cli_gets_the_pictures_but_no_way_to_act() {
        let dir = tempfile::tempdir().unwrap();
        let started = |tool| {
            let dir = tempfile::tempdir_in(&dir).unwrap();
            let (command, input) = CliProvider::new(tool, Some("m".into()))
                .command(&request(), dir.path())
                .unwrap();
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_str().unwrap().to_owned())
                .collect();
            assert!(
                !args.concat().contains("click save"),
                "{tool:?} shows the prompt in ps"
            );
            assert!(input.contains("click save"));
            let pictures = args.iter().filter(|a| a.ends_with(".jpg"));
            assert!(pictures.clone().all(|p| Path::new(p).starts_with(&dir)));
            (args.join(" "), input, pictures.count())
        };

        let (args, input, _) = started(CliTool::Claude);
        assert!(args.contains("--tools  --strict-mcp-config") && args.ends_with("--model m"));
        let message: Value = serde_json::from_str(&input).unwrap();
        let content = message["message"]["content"].as_array().unwrap();
        assert_eq!(content.iter().filter(|c| c["type"] == "image").count(), 2);
        let prompt_text = content[0]["text"].as_str().unwrap();
        assert!(!prompt_text.contains("ax_invoke"), "{prompt_text}");
        assert!(prompt_text.contains("wheel notches"), "{prompt_text}");
        for name in kite_core::action::action_names(RunMode::Drive) {
            assert!(prompt_text.contains(&name), "missing {name}");
        }

        let (args, _, pictures) = started(CliTool::Codex);
        assert!(args.contains("--ignore-user-config --sandbox read-only --disable shell_tool"));
        assert!(args.ends_with("--model m -") && pictures == 2);

        let (args, _, pictures) = started(CliTool::OpenCode);
        assert!(args.contains("--standalone --agent kite") && pictures == 2);
        let config: Value = serde_json::from_str(OPENCODE_CONFIG).unwrap();
        assert_eq!(config["agent"]["kite"]["permission"], json!({"*": "deny"}));
    }

    #[test]
    fn every_provider_is_told_how_much_to_think() {
        let mut req = request();
        let anthropic = AnthropicProvider::new("http://localhost:9/v1", "", "m");
        let openai = OpenAiCompatProvider::new("http://localhost:9/v1", "", "m");
        assert!(anthropic.request_body(&req).get("output_config").is_none());
        assert!(openai.request_body(&req).get("reasoning_effort").is_none());

        req.thinking = Some(Thinking::XHigh);
        let body = anthropic.request_body(&req);
        assert_eq!(body["output_config"]["effort"], "xhigh");
        assert_eq!(body["thinking"]["type"], "adaptive");
        let body = openai.request_body(&req);
        assert_eq!(body["reasoning_effort"], "xhigh");
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["max_completion_tokens"], 512 + THINKING_TOKENS);

        let args = |tool, model: Option<&str>| {
            let dir = tempfile::tempdir().unwrap();
            let provider = CliProvider::new(tool, model.map(Into::into));
            let (command, _) = provider.command(&req, dir.path())?;
            let args = command.get_args().map(|a| a.to_str().unwrap());
            Ok::<_, ProviderError>(args.collect::<Vec<_>>().join(" "))
        };
        let claude = args(CliTool::Claude, None).unwrap();
        assert!(claude.ends_with("--effort xhigh"));
        let codex = args(CliTool::Codex, None).unwrap();
        assert!(codex.ends_with("-c model_reasoning_effort=\"xhigh\" -"));
        for typed in ["a/b", "a/b#low"] {
            let opencode = args(CliTool::OpenCode, Some(typed)).unwrap();
            assert!(opencode.ends_with("--model a/b#xhigh"));
        }
        assert!(args(CliTool::OpenCode, None).is_err());
    }

    #[test]
    fn reads_each_clis_answer_error_and_models() {
        let claude = concat!(
            "{\"type\":\"system\"}\n",
            "{\"type\":\"result\",\"result\":\"{\\\"actions\\\":[]}\"}\n"
        );
        assert_eq!(cli_reply(CliTool::Claude, claude), "{\"actions\":[]}");
        assert_eq!(cli_reply(CliTool::Codex, " answer\n"), "answer");
        let opencode = concat!(
            "{\"type\":\"step_start\",\"part\":{\"type\":\"step-start\"}}\n",
            "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\"answer\"}}\n"
        );
        assert_eq!(cli_reply(CliTool::OpenCode, opencode), "answer");
        let failed = "{\"type\":\"error\",\"error\":{\"message\":\"Model unavailable: a/b\"}}";
        assert_eq!(
            cli_reply(CliTool::OpenCode, failed),
            "Model unavailable: a/b"
        );

        let catalogue =
            r#"{"models":[{"slug":"a","visibility":"list"},{"slug":"b","visibility":"hide"}]}"#;
        assert_eq!(codex_models(catalogue).unwrap(), ["a"]);
    }
}
