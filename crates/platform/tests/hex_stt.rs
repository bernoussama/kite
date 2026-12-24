//! Local Parakeet STT through the Hex CLI. Skipped cleanly when `hex` is absent
//! (for example in CI).

use kite_core::os::SttProvider;
use kite_platform::stt::HexStt;
use std::path::PathBuf;
use std::process::Command;

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

#[test]
fn hex_transcribes_a_generated_speech_wav() {
    if on_path("hex").is_none() {
        eprintln!("skipping local Hex STT test: `hex` is not installed");
        return;
    }
    let espeak = on_path("espeak-ng").or_else(|| on_path("espeak"));
    let Some(espeak) = espeak else {
        eprintln!("skipping local Hex STT test: neither espeak nor espeak-ng is installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("speech.wav");
    let status = Command::new(&espeak)
        .args(["-s", "150", "click save", "-w"])
        .arg(&wav)
        .status()
        .expect("run espeak");
    assert!(status.success(), "espeak failed to generate speech.wav");
    assert!(wav.metadata().unwrap().len() > 1000);

    let text = HexStt
        .transcribe(&wav)
        .expect("hex transcribes the generated WAV");
    let lower = text.to_lowercase();
    assert!(lower.contains("click"), "transcript was {text:?}");
    assert!(lower.contains("save"), "transcript was {text:?}");
}
