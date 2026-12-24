//! Local speech-to-text through the Hex CLI and its Parakeet model. Audio never
//! leaves the machine, and Hex itself does not need to be running.

use crate::tool;
use kite_core::os::{Check, PlatformError, Result, Status, SttProvider};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Loading the model from cold takes over ten seconds.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Hex fails with this code when a recording has no words.
const NO_SPEECH: &str = "\"no-speech\"";

pub struct HexStt;

impl SttProvider for HexStt {
    fn transcribe(&self, audio: &Path) -> Result<String> {
        // Absolute, so a file named `--help` cannot be read as an option.
        let audio = std::path::absolute(audio)?;
        let mut command = Command::new("hex");
        command.arg("transcribe").arg(audio).arg("--json");
        match tool::run(&mut command, &[], TIMEOUT) {
            Ok(reply) => parse_reply(&reply),
            Err(e) if e.to_string().contains(NO_SPEECH) => Ok(String::new()),
            Err(e) => Err(e),
        }
    }
}

fn parse_reply(json: &[u8]) -> Result<String> {
    #[derive(Deserialize)]
    struct Reply {
        status: String,
        text: Option<String>,
    }
    let bad = |why: String| PlatformError::Unavailable(format!("hex transcribe: {why}"));
    let reply: Reply = serde_json::from_slice(json).map_err(|e| bad(e.to_string()))?;
    match (reply.status.as_str(), reply.text) {
        ("transcript", Some(text)) => Ok(text),
        (status, _) => Err(bad(format!("unexpected status {status:?}"))),
    }
}

fn parakeet_model() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")))?;
    let mut found: Vec<PathBuf> = std::fs::read_dir(data.join("hex/models"))
        .ok()?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("parakeet") && name.ends_with(".gguf")
        })
        .collect();
    found.sort();
    found.pop()
}

pub(crate) fn check() -> Check {
    let (status, detail) = match (tool::find("hex"), parakeet_model()) {
        (Some(hex), Some(model)) => (
            Status::Ok,
            format!("{} with {}", hex.display(), model.display()),
        ),
        (Some(hex), None) => (
            Status::Degraded,
            format!("{} but no Parakeet model", hex.display()),
        ),
        (None, _) => (Status::Missing, "hex is not on PATH".into()),
    };
    Check {
        name: "speech (hex)".into(),
        status,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_transcript_reply_yields_text() {
        let ok = br#"{"version":6,"status":"transcript","text":"Front, center."}"#;
        assert_eq!(parse_reply(ok).unwrap(), "Front, center.");
        assert!(parse_reply(br#"{"version":6,"status":"refused","text":"no model"}"#).is_err());
        assert!(parse_reply(b"loading").is_err());
    }
}
