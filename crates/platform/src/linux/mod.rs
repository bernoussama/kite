//! Linux backends: native on Hyprland and wlroots, portal detection elsewhere.

pub mod atspi;
pub mod hotkeys;
pub mod hyprland;
mod keyboard;
pub mod portal;
mod private;
pub mod stop;
mod wayland;

use crate::TakeoverPolicy;
use crate::unsupported::Unsupported;
use crate::{stt, tool};
use kite_core::os::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub use atspi::SharedControls;
pub use stop::{arm_stop, request_stop};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    /// `hyprctl` for windows, wlr protocols for capture and input.
    Hyprland,
    /// Capture and input work, but there is no window identity, so Drive is refused.
    Wlroots,
    /// ScreenCast and RemoteDesktop portals exist; sessions are not implemented yet.
    Portal,
    None,
}

fn choose_backend(hyprland: bool, globals: &BTreeMap<String, u32>, portals: bool) -> Backend {
    let has = |name: &str| globals.contains_key(name);
    let capture = has("zwlr_screencopy_manager_v1") || has("ext_image_copy_capture_manager_v1");
    let native = capture && has("zwlr_virtual_pointer_manager_v1");
    match (native, hyprland, portals) {
        (true, true, _) => Backend::Hyprland,
        (true, false, _) => Backend::Wlroots,
        (false, _, true) => Backend::Portal,
        (false, _, false) => Backend::None,
    }
}

/// `~/.config/kite`, honouring `XDG_CONFIG_HOME`.
fn config_dir() -> Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".config")))
        .map(|p| p.join("kite"))
        .ok_or_else(|| PlatformError::Unavailable("no home directory".into()))
}

/// Probe this session and assemble the best backend for it. Injects nothing.
pub fn detect_platform() -> Platform {
    let wayland = wayland::probe();
    let (globals, outputs) = wayland
        .as_ref()
        .map_or_else(|_| Default::default(), Clone::clone);
    let version = hyprland::version();
    let portals = portal::probe();
    let backend = choose_backend(version.is_ok(), &globals, portals.is_ok());

    let mut capture = hyprland::WaylandCapture {
        hyprctl: backend == Backend::Hyprland,
    };
    let displays = match backend {
        Backend::Hyprland => capture.displays().unwrap_or(outputs),
        _ => outputs,
    };
    let accessibility = atspi::AtSpi::default();
    let stop = stop::LinuxStop::arm(TakeoverPolicy::AnyInput);

    let check = |name: &str, status, detail: String| Check {
        name: name.into(),
        status,
        detail,
    };
    let from = |name: &str, bad: Status, result: Result<String, String>| match result {
        Ok(detail) => check(name, Status::Ok, detail),
        Err(why) => check(name, bad, why),
    };
    let on_path = |name: &str, bad: Status, why: &str| {
        let found = tool::find(name).map(|p| p.display().to_string());
        from(
            name,
            bad,
            found.ok_or_else(|| format!("not on PATH; {why}")),
        )
    };
    let mut checks = vec![
        from(
            "wayland",
            Status::Missing,
            wayland
                .as_ref()
                .map(|(g, _)| format!("{} globals", g.len()))
                .map_err(ToString::to_string),
        ),
        from(
            "accessibility bus",
            Status::Missing,
            atspi::probe().map_err(|e| e.to_string()),
        ),
        on_path("grim", Status::Missing, "needed for screen capture"),
        on_path("wtype", Status::Degraded, "needed to type non-ASCII text"),
        on_path(
            "ydotool",
            Status::Degraded,
            "optional, never used automatically",
        ),
        stt::check(),
        from(
            "portals",
            Status::Degraded,
            portals.map_err(|e| e.to_string()),
        ),
    ];
    let armed = stop.armed();
    for channel in [
        StopChannel::StopFile,
        StopChannel::Signal,
        StopChannel::PhysicalInput,
    ] {
        let result = if armed.contains(&channel) {
            Ok(stop.describe(channel))
        } else {
            Err("cannot be armed".into())
        };
        checks.push(from(&format!("stop: {channel}"), Status::Degraded, result));
    }

    let capabilities = PlatformCapabilities {
        os: "linux".into(),
        backend: format!("{backend:?}").to_lowercase(),
        compositor: version.unwrap_or_else(|_| {
            std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into())
        }),
        displays,
        protocols: wayland::PROTOCOLS
            .iter()
            .map(|p| ((*p).to_owned(), globals.get(*p).copied()))
            .collect(),
        checks,
    };
    let (capture, input): (Box<dyn ScreenCapture>, Box<dyn InputInjector>) = match backend {
        Backend::Hyprland | Backend::Wlroots => {
            (Box::new(capture), Box::new(wayland::WaylandInput))
        }
        Backend::Portal => {
            let os = "Linux portal sessions";
            (Box::new(Unsupported(os)), Box::new(Unsupported(os)))
        }
        Backend::None => {
            let os = "this Linux session";
            (Box::new(Unsupported(os)), Box::new(Unsupported(os)))
        }
    };
    Platform {
        capture,
        accessibility: Box::new(accessibility),
        input,
        stop: Box::new(stop),
        stt: Box::new(stt::HexStt),
        capabilities,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_selection() {
        let globals = |names: &[&str]| names.iter().map(|n| ((*n).to_owned(), 1)).collect();
        let wlr = globals(&[
            "zwlr_screencopy_manager_v1",
            "zwlr_virtual_pointer_manager_v1",
        ]);
        let gnome = globals(&["wl_compositor", "xdg_wm_base"]);
        assert_eq!(choose_backend(true, &wlr, true), Backend::Hyprland);
        assert_eq!(choose_backend(false, &wlr, true), Backend::Wlroots);
        assert_eq!(choose_backend(false, &gnome, true), Backend::Portal);
        assert_eq!(choose_backend(false, &gnome, false), Backend::None);
    }
}
