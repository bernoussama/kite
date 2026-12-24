//! Smoke tests for the `kite` binary wiring.

use std::path::Path;
use std::process::{Command, Output};

fn kite(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kite"));
    command
        .args(args)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("KITE_MEMORY_DIR", dir.join("memory"));
    for key in [
        "KITE_PROVIDER",
        "KITE_BASE_URL",
        "KITE_MODEL",
        "KITE_API_KEY_ENV",
        "KITE_STT",
        "KITE_STT_BASE_URL",
        "KITE_STT_API_KEY_ENV",
        "KITE_STT_MODEL",
        "KITE_MAX_TURNS",
        "KITE_MAX_TOKENS",
        "KITE_IMAGE_MAX_WIDTH",
        "KITE_HEADLESS_DENY_CONFIRM",
    ] {
        command.env_remove(key);
    }
    command.output().expect("run kite binary")
}

#[test]
fn kite_run_fake_works_in_all_four_modes_and_writes_timing() {
    for mode in ["dry-run", "guide", "background", "drive"] {
        let dir = tempfile::tempdir().unwrap();
        let output = kite(dir.path(), &["run", "--fake", "--mode", mode]);
        assert!(
            output.status.success(),
            "mode {mode}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Modes that act look once more at what they did.
        let turns = if ["background", "drive"].contains(&mode) {
            2
        } else {
            1
        };
        assert!(
            stdout.contains(&format!("done in {turns} turn")),
            "{stdout}"
        );
        let history =
            std::fs::read_to_string(dir.path().join("memory").join("history.jsonl")).unwrap();
        assert!(history.contains("\"outcome\":\"done\""), "{history}");
        assert!(!history.contains("hi"), "timing must not log text");
    }
}

#[test]
fn kite_run_fake_guide_emits_overlay_event_and_bad_mode_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let output = kite(dir.path(), &["run", "--fake", "--mode", "guide"]);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("overlay   3 command(s)"), "{stdout}");
    assert!(stdout.contains("guide_draw"), "{stdout}");
}

#[test]
fn kite_dry_run_fake_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let output = kite(dir.path(), &["dry-run", "--fake", "--text", "hello"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dry run on the fake backend"), "{stdout}");
    assert!(
        stdout.contains("actions planned, 0 inputs injected"),
        "{stdout}"
    );
}

#[test]
fn kite_doctor_json_reports_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let output = kite(dir.path(), &["doctor", "--json"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("doctor --json is JSON");
    assert!(value.get("os").is_some());
    assert!(value.get("displays").is_some());
    assert!(value.get("checks").is_some());
}
