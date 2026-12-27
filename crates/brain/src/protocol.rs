//! The model wire protocol: the `emit_actions` tool schema, incremental action
//! scanning from JSON streams, SSE parsers for OpenAI Chat Completions and
//! Anthropic Messages, and non-streaming JSON fallbacks.

use kite_core::action::{AgentAction, RunMode};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const TOOL_NAME: &str = "emit_actions";

const MAX_RAW_CHARS: usize = 2000;

#[derive(Clone, Debug, PartialEq)]
pub enum ProtocolEvent {
    Action(AgentAction),
    Error {
        message: String,
        raw: Option<String>,
    },
}

impl ProtocolEvent {
    fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
            raw: None,
        }
    }

    fn error_with_raw(message: impl Into<String>, raw: &str) -> Self {
        Self::Error {
            message: message.into(),
            raw: Some(redact_raw_reply(raw)),
        }
    }
}

/// Scrub every `"text"` and `"value"` string field from a raw model reply (valid, malformed,
/// or truncated mid-string) and bound it to 2000 characters so typed secrets never reach traces.
pub fn redact_raw_reply(raw: &str) -> String {
    let scrubbed = if let Ok(mut value) = serde_json::from_str::<Value>(raw) {
        redact_json_value(&mut value);
        serde_json::to_string(&value).unwrap_or_else(|_| redact_json_text(raw))
    } else {
        redact_json_text(raw)
    };
    scrubbed.chars().take(MAX_RAW_CHARS).collect()
}

fn redact_json_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if matches!(k.as_str(), "text" | "value") && v.is_string() {
                    *v = Value::String("[redacted]".into());
                } else {
                    redact_json_value(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        _ => {}
    }
}

fn redact_json_text(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i;
            let mut j = i + 1;
            let mut esc = false;
            while j < bytes.len() {
                let b = bytes[j];
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    break;
                }
                j += 1;
            }
            if j >= bytes.len() {
                out.push_str(&raw[start..]);
                break;
            }
            let key = &raw[start + 1..j];
            out.push_str(&raw[start..=j]);
            i = j + 1;
            if matches!(key, "text" | "value") {
                let mut k = i;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b':' {
                    k += 1;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < bytes.len() && bytes[k] == b'"' {
                        out.push_str(&raw[i..=k]);
                        let mut m = k + 1;
                        let mut esc2 = false;
                        while m < bytes.len() {
                            let b = bytes[m];
                            if esc2 {
                                esc2 = false;
                            } else if b == b'\\' {
                                esc2 = true;
                            } else if b == b'"' {
                                break;
                            }
                            m += 1;
                        }
                        out.push_str("[redacted]");
                        if m < bytes.len() {
                            out.push('"');
                            i = m + 1;
                        } else {
                            // Unclosed string at EOF: stop after redacting the tail.
                            break;
                        }
                        continue;
                    }
                }
            }
        } else {
            let ch = raw[i..].chars().next().expect("valid utf8");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// JSON Schema for the `{"actions": [...]}` tool input, generated from `kite-core`.
pub fn actions_schema() -> Value {
    kite_core::action::action_schema()
}

/// JSON Schema filtered to the actions allowed in `mode`.
pub fn actions_schema_for(mode: RunMode) -> Value {
    kite_core::action::action_schema_for(mode)
}

/// OpenAI Chat Completions `tools` entry for `mode`.
pub fn openai_tool_for(mode: RunMode) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL_NAME,
            "description": "Emit one or more ordered desktop actions for the next turn.",
            "parameters": actions_schema_for(mode)
        }
    })
}

/// OpenAI Chat Completions `tools` entry with every action variant.
pub fn openai_tool() -> Value {
    openai_tool_for(RunMode::Drive)
}

/// Anthropic Messages `tools` entry for `mode`.
pub fn anthropic_tool_for(mode: RunMode) -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Emit one or more ordered desktop actions for the next turn.",
        "input_schema": actions_schema_for(mode)
    })
}

/// Anthropic Messages `tools` entry with every action variant.
pub fn anthropic_tool() -> Value {
    anthropic_tool_for(RunMode::Drive)
}

fn looks_like_action_object(candidate: &str) -> bool {
    let Some(rest) = candidate.trim_start().strip_prefix('{') else {
        return false;
    };
    rest.trim_start().starts_with("\"type\"")
}

