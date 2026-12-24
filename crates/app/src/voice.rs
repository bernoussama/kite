//! Push-to-talk: record while asked to, then turn the recording into words.

use crate::stt_provider;
use kite_brain::audio::{DEFAULT_SPEECH_RMS, MicRecorder};
use kite_brain::config::{BrainConfig, Microphone, SttConfig};
use kite_core::os::{Check, Status};
use kite_overlay::{OverlayController, UiMsg};
use std::error::Error;
use std::sync::mpsc::{Sender, channel};

pub enum Listen {
    Start(SttConfig, Option<Microphone>),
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
                Listen::Start(stt, microphone) => match record(&stt, microphone.as_ref()) {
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

fn record(stt: &SttConfig, microphone: Option<&Microphone>) -> Result<MicRecorder, Box<dyn Error>> {
    if *stt == SttConfig::Disabled {
        return Err("Speech is off. Choose an engine in Settings".into());
    }
    let mut recorder = MicRecorder::new(microphone)?;
    recorder.start()?;
    Ok(recorder)
}

fn transcribe(mut recorder: MicRecorder, stt: &SttConfig) -> Result<String, Box<dyn Error>> {
    let recording = recorder.stop()?;
    if recording.rms < DEFAULT_SPEECH_RMS {
        let name = recorder.name();
        return Err(format!("Heard nothing from {name}. Check whether it is muted").into());
    }
    drop(recorder);
    Ok(stt_provider(stt).transcribe(recording.path())?)
}

/// The microphone speech would use, without recording from it.
pub fn check(config: Result<BrainConfig, impl Error>) -> Check {
    let found = config.map_err(|e| e.to_string()).and_then(|config| {
        let recorder = MicRecorder::new(config.microphone.as_ref()).map_err(|e| e.to_string())?;
        Ok(match config.microphone {
            Some(_) => recorder.name().to_owned(),
            None => format!("{} (system default)", recorder.name()),
        })
    });
    let (status, detail) = match found {
        Ok(name) => (Status::Ok, name),
        Err(why) => (Status::Missing, why),
    };
    Check {
        name: "microphone".into(),
        status,
        detail,
    }
}
