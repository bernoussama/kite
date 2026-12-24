//! Windows seam. Compiles and reports what is missing; no backend yet.

use kite_core::os::{Platform, PlatformError, Result};
use std::path::PathBuf;

pub use crate::unsupported::arm_stop;

const OS: &str = "Windows";

pub fn detect_platform() -> Platform {
    crate::unsupported::platform(OS)
}

pub fn request_stop() -> Result<PathBuf> {
    Err(PlatformError::Unsupported {
        os: OS,
        feature: "the stop file",
    })
}
