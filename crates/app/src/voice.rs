//! Push-to-talk: record while asked to, then turn the recording into words.

use crate::stt_provider;
use kite_brain::audio::{DEFAULT_SPEECH_RMS, MicRecorder};
use kite_brain::config::SttConfig;
use kite_overlay::{OverlayController, UiMsg};
use std::error::Error;
use std::sync::mpsc::{Sender, channel};

pub enum Listen {
    Start(SttConfig),
    Stop,
}

/// The microphone stream cannot change threads, so one thread owns it. It opens only on
/// [`Listen::Start`].
pub fn start(ui: OverlayController) -> Sender<Listen> {
    let (commands, receiver) = channel();
    std::thread::spawn(move || {
        let mut recording = None;
        for command in receiver {
            let words = match command {
                Listen::Start(stt) => match record(&stt) {
                    Ok(recorder) => {
                        recording = Some((recorder, stt));
                        continue;
                    }
                    Err(e) => Err(e),
                },
                Listen::Stop => match recording.take() {
                    Some((recorder, stt)) => transcribe(recorder, &stt),
                    None => continue, // It never started, and that was reported.
                },
            };
            ui.dispatch(match words {
                Ok(words) => UiMsg::Transcript(words),
                Err(e) => UiMsg::VoiceFailed(e.to_string()),
            });
        }
    });
    commands
}

fn record(stt: &SttConfig) -> Result<MicRecorder, Box<dyn Error>> {
    if *stt == SttConfig::Disabled {
        return Err("Speech is off. Choose an engine in Settings".into());
    }
    let mut recorder = MicRecorder::new()?;
    recorder.start()?;
    Ok(recorder)
}

fn transcribe(mut recorder: MicRecorder, stt: &SttConfig) -> Result<String, Box<dyn Error>> {
    let recording = recorder.stop()?;
    drop(recorder);
    if recording.rms < DEFAULT_SPEECH_RMS {
        return Err("Heard nothing".into());
    }
    Ok(stt_provider(stt).transcribe(recording.path())?)
}
