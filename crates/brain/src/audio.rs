//! Microphone capture to a private 16 kHz mono WAV and OpenAI-compatible
//! `/audio/transcriptions` speech-to-text.

use crate::config::{Microphone, SttConfig};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use kite_core::os::{PlatformError, Result as OsResult, SttProvider};
use std::fs::File;
use std::io::{BufWriter, Cursor, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
pub const DEFAULT_SPEECH_RMS: f32 = 0.01;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no microphone found")]
    NoInputDevice,
    #[error("{0} is not connected. Choose another microphone in Settings")]
    MissingMicrophone(String),
    #[error("cannot use {name}: {error}")]
    Unusable { name: String, error: cpal::Error },
    #[error("cannot list microphones: {0}")]
    List(cpal::Error),
    #[error("unsupported audio sample format: {0}")]
    UnsupportedFormat(String),
    #[error("audio stream error: {0}")]
    Stream(String),
    #[error("recording has not been started")]
    NotRecording,
    #[error("audio I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("audio buffer lock poisoned")]
    LockPoisoned,
    #[error("WAV encode failed: {0}")]
    Wav(#[from] hound::Error),
}

/// A finished recording backed by a private temp file that is deleted on drop.
pub struct Recording {
    file: tempfile::NamedTempFile,
    pub duration_ms: u64,
    pub rms: f32,
    pub samples: usize,
}

impl Recording {
    /// Save 16 kHz mono samples.
    pub fn new(samples: &[f32]) -> Result<Self, AudioError> {
        let file = tempfile::NamedTempFile::new()?;
        write_wav_samples(BufWriter::new(file.reopen()?), samples)?;
        Ok(Self {
            file,
            duration_ms: samples.len() as u64 * 1000 / u64::from(TARGET_SAMPLE_RATE),
            rms: rms(samples),
            samples: samples.len(),
        })
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }

    pub fn len_bytes(&self) -> u64 {
        self.file
            .as_file()
            .metadata()
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    pub fn into_named_file(self) -> tempfile::NamedTempFile {
        self.file
    }
}

/// Root-mean-square energy of mono samples.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Simple RMS energy VAD gate.
pub fn has_speech(samples: &[f32], rms_threshold: f32) -> bool {
    rms(samples) >= rms_threshold
}

/// Linear resampling of mono audio.
pub fn resample_mono(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == 0 || to_rate == 0 || samples.is_empty() {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to_rate) + u64::from(from_rate) / 2)
        / u64::from(from_rate);
    let out_len = out_len.max(1) as usize;
    let ratio = f64::from(from_rate) / f64::from(to_rate);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = samples.get(idx).copied().unwrap_or(0.0);
        let b = samples.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

fn wav_spec() -> hound::WavSpec {
    hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

fn sample_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

fn write_wav_samples<W: Write + std::io::Seek>(
    writer: W,
    samples: &[f32],
) -> Result<(), AudioError> {
    let mut wav = hound::WavWriter::new(writer, wav_spec())?;
    for &sample in samples {
        wav.write_sample(sample_to_i16(sample))?;
    }
    wav.finalize()?;
    Ok(())
}

/// Write mono samples as a 16-bit 16 kHz WAV file.
pub fn write_wav_16k(path: &Path, samples: &[f32]) -> Result<(), AudioError> {
    let file = File::create(path)?;
    write_wav_samples(BufWriter::new(file), samples)
}

/// Encode mono samples as 16-bit 16 kHz WAV bytes.
pub fn wav_bytes_16k(samples: &[f32]) -> Result<Vec<u8>, AudioError> {
    let mut cursor = Cursor::new(Vec::new());
    write_wav_samples(&mut cursor, samples)?;
    Ok(cursor.into_inner())
}

/// The microphones to choose from. It asks the sound server, so it can take a moment.
pub fn microphones() -> Result<Vec<Microphone>, AudioError> {
    let devices = cpal::default_host()
        .input_devices()
        .map_err(AudioError::List)?;
    Ok(devices
        .filter_map(|device| describe(&device))
        .filter(|microphone| is_microphone(&microphone.id))
        .collect())
}

fn describe(device: &cpal::Device) -> Option<Microphone> {
    Some(Microphone {
        id: device.id().ok()?.to_string(),
        name: device.description().ok()?.name().to_owned(),
    })
}

fn is_pulseaudio(id: &str) -> bool {
    id.starts_with("pulseaudio:")
}

/// Leaves out monitors, which record what the speakers play. Without a sound server, ALSA lists
/// each card many times over, next to plugins; this one entry per card converts formats.
fn is_microphone(id: &str) -> bool {
    match id.strip_prefix("alsa:") {
        Some(pcm) => pcm.starts_with("sysdefault:CARD="),
        None => !id.ends_with(".monitor"),
    }
}

/// Live microphone recorder. Input is downmixed to mono, resampled to 16 kHz and
/// written to a private temporary WAV on [`MicRecorder::stop`].
pub struct MicRecorder {
    name: String,
    device: cpal::Device,
    config: cpal::SupportedStreamConfig,
    stream: Option<cpal::Stream>,
    samples: Arc<Mutex<Vec<f32>>>,
}

fn push_samples<T>(data: &[T], channels: usize, out: &Arc<Mutex<Vec<f32>>>)
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = channels.max(1);
    if let Ok(mut buffer) = out.lock() {
        for frame in data.chunks(channels) {
            let sum: f32 = frame.iter().map(|sample| f32::from_sample(*sample)).sum();
            buffer.push(sum / frame.len() as f32);
        }
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    samples: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels() as usize;
    let mut stream_config: cpal::StreamConfig = (*config).into();
    // By default a PulseAudio server takes two seconds to start and hands over up to 0.7 s at a
    // time, so the last words would be missing.
    if device.id().is_ok_and(|id| is_pulseaudio(&id.to_string())) {
        stream_config.buffer_size = cpal::BufferSize::Fixed(config.sample_rate() / 50);
    }
    let err_fn = |err| eprintln!("kite audio: input stream error: {err}");
    device
        .build_input_stream(
            stream_config,
            move |data: &[T], _: &_| push_samples(data, channels, &samples),
            err_fn,
            None,
        )
        .map_err(|err| AudioError::Stream(err.to_string()))
}

impl MicRecorder {
    /// Without a `choice`, the desktop's default input at this moment. Nothing is recorded yet.
    pub fn new(choice: Option<&Microphone>) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = match choice {
            Some(choice) => choice
                .id
                .parse()
                .ok()
                .and_then(|id| host.device_by_id(&id))
                .ok_or_else(|| AudioError::MissingMicrophone(choice.label().to_owned()))?,
            None => host
                .default_input_device()
                .ok_or(AudioError::NoInputDevice)?,
        };
        let found = describe(&device).ok_or(AudioError::NoInputDevice)?;
        // With no microphone at all, the server's default can be a monitor of the speakers.
        if choice.is_none() && found.id.ends_with(".monitor") {
            return Err(AudioError::NoInputDevice);
        }
        let name = found.name;
        // The real test. `supports_input()` is false for ALSA's default device even when it works.
        let config = match device.default_input_config() {
            Ok(config) => config,
            Err(error) => return Err(AudioError::Unusable { name, error }),
        };
        Ok(Self {
            name,
            device,
            config,
            stream: None,
            samples: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn sample_rate(&self) -> u32 {
        self.config.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.config.channels()
    }

    pub fn is_recording(&self) -> bool {
        self.stream.is_some()
    }

    pub fn start(&mut self) -> Result<(), AudioError> {
        if self.stream.is_some() {
            return Ok(());
        }
        self.samples
            .lock()
            .map_err(|_| AudioError::LockPoisoned)?
            .clear();
        let samples = self.samples.clone();
        let stream = match self.config.sample_format() {
            SampleFormat::F32 => build_stream::<f32>(&self.device, &self.config, samples)?,
            SampleFormat::I16 => build_stream::<i16>(&self.device, &self.config, samples)?,
            SampleFormat::U16 => build_stream::<u16>(&self.device, &self.config, samples)?,
            SampleFormat::I24 => build_stream::<cpal::I24>(&self.device, &self.config, samples)?,
            SampleFormat::I32 => build_stream::<i32>(&self.device, &self.config, samples)?,
            SampleFormat::I8 => build_stream::<i8>(&self.device, &self.config, samples)?,
            SampleFormat::U8 => build_stream::<u8>(&self.device, &self.config, samples)?,
            other => {
                return Err(AudioError::UnsupportedFormat(other.to_string()));
            }
        };
        stream
            .play()
            .map_err(|err| AudioError::Stream(err.to_string()))?;
        self.stream = Some(stream);
        Ok(())
    }

    pub fn stop(&mut self) -> Result<Recording, AudioError> {
        let stream = self.stream.take().ok_or(AudioError::NotRecording)?;
        let _ = stream.pause();
        drop(stream);
        let raw = {
            let mut guard = self.samples.lock().map_err(|_| AudioError::LockPoisoned)?;
            std::mem::take(&mut *guard)
        };
        let resampled = resample_mono(&raw, self.config.sample_rate(), TARGET_SAMPLE_RATE);
        Recording::new(&resampled)
    }

    /// The 16 kHz samples that arrived since the last call. Recording goes on.
    pub fn take(&mut self) -> Result<Vec<f32>, AudioError> {
        let rate = self.config.sample_rate();
        // Whole hundredths of a second, which every usual rate converts to without a remainder.
        let step = (rate as usize / 100).max(1);
        let mut samples = self.samples.lock().map_err(|_| AudioError::LockPoisoned)?;
        let whole = samples.len() / step * step;
        let raw: Vec<f32> = samples.drain(..whole).collect();
        drop(samples);
        Ok(resample_mono(&raw, rate, TARGET_SAMPLE_RATE))
    }

    pub fn record_for(&mut self, duration: Duration) -> Result<Recording, AudioError> {
        self.start()?;
        std::thread::sleep(duration);
        self.stop()
    }
}

/// OpenAI-compatible `/v1/audio/transcriptions` STT client.
pub struct OpenAiCompatStt {
    base_url: String,
    api_key_env: String,
    model: String,
    client: reqwest::blocking::Client,
}

impl OpenAiCompatStt {
    pub fn new(
        base_url: impl Into<String>,
        api_key_env: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self {
            base_url: base_url.into(),
            api_key_env: api_key_env.into(),
            model: model.into(),
            client,
        }
    }

    pub fn from_config(config: &SttConfig) -> Option<Self> {
        match config {
            SttConfig::OpenAiCompat {
                base_url,
                api_key_env,
                model,
            } => Some(Self::new(
                base_url.clone(),
                api_key_env.clone(),
                model.clone(),
            )),
            SttConfig::HexCli | SttConfig::Disabled => None,
        }
    }

    pub fn endpoint(&self) -> String {
        transcriptions_endpoint(&self.base_url)
    }

    fn api_key(&self) -> Result<Option<String>, PlatformError> {
        let name = self.api_key_env.trim();
        if name.is_empty() {
            return Ok(None);
        }
        match std::env::var(name) {
            Ok(value) if !value.is_empty() => Ok(Some(value)),
            _ => Err(PlatformError::Unavailable(format!(
                "missing STT API key environment variable {name}"
            ))),
        }
    }
}

pub fn transcriptions_endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/audio/transcriptions") {
        base.to_owned()
    } else if base.ends_with("/v1") {
        format!("{base}/audio/transcriptions")
    } else {
        format!("{base}/v1/audio/transcriptions")
    }
}

impl SttProvider for OpenAiCompatStt {
    fn transcribe(&self, audio: &Path) -> OsResult<String> {
        let bytes = std::fs::read(audio)?;
        let part = reqwest::blocking::multipart::Part::bytes(bytes)
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|err| PlatformError::Unavailable(format!("STT request: {err}")))?;
        let form = reqwest::blocking::multipart::Form::new()
            .part("file", part)
            .text("model", self.model.clone());
        let mut builder = self.client.post(self.endpoint()).multipart(form);
        if let Some(key) = self.api_key()? {
            builder = builder.bearer_auth(key);
        }
        let response = builder
            .send()
            .map_err(|err| PlatformError::Unavailable(format!("STT request failed: {err}")))?;
        let status = response.status();
        let body = response
            .bytes()
            .map_err(|err| PlatformError::Unavailable(format!("STT response failed: {err}")))?;
        if !status.is_success() {
            let detail: String = String::from_utf8_lossy(&body).chars().take(300).collect();
            return Err(PlatformError::Unavailable(format!(
                "STT returned HTTP {}: {detail}",
                status.as_u16()
            )));
        }
        let value: serde_json::Value = serde_json::from_slice(&body).map_err(|err| {
            PlatformError::Unavailable(format!("STT response is not JSON: {err}"))
        })?;
        if let Some(text) = value.get("text").and_then(serde_json::Value::as_str) {
            return Ok(text.trim().to_owned());
        }
        if let Some(error) = value.get("error") {
            return Err(PlatformError::Unavailable(format!(
                "STT returned an error: {error}"
            )));
        }
        Err(PlatformError::Unavailable(
            "STT response has no text field".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_vad_separates_silence_from_signal() {
        let silence = vec![0.0f32; 1600];
        assert_eq!(rms(&silence), 0.0);
        assert!(!has_speech(&silence, DEFAULT_SPEECH_RMS));
        let tone: Vec<f32> = (0..1600).map(|i| (i as f32 * 0.1).sin() * 0.5).collect();
        assert!(rms(&tone) > 0.3);
        assert!(has_speech(&tone, DEFAULT_SPEECH_RMS));
    }

    #[test]
    fn resample_preserves_constant_signal_and_duration() {
        let samples = vec![0.25f32; 48_000];
        let out = resample_mono(&samples, 48_000, 16_000);
        assert_eq!(out.len(), 16_000);
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
        assert_eq!(resample_mono(&[1.0, 2.0], 16_000, 16_000), vec![1.0, 2.0]);
        assert!(resample_mono(&[], 48_000, 16_000).is_empty());
    }

    #[test]
    fn the_picker_offers_microphones_only() {
        for id in ["pulseaudio:alsa_input.usb-X.mono", "alsa:sysdefault:CARD=X"] {
            assert!(is_microphone(id), "{id}");
        }
        for id in [
            "pulseaudio:alsa_output.hdmi.monitor",
            "alsa:null",
            "alsa:hw:CARD=X,DEV=0",
        ] {
            assert!(!is_microphone(id), "{id}");
        }
    }

    #[test]
    fn a_missing_microphone_is_named_and_never_replaced() {
        let gone = Microphone {
            id: "pulseaudio:kite-test-not-there".into(),
            name: "Desk mic".into(),
        };
        let error = MicRecorder::new(Some(&gone)).err().unwrap().to_string();
        assert!(error.starts_with("Desk mic is not connected"), "{error}");
    }

    #[test]
    fn wav_bytes_are_valid_16k_mono_pcm() {
        let samples: Vec<f32> = (0..1000).map(|i| (i as f32 / 1000.0).sin() * 0.5).collect();
        let bytes = wav_bytes_16k(&samples).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let mut reader = hound::WavReader::new(Cursor::new(bytes)).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(reader.samples::<i16>().count(), samples.len());
    }

    #[test]
    fn stt_endpoint_accepts_root_v1_or_full_path() {
        assert_eq!(
            transcriptions_endpoint("http://localhost:8000"),
            "http://localhost:8000/v1/audio/transcriptions"
        );
        assert_eq!(
            transcriptions_endpoint("http://localhost:8000/v1/"),
            "http://localhost:8000/v1/audio/transcriptions"
        );
        assert_eq!(
            transcriptions_endpoint("https://api.openai.com/v1/audio/transcriptions"),
            "https://api.openai.com/v1/audio/transcriptions"
        );
    }
}