/// Incrementally scans a JSON fragment stream and yields each action object as
/// soon as its closing brace arrives.
#[derive(Default)]
struct ActionScanner {
    buf: String,
    pos: usize,
    in_string: bool,
    escape: bool,
    stack: Vec<(u8, usize)>,
    actions_emitted: usize,
    errors_emitted: usize,
    finished: bool,
}

impl ActionScanner {
    fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, text: &str) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        self.buf.push_str(text);
        let bytes = self.buf.as_bytes();
        let mut closed: Vec<(usize, usize)> = Vec::new();
        let mut i = self.pos;
        while i < bytes.len() {
            let b = bytes[i];
            if self.in_string {
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == b'"' {
                    self.in_string = false;
                }
            } else {
                match b {
                    b'"' => self.in_string = true,
                    b'{' | b'[' => self.stack.push((b, i)),
                    b'}' | b']' => {
                        let open = if b == b'}' { b'{' } else { b'[' };
                        if let Some(idx) = self.stack.iter().rposition(|(c, _)| *c == open) {
                            let (_, start) = self.stack[idx];
                            self.stack.truncate(idx);
                            if b == b'}' {
                                closed.push((start, i + 1));
                            }
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        self.pos = i;
        let mut events = Vec::new();
        for (start, end) in closed {
            let candidate = self.buf[start..end].to_owned();
            self.parse_candidate(&candidate, &mut events);
        }
        events
    }

    fn parse_candidate(&mut self, candidate: &str, out: &mut Vec<ProtocolEvent>) {
        match serde_json::from_str::<Value>(candidate) {
            Ok(Value::Object(map)) => {
                if !map.contains_key("type") {
                    return;
                }
                match serde_json::from_value::<AgentAction>(Value::Object(map)) {
                    Ok(action) => {
                        self.actions_emitted += 1;
                        out.push(ProtocolEvent::Action(action));
                    }
                    Err(err) => {
                        self.errors_emitted += 1;
                        out.push(ProtocolEvent::error_with_raw(
                            format!("invalid action JSON: {err}"),
                            candidate,
                        ));
                    }
                }
            }
            Ok(_) => {}
            Err(err) => {
                if looks_like_action_object(candidate) {
                    self.errors_emitted += 1;
                    out.push(ProtocolEvent::error_with_raw(
                        format!("malformed action JSON: {err}"),
                        candidate,
                    ));
                }
            }
        }
    }

    fn finish(&mut self) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        let trimmed = self.buf.trim();
        if trimmed.is_empty() {
            return events;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => {
                if self.actions_emitted == 0 {
                    actions_from_value(&value, &mut events, 0);
                }
            }
            Err(err) => {
                if self.actions_emitted == 0 && self.errors_emitted == 0 {
                    events.push(ProtocolEvent::error_with_raw(
                        format!("malformed action JSON: {err}"),
                        trimmed,
                    ));
                } else if self.actions_emitted > 0
                    && self.errors_emitted == 0
                    && !self.stack.is_empty()
                {
                    events.push(ProtocolEvent::error_with_raw(
                        format!("incomplete action JSON after valid actions: {err}"),
                        trimmed,
                    ));
                }
            }
        }
        events
    }
}

fn looks_like_json_container(text: &str) -> bool {
    let trimmed = strip_json_fences(text).trim_start();
    trimmed.starts_with('{') || trimmed.starts_with('[')
}

fn push_action_or_error(value: Value, out: &mut Vec<ProtocolEvent>) {
    let raw = value.to_string();
    match serde_json::from_value::<AgentAction>(value) {
        Ok(action) => out.push(ProtocolEvent::Action(action)),
        Err(err) => out.push(ProtocolEvent::error_with_raw(
            format!("invalid action JSON: {err}"),
            &raw,
        )),
    }
}

fn action_from_value(value: &Value, out: &mut Vec<ProtocolEvent>, depth: usize) {
    if depth > 4 {
        return;
    }
    match value {
        Value::Object(map) if map.contains_key("type") => push_action_or_error(value.clone(), out),
        // Models occasionally insert a bare label such as "wait" inside `"actions": [...]`.
        Value::String(text) if !looks_like_json_container(text) => {}
        other => actions_from_value(other, out, depth + 1),
    }
}

fn actions_from_value(value: &Value, out: &mut Vec<ProtocolEvent>, depth: usize) {
    if depth > 4 {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                action_from_value(item, out, depth);
            }
        }
        Value::Object(map) => {
            if let Some(actions) = map.get("actions") {
                match actions {
                    Value::Array(items) => {
                        for item in items {
                            action_from_value(item, out, depth);
                        }
                    }
                    other => action_from_value(other, out, depth),
                }
            } else if let Some(action) = map.get("action") {
                action_from_value(action, out, depth);
            } else if map.contains_key("type") {
                push_action_or_error(value.clone(), out);
            } else if let Some(Value::String(content)) = map.get("content") {
                actions_from_value(&Value::String(content.clone()), out, depth + 1);
            }
        }
        Value::String(text) => {
            out.extend(parse_actions_text_depth(text, depth + 1));
        }
        _ => {}
    }
}

