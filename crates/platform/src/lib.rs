//! Operating-system backends behind the `kite-core` traits.

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

pub mod hotkeys;
pub mod stt;
mod tool;
mod unsupported;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(target_os = "windows")]
use windows as os;

pub use os::{arm_stop, detect_platform, request_stop};

/// Which physical input counts as the user taking over from Kite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverPolicy {
    /// Any key or button press, or pointer motion.
    AnyInput,
    /// Two presses of Escape within half a second.
    DoubleEscape,
}
