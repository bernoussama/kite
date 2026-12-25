//! Every scene renders offscreen, with no display server, to a real picture and tree.

use kite_overlay::scenes::SCENES;
use std::path::Path;
use std::process::{Command, Output};

fn snap(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kite-overlay-snap"))
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .expect("the snapshot binary runs")
}

fn check(scene: &str, dir: &Path) {
    let expected: &[&str] = match scene {
        "hud-bar" | "hud-bar-top" => &[
            "Now turn on two-factor sign-in",
            "Type 14 characters",
            "1 mark",
        ],
        "hud-orb" => &["Open Kite"],
        "hud-heard" => &["two-factor sign-in", "Pause listening", "Thinking"],
        "hud-orb-heard" => &["Open the settings", "Thinking", "Open Kite"],
        "hud-orb-reply" | "hud-orb-reply-top" => &["shown only once", "Dismiss", "Open Kite"],
        "hud-orb-error" => &["did not answer in time", "Dismiss"],
        "hud-orb-countdown" => &[
            "Running in 5",
            "Cancel (Super+Alt+Escape)",
            "Move the mouse or press any key to stop.",
            "Open Kite",
        ],
        "hud-orb-approval" => &[
            "Allow this? (60s)",
            "Delete account",
            "No answer cancels it.",
            "Don't run",
            "Allow (Super+Alt+Y)",
            "Open Kite",
        ],
        "guide-and-ink" => &["Check this first", "#1", "#2", "agent-cursor"],
        "countdown" => &[
            "Running in 5",
            "Cancel (Super+Alt+Escape)",
            "Move the mouse or press any key to stop.",
        ],
        "approval" => &[
            "Allow this? (60s)",
            "Delete account",
            "No answer cancels it.",
            "Don't run",
            "Allow (Super+Alt+Y)",
        ],
        // "luna" is typed, so the other models are not shown.
        "settings-models" => &["OpenCode", "opencode-go/gpt-6-luna", "Extra high"],
        "settings" => &[
            "Base URL",
            "Transcription",
            "System default",
            "GM7 Mono",
            "Conference Speakerphone (not connected)",
            "Screenshot width",
            "When asked",
            "Position",
        ],
        other => panic!("no expectations for {other}"),
    };
    let png = dir.join(format!("{scene}.png"));
    let tree = dir.join(format!("{scene}.json"));
    let (png_arg, tree_arg) = (png.to_str().unwrap(), tree.to_str().unwrap());
    let out = snap(&["--scene", scene, "--snap", png_arg, "--tree", tree_arg]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{scene}: {stderr}");

    let picture = std::fs::read(&png).unwrap();
    assert!(picture.starts_with(b"\x89PNG"), "{scene}");
    let tree = std::fs::read_to_string(&tree).unwrap();
    for text in expected {
        assert!(tree.contains(text), "{scene} should show {text:?}");
    }
    if matches!(scene, "countdown" | "hud-orb-countdown") {
        assert!(!tree.contains("Run Now"), "{scene} must not show Run Now");
    }
}

#[test]
fn every_scene_renders_without_a_display_server() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::thread::scope(|s| {
        for scene in SCENES {
            s.spawn(move || check(scene, dir));
        }
    });
}

#[test]
fn it_refuses_anything_that_could_open_a_window() {
    for args in [
        &[][..],
        &["--scene", "hud-bar"],
        &["--scene", "hud-bar", "--snap"],
        &["--scene", "hud-bar", "--window-script", "x"],
        &["--scene", "hud-bar", "--snap", "x.png", "--realtime"],
    ] {
        assert!(!snap(args).status.success(), "{args:?}");
    }
}