fn strip_json_fences(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let body = rest.split_once('\n').map_or("", |(_, body)| body);
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

fn parse_actions_text_depth(text: &str, depth: usize) -> Vec<ProtocolEvent> {
    let trimmed = strip_json_fences(text);
    if trimmed.is_empty() || depth > 4 {
        return Vec::new();
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        let mut out = Vec::new();
        actions_from_value(&value, &mut out, depth);
        if !out.is_empty() {
            return out;
        }
    }
    let mut scanner = ActionScanner::new();
    let mut events = scanner.push(trimmed);
    events.extend(scanner.finish());
    if events.is_empty() {
        events.push(ProtocolEvent::error_with_raw(
            "model output did not contain valid JSON actions",
            trimmed,
        ));
    }
    events
}

/// Parse actions from a complete model text response (JSON, fenced JSON, or text
/// containing action objects), recovering individual valid actions from malformed
/// JSON and reporting errors for the rest.
pub fn parse_actions_text(text: &str) -> Vec<ProtocolEvent> {
    parse_actions_text_depth(text, 0)
}

#[derive(Clone, Debug, Default)]
struct SseReader {
    pending: Vec<u8>,
    event: String,
    data: Vec<String>,
}

struct SseFrame {
    #[allow(dead_code)]
    event: Option<String>,
    data: String,
}

impl SseReader {
    fn feed(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.pending.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.line(&line, &mut frames);
        }
        frames
    }

    fn line(&mut self, line: &str, frames: &mut Vec<SseFrame>) {
        if line.is_empty() {
            self.dispatch(frames);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            self.data.push(rest.to_owned());
        }
    }

    fn dispatch(&mut self, frames: &mut Vec<SseFrame>) {
        if self.data.is_empty() {
            self.event.clear();
            return;
        }
        let data = self.data.join("\n");
        self.data.clear();
        let event = if self.event.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.event))
        };
        frames.push(SseFrame { event, data });
    }

    fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            let line = String::from_utf8_lossy(&pending);
            self.line(line.trim_end_matches('\r'), &mut frames);
        }
        self.dispatch(&mut frames);
        frames
    }
}

fn malformed_sse(err: impl std::fmt::Display, raw: &str) -> ProtocolEvent {
    ProtocolEvent::error_with_raw(format!("malformed SSE JSON: {err}"), raw)
}

fn provider_error(value: &Value) -> Option<ProtocolEvent> {
    let error = value.get("error")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| error.to_string(), str::to_owned);
    Some(ProtocolEvent::error(format!("provider error: {message}")))
}

/// Incremental SSE parser for OpenAI-compatible Chat Completions streams.
#[derive(Default)]
pub struct OpenAiSseParser {
    sse: SseReader,
    tools: BTreeMap<u64, ActionScanner>,
    content: ActionScanner,
    finished: bool,
}

