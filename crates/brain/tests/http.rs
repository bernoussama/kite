//! Provider and STT HTTP plumbing against a one-shot local TCP server.

use kite_brain::audio::{OpenAiCompatStt, wav_bytes_16k};
use kite_brain::config::BrainConfig;
use kite_brain::provider::{
    AnthropicProvider, LlmProvider, OpenAiCompatProvider, ProviderError, TurnRequest,
};
use kite_core::action::{AgentAction, RunMode, WaitMs};
use kite_core::os::SttProvider;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

struct Server {
    base_url: String,
    request: JoinHandle<String>,
}

impl Server {
    fn finish(self) -> String {
        self.request.join().expect("server thread")
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return request;
        }
        request.extend_from_slice(&buf[..n]);
        if let Some(head) = find(&request, b"\r\n\r\n") {
            let header_text = String::from_utf8_lossy(&request[..head]);
            let content_length = header_text
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let body_start = head + 4;
            if request.len() >= body_start + content_length {
                return request;
            }
        }
    }
}

fn serve(status: u16, content_type: &str, chunks: Vec<Vec<u8>>, delay: Duration) -> Server {
    let content_type = content_type.to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let request = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let reason = if status == 200 { "OK" } else { "Error" };
        write!(
            stream,
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        for chunk in chunks {
            stream.write_all(&chunk).unwrap();
            stream.flush().unwrap();
            if !delay.is_zero() {
                thread::sleep(delay);
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    });
    Server {
        base_url: format!("http://{addr}/v1"),
        request,
    }
}

fn body_base(request: &str) -> &str {
    request.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

fn turn_request() -> TurnRequest {
    TurnRequest {
        mode: RunMode::Drive,
        system: "You are Kite.".into(),
        history: vec![kite_brain::provider::HistoryTurn::user("click save")],
        ax_summary: "Window: Settings".into(),
        dirty: None,
        clean_jpeg: Vec::new(),
        annotated_jpeg: None,
        stroke_meta: Vec::new(),
        max_tokens: 256,
        thinking: None,
    }
}

#[test]
fn openai_compat_provider_streams_sse_actions_from_a_tool_call() {
    let args_a = r#"{"actions":[{"type":"type_text","text":"hi"},"#;
    let args_b = r#"{"type":"done","summary":"ok"}]}"#;
    let event1 = format!(
        "data: {}\n\n",
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args_a}}]}}]})
    );
    let event2 = format!(
        "data: {}\n\n",
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args_b}}]}}]})
    );
    let server = serve(
        200,
        "text/event-stream",
        vec![
            event1.into_bytes(),
            event2.into_bytes(),
            b"data: [DONE]\n\n".to_vec(),
        ],
        Duration::from_millis(5),
    );
    let provider = OpenAiCompatProvider::new(server.base_url.clone(), "", "test-model");
    let items: Vec<_> = provider
        .stream_turn(&turn_request())
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        items,
        vec![
            AgentAction::TypeText { text: "hi".into() },
            AgentAction::Done {
                summary: "ok".into()
            },
        ]
    );
    let request = server.finish();
    assert!(
        request.starts_with("POST /v1/chat/completions HTTP/1.1"),
        "{request}"
    );
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    let body = body_base(&request);
    assert!(body.contains("\"model\":\"test-model\""), "{body}");
    assert!(body.contains("\"stream\":true"), "{body}");
    assert!(body.contains("emit_actions"), "{body}");
    assert!(body.contains("click save"), "{body}");
}

#[test]
fn openai_compat_provider_falls_back_to_non_streaming_json() {
    let content = json!({"actions": [{"type": "wait", "ms": 12}]}).to_string();
    let body = json!({
        "choices": [{"message": {"role": "assistant", "content": content}}]
    })
    .to_string();
    let server = serve(
        200,
        "application/json",
        vec![body.into_bytes()],
        Duration::ZERO,
    );
    let provider = OpenAiCompatProvider::new(server.base_url.clone(), "", "m");
    let items: Vec<_> = provider
        .stream_turn(&turn_request())
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        items,
        vec![AgentAction::Wait {
            ms: WaitMs::new(12).unwrap()
        }]
    );
    let request = server.finish();
    assert!(request.contains("\"stream\":true"));
}

