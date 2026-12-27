//! The agent brain: provider streaming, Markdown memory, stroke compositing,
//! microphone capture, speech-to-text and the safety-gated action loop.

#![forbid(unsafe_code)]

pub mod audio;
pub mod compositor;
pub mod config;
pub mod memory;
pub mod opencode;
pub mod protocol;
pub mod provider;
pub mod runner;
pub mod trace;
pub mod utterance;