impl OpenAiSseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_str(&mut self, chunk: &str) -> Vec<ProtocolEvent> {
        self.feed(chunk.as_bytes())
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        let mut events = Vec::new();
        for frame in self.sse.feed(chunk) {
            if self.finished {
                break;
            }
            self.frame(&frame.data, &mut events);
        }
        events
    }

    fn frame(&mut self, data: &str, out: &mut Vec<ProtocolEvent>) {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed == "[DONE]" {
            out.extend(self.finish_internal());
            return;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(err) => {
                let lines: Vec<&str> = trimmed
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                if lines.len() > 1
                    && lines.iter().all(|line| {
                        *line == "[DONE]" || serde_json::from_str::<Value>(line).is_ok()
                    })
                {
                    for line in lines {
                        self.frame(line, out);
                        if self.finished {
                            break;
                        }
                    }
                } else {
                    out.push(malformed_sse(err, trimmed));
                }
                return;
            }
        };
        if let Some(event) = provider_error(&value) {
            out.push(event);
            return;
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return;
        };
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                self.body(delta, out);
            }
            if let Some(message) = choice.get("message") {
                self.body(message, out);
            }
        }
    }

    fn body(&mut self, body: &Value, out: &mut Vec<ProtocolEvent>) {
        if let Some(tool_calls) = body.get("tool_calls").and_then(Value::as_array) {
            for (position, call) in tool_calls.iter().enumerate() {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(position as u64);
                let Some(arguments) = call.get("function").and_then(|f| f.get("arguments")) else {
                    continue;
                };
                match arguments {
                    Value::String(text) if !text.is_empty() => {
                        let scanner = self.tools.entry(index).or_default();
                        out.extend(scanner.push(text));
                    }
                    Value::Object(_) => {
                        let scanner = self.tools.entry(index).or_default();
                        out.extend(scanner.push(&arguments.to_string()));
                    }
                    _ => {}
                }
            }
        }
        if let Some(content) = body.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            out.extend(self.content.push(content));
        }
    }

    fn finish_internal(&mut self) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        for scanner in self.tools.values_mut() {
            events.extend(scanner.finish());
        }
        events.extend(self.content.finish());
        events
    }

    pub fn finish(&mut self) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        let mut events = Vec::new();
        for frame in self.sse.finish() {
            if self.finished {
                break;
            }
            self.frame(&frame.data, &mut events);
        }
        if !self.finished {
            events.extend(self.finish_internal());
        }
        events
    }
}

/// Incremental SSE parser for Anthropic Messages streams (`input_json_delta`).
#[derive(Default)]
pub struct AnthropicSseParser {
    sse: SseReader,
    tools: BTreeMap<u64, ActionScanner>,
    text: String,
    finished: bool,
}

impl AnthropicSseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_str(&mut self, chunk: &str) -> Vec<ProtocolEvent> {
        self.feed(chunk.as_bytes())
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        let mut events = Vec::new();
        for frame in self.sse.feed(chunk) {
            if self.finished {
                break;
            }
            self.frame(&frame.data, &mut events);
        }
        events
    }

    fn frame(&mut self, data: &str, out: &mut Vec<ProtocolEvent>) {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            if trimmed == "[DONE]" {
                out.extend(self.finish_internal());
            }
            return;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(err) => {
                let lines: Vec<&str> = trimmed
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                if lines.len() > 1
                    && lines
                        .iter()
                        .all(|l| serde_json::from_str::<Value>(l).is_ok())
                {
                    for line in lines {
                        self.frame(line, out);
                        if self.finished {
                            break;
                        }
                    }
                } else {
                    out.push(malformed_sse(err, trimmed));
                }
                return;
            }
        };
        if let Some(event) = provider_error(&value) {
            out.push(event);
            return;
        }
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
        match value.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                if let Some(block) = value.get("content_block") {
                    match block.get("type").and_then(Value::as_str) {
                        Some("tool_use") => {
                            let scanner = self.tools.entry(index).or_default();
                            if let Some(input) = block.get("input")
                                && input.as_object().is_some_and(|m| !m.is_empty())
                            {
                                out.extend(scanner.push(&input.to_string()));
                            }
                        }
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                self.text.push_str(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("content_block_delta") => {
                if let Some(delta) = value.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("input_json_delta") => {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            {
                                let scanner = self.tools.entry(index).or_default();
                                out.extend(scanner.push(partial));
                            }
                        }
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                self.text.push_str(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("content_block_stop") => {
                if let Some(mut scanner) = self.tools.remove(&index) {
                    out.extend(scanner.finish());
                }
            }
            Some("message_stop") => {
                out.extend(self.finish_internal());
            }
            Some("error") => {
                let message = value
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                out.push(ProtocolEvent::error(format!("provider error: {message}")));
            }
            _ => {}
        }
    }

    fn finish_internal(&mut self) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        for (_, scanner) in std::mem::take(&mut self.tools) {
            // Remove and finish each scanner.
            let mut scanner = scanner;
            events.extend(scanner.finish());
        }
        if !events
            .iter()
            .any(|event| matches!(event, ProtocolEvent::Action(_)))
            && !self.text.trim().is_empty()
        {
            // Text fallback: only keep parsed actions, never complain about prose.
            let parsed = parse_actions_text(&self.text);
            events.extend(
                parsed
                    .into_iter()
                    .filter(|event| matches!(event, ProtocolEvent::Action(_))),
            );
        }
        events
    }

    pub fn finish(&mut self) -> Vec<ProtocolEvent> {
        if self.finished {
            return Vec::new();
        }
        let mut events = Vec::new();
        for frame in self.sse.finish() {
            if self.finished {
                break;
            }
            self.frame(&frame.data, &mut events);
        }
        if !self.finished {
            events.extend(self.finish_internal());
        }
        events
    }
}

/// Parse a non-streaming OpenAI Chat Completions response (JSON fallback).
pub fn parse_openai_response(body: &[u8]) -> Vec<ProtocolEvent> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(err) => {
            let text = String::from_utf8_lossy(body);
            return vec![ProtocolEvent::error_with_raw(
                format!("malformed provider JSON: {err}"),
                &text,
            )];
        }
    };
    if let Some(event) = provider_error(&value) {
        return vec![event];
    }
    let mut events = Vec::new();
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        for choice in choices {
            let message = choice.get("message").or_else(|| choice.get("delta"));
            let Some(message) = message else { continue };
            let mut tool_actions = 0usize;
            if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    let Some(arguments) = call.get("function").and_then(|f| f.get("arguments"))
                    else {
                        continue;
                    };
                    let parsed = match arguments {
                        Value::String(text) => parse_actions_text(text),
                        Value::Object(_) => parse_actions_text(&arguments.to_string()),
                        _ => continue,
                    };
                    tool_actions += parsed
                        .iter()
                        .filter(|event| matches!(event, ProtocolEvent::Action(_)))
                        .count();
                    events.extend(parsed);
                }
            }
            if tool_actions == 0
                && let Some(content) = message.get("content").and_then(Value::as_str)
                && !content.trim().is_empty()
            {
                events.extend(parse_actions_text(content));
            }
        }
    }
    if events.is_empty() {
        let text = String::from_utf8_lossy(body);
        events.extend(parse_actions_text(&text));
    }
    events
}

