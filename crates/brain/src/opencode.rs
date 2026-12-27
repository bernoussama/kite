//! One private OpenCode server for as long as Kite runs, so a turn costs a request rather
//! than a boot. Turns go to `generate`, which offers the model no tools and adds nothing to
//! the session's history, so no screenshot is saved.

use crate::config::{CliTool, ProviderConfig};
use crate::provider::ProviderError;
use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;
use tempfile::TempDir;

/// An agent that may do nothing, in a session that is never shared. Added to the user's own
/// configuration for one process, so their accounts and models still work.
const CONFIG: &str = r#"{"share":"disabled","agent":{"kite":{"mode":"primary","prompt":"You control a desktop only through the JSON you answer with.","permission":{"*":"deny"}}}}"#;

const START_TIMEOUT: Duration = Duration::from_secs(60);

static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn server() -> MutexGuard<'static, Option<Server>> {
    SERVER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Start the server while the user is still busy, if turns will need it.
pub fn prewarm(config: &ProviderConfig) {
    if let ProviderConfig::Cli {
        tool: CliTool::OpenCode,
        ..
    } = config
    {
        // A failure here shows up, with its reason, on the first turn.
        std::thread::spawn(|| {
            let _ = running(&mut server());
        });
    }
}

/// Delete the session and stop the server. Should Kite die first, the server still exits,
/// because its standard input closes.
pub fn shutdown() {
    server().take();
}

/// One model turn. `model` is `provider/model`, with an optional `#variant`.
pub(crate) fn generate<'a>(
    model: Option<&str>,
    prompt: &str,
    pictures: impl Iterator<Item = (&'static str, &'a [u8])>,
    timeout: Duration,
) -> Result<String, ProviderError> {
    let mut guard = server();
    let server = running(&mut guard)?;
    let session = match &server.session {
        Some((of, id)) if of.as_deref() == model => id.clone(),
        _ => {
            server.end_session();
            let id = server.api.create_session(model)?;
            server.session = Some((model.map(str::to_owned), id.clone()));
            id
        }
    };
    server.api.generate(&session, prompt, pictures, timeout)
}

/// The running server, started if there is none or the last one has exited.
fn running(slot: &mut Option<Server>) -> Result<&mut Server, ProviderError> {
    if let Some(server) = slot
        && !matches!(server.child.try_wait(), Ok(None))
    {
        *slot = None;
    }
    match slot {
        Some(server) => Ok(server),
        None => Ok(slot.insert(Server::start()?)),
    }
}

struct Server {
    child: Child,
    api: Api,
    /// The model the session was made for, and the session's id.
    session: Option<(Option<String>, String)>,
    /// Away from any project, whose instructions and settings OpenCode would load.
    _dir: TempDir,
}

