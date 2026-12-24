//! Speech into words: a recording while asked to listen, or each utterance when hands-free.

use crate::stt_provider;
use kite_brain::audio::{DEFAULT_SPEECH_RMS, MicRecorder, Recording};
use kite_brain::config::{BrainConfig, Microphone, SttConfig};
use kite_brain::utterance::Utterances;
use kite_core::os::{Check, Status};
use kite_overlay::state::Speech;
use kite_overlay::{OverlayController, UiMsg};
use std::error::Error;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// How often hands-free listening looks at what the microphone heard.
const LOOK: Duration = Duration::from_millis(50);
/// A microphone that works always sends sound, silence included.
const DEAD_AFTER: Duration = Duration::from_secs(5);

pub enum Listen {
    Start(SttConfig, Option<Microphone>),
    Stop,
    /// Transcribe whatever is said, until [`Listen::Never`].
    Always(SttConfig, Option<Microphone>),
    Never,
}

enum State {
    Idle,
    Asked(Box<MicRecorder>, SttConfig),
    Always(Box<HandsFree>),
}

/// The microphone stream cannot change threads, so one thread owns it. It is open only while
/// asked to listen.
pub fn start(ui: OverlayController) -> Sender<Listen> {
    let (commands, receiver) = channel();
    std::thread::spawn(move || {
        let mut state = State::Idle;
        loop {
            let command = match &mut state {
                State::Always(listening) => match receiver.recv_timeout(LOOK) {
                    Err(RecvTimeoutError::Timeout) => {
                        if let Err(e) = listening.look(&ui) {
                            state = State::Idle;
                            ui.dispatch(UiMsg::VoiceFailed(e.to_string()));
                        }
                        continue;
                    }
                    other => other.ok(),
                },
                _ => receiver.recv().ok(),
            };
            let Some(command) = command else { return };
            let result = match command {
                Listen::Start(stt, microphone) => record(&stt, microphone.as_ref())
                    .map(|r| state = State::Asked(Box::new(r), stt)),
                Listen::Always(stt, microphone) => {
                    // Let go of the microphone first: some allow only one stream.
                    state = State::Idle;
                    record(&stt, microphone.as_ref())
                        .map(|r| state = State::Always(Box::new(HandsFree::new(r, stt))))
                }
                Listen::Never => {
                    state = State::Idle;
                    Ok(())
                }
                Listen::Stop => match std::mem::replace(&mut state, State::Idle) {
                    State::Asked(recorder, stt) => transcribe(*recorder, &stt)
                        .map(|speech| ui.dispatch(UiMsg::Transcript(speech))),
                    // It never started, and that was reported.
                    other => {
                        state = other;
                        Ok(())
                    }
                },
            };
            if let Err(e) = result {
                ui.dispatch(UiMsg::VoiceFailed(e.to_string()));
            }
        }
    });
    commands
}

struct HandsFree {
    recorder: MicRecorder,
    stt: SttConfig,
    utterances: Utterances,
    last_sound: Instant,
}

impl HandsFree {
    fn new(recorder: MicRecorder, stt: SttConfig) -> Self {
        Self {
            recorder,
            stt,
            utterances: Utterances::default(),
            last_sound: Instant::now(),
        }
    }

    /// Transcribe what was said since the last look. The microphone keeps recording meanwhile.
    fn look(&mut self, ui: &OverlayController) -> Result<(), Box<dyn Error>> {
        let sound = self.recorder.take()?;
        if !sound.is_empty() {
            self.last_sound = Instant::now();
        } else if self.last_sound.elapsed() > DEAD_AFTER {
            return Err(format!("{} stopped sending sound", self.recorder.name()).into());
        }
        for speech in self.utterances.push(&sound) {
            ui.dispatch(UiMsg::Spoke);
            let recording = Recording::new(&speech)?;
            let speech = timed(&recording, &self.stt);
            ui.dispatch(UiMsg::Heard(speech.map_err(|e| e.to_string())));
            // However long that took, the microphone was not asked.
            self.last_sound = Instant::now();
        }
        Ok(())
    }
}

fn record(stt: &SttConfig, microphone: Option<&Microphone>) -> Result<MicRecorder, Box<dyn Error>> {
    if *stt == SttConfig::Disabled {
        return Err("Speech is off. Choose an engine in Settings".into());
    }
    let mut recorder = MicRecorder::new(microphone)?;
    recorder.start()?;
    Ok(recorder)
}

fn transcribe(mut recorder: MicRecorder, stt: &SttConfig) -> Result<Speech, Box<dyn Error>> {
    let recording = recorder.stop()?;
    if recording.rms < DEFAULT_SPEECH_RMS {
        let name = recorder.name();
        return Err(format!("Heard nothing from {name}. Check whether it is muted").into());
    }
    drop(recorder);
    timed(&recording, stt)
}

fn timed(recording: &Recording, stt: &SttConfig) -> Result<Speech, Box<dyn Error>> {
    let started = Instant::now();
    let words = stt_provider(stt).transcribe(recording.path())?;
    let ms = started.elapsed().as_millis() as u64;
    Ok(Speech { words, ms })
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