/// Parse a non-streaming Anthropic Messages response (JSON fallback).
pub fn parse_anthropic_response(body: &[u8]) -> Vec<ProtocolEvent> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(err) => {
            let text = String::from_utf8_lossy(body);
            return vec![ProtocolEvent::error_with_raw(
                format!("malformed provider JSON: {err}"),
                &text,
            )];
        }
    };
    if let Some(event) = provider_error(&value) {
        return vec![event];
    }
    let mut events = Vec::new();
    let mut text = String::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    let Some(input) = block.get("input") else {
                        continue;
                    };
                    match input {
                        Value::String(text) => events.extend(parse_actions_text(text)),
                        other => {
                            let mut parsed = Vec::new();
                            actions_from_value(other, &mut parsed, 0);
                            events.extend(parsed);
                        }
                    }
                }
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text.push_str(t);
                    }
                }
                _ => {}
            }
        }
    }
    if !events
        .iter()
        .any(|event| matches!(event, ProtocolEvent::Action(_)))
        && !text.trim().is_empty()
    {
        events.extend(parse_actions_text(&text));
    }
    if events.is_empty() {
        let text = String::from_utf8_lossy(body);
        events.extend(parse_actions_text(&text));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_core::action::{ClickCount, MouseButton, ScrollNotches, Target, WaitMs};

    fn only_actions(events: Vec<ProtocolEvent>) -> Vec<AgentAction> {
        events
            .into_iter()
            .filter_map(|e| match e {
                ProtocolEvent::Action(a) => Some(a),
                ProtocolEvent::Error { .. } => None,
            })
            .collect()
    }

    fn errors(events: &[ProtocolEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                ProtocolEvent::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tool_schema_covers_every_action_variant() {
        let schema = actions_schema();
        let variants = schema["properties"]["actions"]["items"]["oneOf"]
            .as_array()
            .or_else(|| schema["properties"]["actions"]["items"]["anyOf"].as_array())
            .unwrap();
        let names: Vec<&str> = variants
            .iter()
            .filter_map(|v| {
                let ty = &v["properties"]["type"];
                ty.get("const").and_then(Value::as_str).or_else(|| {
                    ty.get("enum")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                })
            })
            .collect();
        for name in [
            "ax_set_value",
            "click",
            "drag",
            "scroll",
            "type_text",
            "key_chord",
            "guide_draw",
            "wait",
            "done",
        ] {
            assert!(names.contains(&name), "missing {name}");
        }
        assert!(!names.contains(&"ax_invoke"));
        assert_eq!(openai_tool()["function"]["name"], TOOL_NAME);
        assert_eq!(anthropic_tool()["name"], TOOL_NAME);
    }

    #[test]
    fn bare_strings_inside_actions_are_skipped_without_error() {
        let events = parse_actions_text(r#"{"actions":[{"type":"wait","ms":1},"wait"]}"#);
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(
            only_actions(events),
            vec![AgentAction::Wait {
                ms: WaitMs::new(1).unwrap()
            }]
        );
    }

    #[test]
    fn redact_raw_reply_scrubs_text_and_value_in_valid_and_broken_json() {
        let valid = r#"{"actions":[{"type":"type_text","text":"s3cr3t!"},{"type":"ax_set_value","id":"a1","value":"pw-42"}]}"#;
        let out = redact_raw_reply(valid);
        assert!(!out.contains("s3cr3t!") && !out.contains("pw-42"), "{out}");
        assert!(out.contains("[redacted]"), "{out}");

        let broken =
            r#"{"actions":[{"type":"type_text","text":"my-typed-secret"},{"type":"click","#;
        let out = redact_raw_reply(broken);
        assert!(!out.contains("my-typed-secret"), "{out}");
        assert!(out.contains("[redacted]"), "{out}");

        let truncated = r#"{"actions":[{"type":"ax_set_value","id":"a1","value":"unclosed-secret"#;
        let out = redact_raw_reply(truncated);
        assert!(!out.contains("unclosed-secret"), "{out}");
        assert!(out.contains("[redacted]"), "{out}");
    }

    #[test]
    fn openai_sse_emits_actions_before_eof_and_survives_malformed_json() {
        let first = r#"{"type":"type_text","text":"hello"}"#;
        let second = r#"{"type":"done","summary":"ok"}"#;
        let args1 = format!(r#"{{"actions":[{first},"#);
        let args2 = format!(r#"{second}]}}"#);
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args1}}]}}]})
            ),
            "data: {not json\n\n".to_owned(),
            format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args2}}]}}]})
            ),
            "data: [DONE]\n\n".to_owned(),
        ];
        let mut parser = OpenAiSseParser::new();
        // Feed in small byte slices that split SSE lines and UTF-8 JSON.
        let joined = chunks.concat();
        let bytes = joined.as_bytes();
        let mut all = Vec::new();
        let mut emitted_before_done = None;
        let mut split = 0;
        for (i, chunk) in bytes.chunks(7).enumerate() {
            let events = parser.feed(chunk);
            if emitted_before_done.is_none()
                && events.iter().any(|e| matches!(e, ProtocolEvent::Action(_)))
            {
                emitted_before_done = Some(i);
            }
            all.extend(events);
            split = i;
        }
        assert!(emitted_before_done.is_some(), "emitted before stream end");
        assert!(emitted_before_done.unwrap() < split);
        assert!(!errors(&all).is_empty(), "malformed SSE line reported");
        let actions = only_actions(all);
        assert_eq!(
            actions,
            vec![
                AgentAction::TypeText {
                    text: "hello".into()
                },
                AgentAction::Done {
                    summary: "ok".into()
                }
            ]
        );
    }

    #[test]
    fn openai_sse_handles_content_json_and_incomplete_tail() {
        let mut parser = OpenAiSseParser::new();
        let mut events = Vec::new();
        for text in [
            "```json\n{\"actions\":[{\"type\":\"click\",\"target\":{\"norm\":{\"x\":0.5,",
            "\"y\":0.5}}}]}\n```",
        ] {
            events.extend(parser.feed_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"content":text}}]})
            )));
        }
        let actions: Vec<_> = events
            .into_iter()
            .filter_map(|e| match e {
                ProtocolEvent::Action(a) => Some(a),
                other => {
                    assert!(matches!(other, ProtocolEvent::Error { .. }));
                    None
                }
            })
            .collect();
        assert_eq!(
            actions,
            vec![AgentAction::Click {
                target: Target::Norm(kite_core::coords::NormPt::new(0.5, 0.5).unwrap()),
                button: MouseButton::Left,
                count: ClickCount::ONE,
            }]
        );
    }

    #[test]
    fn anthropic_sse_streams_input_json_delta_per_action() {
        let mut parser = AnthropicSseParser::new();
        let start = json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": {"type": "tool_use", "id": "toolu_1", "name": TOOL_NAME, "input": {}}
        });
        let partials = [
            r#"{"actions":[{"type":"wait","ms":10},"#,
            r#"{"type":"scroll","target":{"ax_id":"a2"},"dy":-3}]}"#,
        ];
        let mut events = parser.feed_str(&format!("event: content_block_start\ndata: {start}\n\n"));
        assert!(events.is_empty(), "{events:?}");
        let split_at = partials[0].len() / 2;
        events.extend(parser.feed_str(&format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":&partials[0][..split_at]}})
        )));
        assert!(events.is_empty(), "must wait for object completion");
        events.extend(parser.feed_str(&format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":&partials[0][split_at..]}})
        )));
        assert_eq!(
            only_actions(events.clone()),
            vec![AgentAction::Wait {
                ms: WaitMs::new(10).unwrap()
            }]
        );
        let mut rest = parser.feed_str(&format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":partials[1]}})
        ));
        rest.extend(parser.feed_str(
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        ));
        rest.extend(parser.feed_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"));
        assert_eq!(
            only_actions(rest),
            vec![AgentAction::Scroll {
                target: Target::AxId("a2".into()),
                dx: ScrollNotches::ZERO,
                dy: ScrollNotches::new(-3).unwrap(),
            }]
        );
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn anthropic_sse_malformed_chunk_recovers() {
        let mut parser = AnthropicSseParser::new();
        let mut events = parser.feed_str(
            "event: content_block_delta\ndata: {broken\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"actions\\\":[{\\\"type\\\":\\\"done\\\",\\\"summary\\\":\\\"ok\\\"}]}\"}}\n\n",
        );
        events.extend(parser.finish());
        assert!(!errors(&events).is_empty());
        assert_eq!(
            only_actions(events),
            vec![AgentAction::Done {
                summary: "ok".into()
            }]
        );
    }

    #[test]
    fn non_streaming_fallbacks_parse_tool_calls_and_recover_malformed_actions() {
        let openai = json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "type": "function",
                        "function": {"name": TOOL_NAME, "arguments": "{\"actions\":[{\"type\":\"wait\",\"ms\":5},{\"type\":\"bogus\"},{\"type\":\"done\",\"summary\":\"fin\"}]}"}
                    }]
                }
            }]
        });
        let events = parse_openai_response(openai.to_string().as_bytes());
        assert!(
            !errors(&events).is_empty(),
            "bad action reported: {events:?}"
        );
        assert_eq!(
            only_actions(events),
            vec![
                AgentAction::Wait {
                    ms: WaitMs::new(5).unwrap()
                },
                AgentAction::Done {
                    summary: "fin".into()
                }
            ]
        );

        let anthropic = json!({
            "content": [
                {"type": "text", "text": "working"},
                {"type": "tool_use", "id": "t1", "name": TOOL_NAME, "input": {"actions": [{"type": "done", "summary": "ok"}]}}
            ]
        });
        assert_eq!(
            only_actions(parse_anthropic_response(anthropic.to_string().as_bytes())),
            vec![AgentAction::Done {
                summary: "ok".into()
            }]
        );

        let broken = parse_openai_response(b"{not json");
        assert_eq!(errors(&broken).len(), 1);
    }

    #[test]
    fn malformed_action_inside_stream_reports_error_and_keeps_later_actions() {
        let mut scanner = ActionScanner::new();
        let mut events = scanner.push(
            r#"{"actions":[{"type":"wait","ms":15},{"type":"click","target":},{"type":"done","summary":"ok"}]}"#,
        );
        events.extend(scanner.finish());
        assert_eq!(errors(&events).len(), 1, "{events:?}");
        assert_eq!(
            only_actions(events),
            vec![
                AgentAction::Wait {
                    ms: WaitMs::new(15).unwrap()
                },
                AgentAction::Done {
                    summary: "ok".into()
                }
            ]
        );
    }

    #[test]
    fn streaming_text_without_json_reports_error_on_finish() {
        let mut scanner = ActionScanner::new();
        assert!(scanner.push("I cannot do that").is_empty());
        let events = scanner.finish();
        assert_eq!(errors(&events).len(), 1);
    }
}