#[test]
fn anthropic_provider_streams_input_json_delta() {
    let start = json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": {"type": "tool_use", "id": "t1", "name": "emit_actions", "input": {}}
    });
    let delta1 = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {"type": "input_json_delta", "partial_json": "{\"actions\":[{\"type\":\"done\","}
    });
    let delta2 = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {"type": "input_json_delta", "partial_json": "\"summary\":\"fin\"}]}"}
    });
    let stop = json!({"type": "content_block_stop", "index": 0});
    let message_stop = json!({"type": "message_stop"});
    let sse = [
        format!("event: content_block_start\ndata: {start}\n\n"),
        format!("event: content_block_delta\ndata: {delta1}\n\n"),
        format!("event: content_block_delta\ndata: {delta2}\n\n"),
        format!("event: content_block_stop\ndata: {stop}\n\n"),
        format!("event: message_stop\ndata: {message_stop}\n\n"),
    ]
    .concat();
    let server = serve(
        200,
        "text/event-stream",
        vec![sse.into_bytes()],
        Duration::ZERO,
    );
    let provider = AnthropicProvider::new(server.base_url.clone(), "", "claude-test");
    let items: Vec<_> = provider
        .stream_turn(&turn_request())
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        items,
        vec![AgentAction::Done {
            summary: "fin".into()
        }]
    );
    let request = server.finish();
    assert!(
        request.starts_with("POST /v1/messages HTTP/1.1"),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("anthropic-version: 2023-06-01")
    );
    let body = body_base(&request);
    assert!(body.contains("\"model\":\"claude-test\""), "{body}");
    assert!(body.contains("emit_actions"), "{body}");
}

#[test]
fn provider_errors_are_reported_without_contacting_a_server() {
    let provider = OpenAiCompatProvider::new("http://127.0.0.1:1/v1", "KITE_MISSING_KEY_X", "m");
    let err = provider.stream_turn(&turn_request()).err().unwrap();
    assert!(matches!(err, ProviderError::MissingKey(_)), "{err}");

    let server = serve(
        500,
        "application/json",
        vec![b"{\"error\":{\"message\":\"boom\"}}".to_vec()],
        Duration::ZERO,
    );
    let provider = OpenAiCompatProvider::new(server.base_url.clone(), "", "m");
    let err = provider.stream_turn(&turn_request()).err().unwrap();
    assert!(
        matches!(err, ProviderError::Status { status: 500, .. }),
        "{err}"
    );
    let _ = server.finish();
}

#[test]
fn openai_compat_stt_uploads_multipart_audio_and_returns_text() {
    let server = serve(
        200,
        "application/json",
        vec![b"{\"text\":\"  click save  \"}".to_vec()],
        Duration::ZERO,
    );
    let stt = OpenAiCompatStt::new(server.base_url.clone(), "", "whisper-test");
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("speech.wav");
    let bytes = wav_bytes_16k(&[0.0f32; 160]).unwrap();
    std::fs::write(&wav, &bytes).unwrap();
    let text = stt.transcribe(&wav).unwrap();
    assert_eq!(text, "click save");
    let request = server.finish();
    assert!(
        request.starts_with("POST /v1/audio/transcriptions HTTP/1.1"),
        "{}",
        &request[..request.len().min(120)]
    );
    assert!(request.contains("multipart/form-data"));
    assert!(request.contains("name=\"file\""));
    assert!(request.contains("filename=\"audio.wav\""));
    assert!(request.contains("name=\"model\""));
    assert!(request.contains("whisper-test"));
}

#[test]
fn default_config_drives_stt_endpoint() {
    let cfg = BrainConfig::default();
    let stt = cfg.stt;
    assert!(matches!(stt, kite_brain::config::SttConfig::HexCli));
}