impl Server {
    fn start() -> Result<Self, ProviderError> {
        let dir = tempfile::Builder::new()
            .prefix("kite")
            .tempdir()
            .map_err(|err| error(format!("cannot create temp dir: {err}")))?;
        let mut secret = [0u8; 24];
        getrandom::fill(&mut secret).map_err(|err| error(format!("no randomness: {err}")))?;
        let password = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
        let mut child = Command::new(CliTool::OpenCode.program())
            .args(["serve", "--stdio", "--port", "0"])
            .current_dir(dir.path())
            .env("OPENCODE_CONFIG_CONTENT", CONFIG)
            .env("OPENCODE_PASSWORD", &password)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| error(format!("cannot run opencode: {err}")))?;
        let stdout = child.stdout.take();
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            let Some(stdout) = stdout else { return };
            // Read to the end, or a full pipe would stall the server.
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && let Some(url) = value["url"].as_str()
                {
                    let _ = tell.send(url.to_owned());
                }
            }
        });
        let started = told
            .recv_timeout(START_TIMEOUT)
            .map_err(|_| error("opencode serve did not start".into()))
            .and_then(|url| Api::new(url, password));
        match started {
            Ok(api) => Ok(Self {
                child,
                api,
                session: None,
                _dir: dir,
            }),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(err)
            }
        }
    }

    fn end_session(&mut self) {
        if let Some((_, id)) = self.session.take() {
            // It holds nothing: `generate` leaves no history.
            let _ = self.api.delete_session(&id);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.end_session();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Api {
    url: String,
    password: String,
    client: Client,
}

impl Api {
    fn new(url: String, password: String) -> Result<Self, ProviderError> {
        // The server is on this machine; a proxy from the environment must not see the screen.
        let client = Client::builder()
            .no_proxy()
            .build()
            .map_err(|err| error(err.to_string()))?;
        Ok(Self {
            url,
            password,
            client,
        })
    }

    fn create_session(&self, model: Option<&str>) -> Result<String, ProviderError> {
        let mut body = json!({"agent": "kite", "title": "Kite"});
        if let Some(model) = model {
            let (name, variant) = match model.split_once('#') {
                Some((name, variant)) => (name, Some(variant)),
                None => (model, None),
            };
            let (provider, id) = name
                .split_once('/')
                .ok_or_else(|| error(format!("name the model as provider/model, not {name}")))?;
            body["model"] = json!({"providerID": provider, "id": id});
            if let Some(variant) = variant {
                body["model"]["variant"] = variant.into();
            }
        }
        let url = format!("{}/api/session", self.url);
        let reply = self.send(self.client.post(url).json(&body), Duration::from_secs(30))?;
        let id = reply["data"]["id"].as_str();
        Ok(id
            .ok_or_else(|| error("opencode made a session without an id".into()))?
            .to_owned())
    }

    fn generate<'a>(
        &self,
        session: &str,
        prompt: &str,
        pictures: impl Iterator<Item = (&'static str, &'a [u8])>,
        timeout: Duration,
    ) -> Result<String, ProviderError> {
        let files: Vec<Value> = pictures
            .map(|(name, jpeg)| {
                let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
                json!({"name": name, "uri": format!("data:image/jpeg;base64,{data}")})
            })
            .collect();
        let url = format!("{}/api/session/{session}/generate", self.url);
        let body = json!({"prompt": prompt, "files": files});
        let reply = self.send(self.client.post(url).json(&body), timeout)?;
        Ok(reply["data"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    fn delete_session(&self, session: &str) -> Result<(), ProviderError> {
        let url = format!("{}/api/session/{session}", self.url);
        let request = self.client.delete(url).timeout(Duration::from_secs(5));
        request
            .basic_auth("opencode", Some(&self.password))
            .send()
            .map(drop)
            .map_err(|err| error(err.to_string()))
    }

    fn send(&self, request: RequestBuilder, timeout: Duration) -> Result<Value, ProviderError> {
        let response = request
            .basic_auth("opencode", Some(&self.password))
            .timeout(timeout)
            .send()
            .map_err(|err| error(format!("opencode did not answer: {err}")))?;
        let status = response.status();
        let body = response
            .text()
            .map_err(|err| error(format!("opencode's answer broke off: {err}")))?;
        if !status.is_success() {
            let reason: String = body.chars().take(400).collect();
            return Err(error(format!("opencode failed ({status}): {reason}")));
        }
        serde_json::from_str(&body).map_err(|err| error(format!("unreadable answer: {err}")))
    }
}

fn error(message: String) -> ProviderError {
    ProviderError::Cli(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers one request per reply and returns what was asked.
    fn serve(replies: [&'static str; 2]) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let answer = |reply: &str| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&request).to_lowercase();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head.split("content-length: ").nth(1);
                        let length = length.and_then(|l| l.lines().next()?.parse::<usize>().ok());
                        if read == 0 || body.len() >= length.unwrap_or(0) {
                            break;
                        }
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
                String::from_utf8(request).unwrap()
            };
            replies.map(answer).to_vec()
        });
        (url, asked)
    }

    #[test]
    fn a_turn_sends_the_pictures_to_an_agent_that_may_do_nothing() {
        let (url, asked) = serve([
            r#"{"data":{"id":"ses_1"}}"#,
            r#"{"data":{"text":"answer"}}"#,
        ]);
        let api = Api::new(url, "secret".into()).unwrap();
        let session = api.create_session(Some("acme/org/model#high")).unwrap();
        let pictures = [("clean.jpg", &[1u8, 2, 3][..])];
        let text = api
            .generate(&session, "click save", pictures.into_iter(), START_TIMEOUT)
            .unwrap();
        assert_eq!(text, "answer");

        let asked = asked.join().unwrap();
        let body = |request: &str| -> Value {
            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
        };
        assert_eq!(
            body(&asked[0]),
            json!({"agent": "kite", "title": "Kite",
                "model": {"providerID": "acme", "id": "org/model", "variant": "high"}})
        );
        assert!(asked[1].starts_with("POST /api/session/ses_1/generate "));
        assert_eq!(
            body(&asked[1]),
            json!({"prompt": "click save",
                "files": [{"name": "clean.jpg", "uri": "data:image/jpeg;base64,AQID"}]})
        );
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        assert_eq!(config["agent"]["kite"]["permission"], json!({"*": "deny"}));
    }
}
