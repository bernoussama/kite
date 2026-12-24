//! Cuts a live microphone into utterances, so only speech is ever transcribed.

use crate::audio::TARGET_SAMPLE_RATE;
use earshot::Detector;

/// What the detector takes at a time: 16 ms.
const FRAME: usize = 256;
const VOICE: f32 = 0.5;
/// Voice this long is speech and not a cough or a key.
const STARTS_AFTER: usize = frames(130);
/// A shorter pause belongs to the sentence.
const ENDS_AFTER: usize = frames(1000);
/// Kept from before the speech was noticed, so its first sound is not cut off.
const LEAD_IN: usize = frames(400) * FRAME;
/// Something that never pauses, such as a radio, is handed over in pieces.
const LONGEST: usize = 60 * TARGET_SAMPLE_RATE as usize;

const fn frames(ms: usize) -> usize {
    ms * TARGET_SAMPLE_RATE as usize / 1000 / FRAME
}

#[derive(Default)]
pub struct Utterances {
    detector: Detector,
    /// Samples that do not fill a frame yet.
    rest: Vec<f32>,
    /// The utterance so far, or the last moments of silence.
    audio: Vec<f32>,
    speaking: bool,
    /// Frames in a row that contradict `speaking`.
    turning: usize,
}

impl Utterances {
    /// Add 16 kHz mono samples. Returns the utterances that ended in them.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        self.rest.extend_from_slice(samples);
        let whole = self.rest.len() / FRAME * FRAME;
        let ready: Vec<f32> = self.rest.drain(..whole).collect();
        ready
            .as_chunks::<FRAME>()
            .0
            .iter()
            .filter_map(|frame| {
                let voice = self.detector.predict_f32(frame) >= VOICE;
                self.frame(frame, voice)
            })
            .collect()
    }

    fn frame(&mut self, frame: &[f32], voice: bool) -> Option<Vec<f32>> {
        self.audio.extend_from_slice(frame);
        self.turning = if voice == self.speaking {
            0
        } else {
            self.turning + 1
        };
        if !self.speaking {
            self.speaking = self.turning >= STARTS_AFTER;
            if self.speaking {
                self.turning = 0;
            } else {
                let old = self.audio.len().saturating_sub(LEAD_IN);
                self.audio.drain(..old);
            }
            return None;
        }
        if self.turning < ENDS_AFTER && self.audio.len() < LONGEST {
            return None;
        }
        self.speaking = false;
        self.turning = 0;
        Some(std::mem::take(&mut self.audio))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lengths in frames of the utterances in alternating silence and voice.
    fn cut(spans: &[usize]) -> Vec<usize> {
        let mut utterances = Utterances::default();
        let mut found = Vec::new();
        for (i, span) in spans.iter().enumerate() {
            for _ in 0..*span {
                found.extend(utterances.frame(&[0.0; FRAME], i % 2 == 1));
            }
        }
        found.iter().map(|u| u.len() / FRAME).collect()
    }

    #[test]
    fn an_utterance_keeps_its_start_and_pauses_and_ends_with_silence() {
        let (blip, pause) = (STARTS_AFTER - 1, ENDS_AFTER - 1);
        assert!(cut(&[500, blip, 500, blip, 500]).is_empty());
        let one = cut(&[500, 100, pause, 50, 500]);
        assert_eq!(one.len(), 1);
        let spoken = 100 + pause + 50;
        assert!(one[0] > spoken + ENDS_AFTER, "the lead-in is there");
        assert_eq!(cut(&[500, 100, ENDS_AFTER, 100, 500]).len(), 2);
        assert_eq!(cut(&[0, 2 * LONGEST / FRAME]).len(), 2);
    }

    #[test]
    fn silence_is_not_speech_and_is_not_kept() {
        let mut utterances = Utterances::default();
        assert!(utterances.push(&vec![0.0; 100_000]).is_empty());
        assert!(utterances.audio.len() <= LEAD_IN);
    }
}
