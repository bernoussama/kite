//! Running helper programs with a hard deadline.

use kite_core::os::{PlatformError, Result};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Locate an executable on `PATH`.
pub fn find(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
}

/// Run to completion and return stdout, killing the program at the deadline.
pub fn run(command: &mut Command, input: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PlatformError::Unavailable(format!("cannot run {name}: {e}")))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");

    // Each pipe gets a thread, so a full one can never deadlock the others.
    let input = input.to_vec();
    std::thread::spawn(move || stdin.write_all(&input));
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let (send, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = send.send(stdout.read_to_end(&mut bytes).map(|_| bytes));
    });

    let Ok(bytes) = output.recv_timeout(timeout) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(PlatformError::Timeout(name));
    };
    let status = child.wait()?;
    if !status.success() {
        let mut why = errors.join().unwrap_or_default();
        if why.trim().is_empty() {
            // Some report errors as JSON on stdout.
            why = String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned();
        }
        return Err(PlatformError::Unavailable(format!(
            "{name} failed ({status}): {}",
            why.trim()
        )));
    }
    Ok(bytes?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_failure_reported_only_on_stdout_keeps_its_reason() {
        let mut command = Command::new("sh");
        command.args(["-c", r#"echo '{"code": "no-speech"}'; exit 4"#]);
        let why = run(&mut command, &[], Duration::from_secs(5)).unwrap_err();
        assert!(why.to_string().contains("\"no-speech\""), "{why}");
    }
}
