//! Displays and windows from `hyprctl`, pixels from `grim`.

mod run;

use super::{atspi, wayland};
use crate::tool;
use kite_core::coords::{DisplayRect, GlobalPt, GlobalRect};
use kite_core::desktop::DesktopOp;
use kite_core::os::{PlatformError, Result, ScreenCapture, StopMonitor, WindowOp, WindowQuery};
use kite_core::safety::Permit;
use kite_core::screen_graph::{Frame, WindowIdentity};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::io::IsTerminal;
use std::process::Command;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
struct Monitor {
    name: String,
    /// Mode size in physical pixels, before rotation.
    width: f64,
    height: f64,
    /// Logical position; negative left of or above the origin.
    x: f64,
    y: f64,
    scale: f64,
    transform: u8,
    focused: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(rename = "mirrorOf", default)]
    mirror_of: String,
}

impl Monitor {
    fn display(self) -> DisplayRect {
        // Odd transforms are the quarter turns.
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        let logical = |px: f64| (px / self.scale).round();
        DisplayRect {
            name: self.name,
            rect: GlobalRect::new(self.x, self.y, logical(w), logical(h)),
            scale: self.scale,
            focused: self.focused,
        }
    }
}

#[derive(Deserialize)]
struct Client {
    address: String,
    pid: i64,
    at: [f64; 2],
    size: [f64; 2],
    title: String,
    class: String,
    mapped: bool,
    hidden: bool,
    #[serde(rename = "focusHistoryID")]
    focus_order: i64,
    #[serde(default)]
    floating: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    workspace: Workspace,
}

/// Hyprland numbers special workspaces, which open on top of the others, below zero.
#[derive(Clone, Copy, Default, Deserialize)]
struct Workspace {
    #[serde(default)]
    id: i64,
}

/// Which workspaces a monitor shows.
#[derive(Deserialize)]
struct Showing {
    #[serde(rename = "activeWorkspace", default)]
    active: Workspace,
    #[serde(rename = "specialWorkspace", default)]
    special: Workspace,
}

fn is_shown(c: &Client, monitors: &[Showing]) -> bool {
    let id = c.workspace.id;
    c.pinned
        || monitors
            .iter()
            .any(|m| id == m.active.id || (id != 0 && id == m.special.id))
}

fn is_hypr_address(addr: &str) -> bool {
    addr.strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefocusAction {
    AlreadyFocused,
    Refocus,
    Skip,
}

/// Only refocus a window that is still mapped, shown on an active workspace, in the same
/// place, owned by the same pid, and not tucked beneath a newer overlapping floating window.
fn can_refocus(window: &WindowIdentity, clients: &[Client], monitors: &[Showing]) -> RefocusAction {
    let Some(ours) = clients
        .iter()
        .find(|c| c.address == window.address && c.mapped && !c.hidden && is_shown(c, monitors))
    else {
        return RefocusAction::Skip;
    };
    let bounds = GlobalRect::new(ours.at[0], ours.at[1], ours.size[0], ours.size[1]);
    if ours.pid != i64::from(window.process.pid) || bounds != window.bounds {
        return RefocusAction::Skip;
    }
    if ours.focus_order == 0 {
        return RefocusAction::AlreadyFocused;
    }
    let overlap = |a: GlobalRect, b: GlobalRect| {
        a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
    };
    let covered_by_newer = clients.iter().any(|c| {
        c.address != ours.address
            && c.mapped
            && !c.hidden
            && is_shown(c, monitors)
            && c.focus_order < ours.focus_order
            && overlap(
                bounds,
                GlobalRect::new(c.at[0], c.at[1], c.size[0], c.size[1]),
            )
    });
    if covered_by_newer {
        return RefocusAction::Skip;
    }
    RefocusAction::Refocus
}

/// Whether a window other than `window` could be above it at a point. Of two floating
/// windows Hyprland does not say which is on top, so then the answer is yes.
fn covers(window: &WindowIdentity, clients: &[Client], monitors: &[Showing], at: GlobalPt) -> bool {
    let special = |c: &Client| c.workspace.id < 0;
    let ours = clients.iter().find(|c| c.address == window.address);
    let in_special = ours.is_some_and(special);
    clients
        .iter()
        .filter(|c| c.mapped && !c.hidden && c.address != window.address && is_shown(c, monitors))
        .filter(|c| c.floating || special(c))
        .filter(|c| c.pinned || special(c) || !in_special)
        .any(|c| GlobalRect::new(c.at[0], c.at[1], c.size[0], c.size[1]).contains(at))
}

impl Client {
    fn identity(self) -> Option<WindowIdentity> {
        Some(WindowIdentity {
            process: atspi::process(u32::try_from(self.pid).ok()?)?,
            address: self.address,
            title: self.title,
            class: self.class,
            bounds: GlobalRect::new(self.at[0], self.at[1], self.size[0], self.size[1]),
        })
    }
}

fn hyprctl<T: DeserializeOwned>(request: &str) -> Result<T> {
    let json = tool::run(Command::new("hyprctl").args(["-j", request]), &[], TIMEOUT)?;
    parse(request, &json)
}

fn parse<T: DeserializeOwned>(request: &str, json: &[u8]) -> Result<T> {
    serde_json::from_slice(json)
        .map_err(|e| PlatformError::Unavailable(format!("hyprctl {request}: {e}")))
}

fn parse_displays(json: &[u8]) -> Result<Vec<DisplayRect>> {
    let monitors: Vec<Monitor> = parse("monitors", json)?;
    let shown = |m: &Monitor| !m.disabled && matches!(m.mirror_of.as_str(), "" | "none");
    Ok(monitors
        .into_iter()
        .filter(shown)
        .map(Monitor::display)
        .collect())
}

/// Fails unless this process is inside a live Hyprland session.
pub(super) fn version() -> Result<String> {
    #[derive(Deserialize)]
    struct Version {
        version: String,
    }
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return Err(PlatformError::Unavailable("not a Hyprland session".into()));
    }
    Ok(format!(
        "Hyprland {}",
        hyprctl::<Version>("version")?.version
    ))
}

/// Capture for any compositor with a wlr or ext screencopy protocol. Only Hyprland
/// also tells us which window is focused.
pub struct WaylandCapture {
    pub(super) hyprctl: bool,
}

impl ScreenCapture for WaylandCapture {
    fn displays(&mut self) -> Result<Vec<DisplayRect>> {
        if self.hyprctl {
            let json = tool::run(
                Command::new("hyprctl").args(["-j", "monitors"]),
                &[],
                TIMEOUT,
            )?;
            parse_displays(&json)
        } else {
            wayland::probe().map(|(_, displays)| displays)
        }
    }

    fn capture(&mut self, display: &DisplayRect) -> Result<Frame> {
        // By output, not by region: a region is resampled to the largest scale in the
        // layout, an output is always its own pixels.
        let mut grim = Command::new("grim");
        grim.args(["-t", "ppm", "-o", &display.name, "-"]);
        let frame = parse_ppm(&tool::run(&mut grim, &[], TIMEOUT)?)
            .ok_or_else(|| PlatformError::Unavailable("grim returned an invalid image".into()))?;
        let matches =
            |px: u32, logical: f64| (f64::from(px) - logical * display.scale).abs() <= 2.0;
        if !matches(frame.width(), display.rect.w) || !matches(frame.height(), display.rect.h) {
            return Err(PlatformError::Unavailable(format!(
                "{} changed size during capture",
                display.name
            )));
        }
        Ok(frame)
    }

    fn window(&mut self, query: WindowQuery) -> Result<Option<WindowIdentity>> {
        if !self.hyprctl {
            return Ok(None);
        }
        // `clients` for both queries: `activewindow` is `{}` when nothing is focused.
        let clients: Vec<Client> = hyprctl("clients")?;
        let window = clients
            .into_iter()
            .filter(|c| c.mapped && !c.hidden)
            .filter(|c| match query {
                WindowQuery::Focused => c.focus_order == 0,
                WindowQuery::Of(process) => c.pid == i64::from(process.pid),
            })
            .min_by_key(|c| c.focus_order)
            .and_then(Client::identity);
        Ok(window.filter(|w| match query {
            WindowQuery::Focused => true,
            WindowQuery::Of(process) => w.process == process,
        }))
    }

    fn covered(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<bool> {
        if !self.hyprctl {
            return Err(PlatformError::Unavailable("not a Hyprland session".into()));
        }
        let clients: Vec<Client> = hyprctl("clients")?;
        Ok(covers(
            window,
            &clients,
            &hyprctl::<Vec<Showing>>("monitors")?,
            at,
        ))
    }

    fn focus(&mut self, window: &WindowIdentity) -> Result<()> {
        if !self.hyprctl || !is_hypr_address(&window.address) {
            return Ok(());
        }
        let clients: Vec<Client> = hyprctl("clients")?;
        let monitors: Vec<Showing> = hyprctl("monitors")?;
        if can_refocus(window, &clients, &monitors) != RefocusAction::Refocus {
            return Ok(());
        }
        if atspi::process(window.process.pid) != Some(window.process) {
            return Ok(());
        }
        focus_address(&window.address);
        Ok(())
    }

    fn runs_kite(&mut self, window: &WindowIdentity) -> bool {
        // Without a terminal, Kite was started by a launcher, whose windows are fair game.
        std::io::stdin().is_terminal()
            && started_by(std::process::id(), window.process.pid, |pid| {
                std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
            })
    }

    fn windows(&mut self) -> Result<Vec<WindowIdentity>> {
        if !self.hyprctl {
            return Ok(Vec::new());
        }
        let mut clients: Vec<Client> = hyprctl("clients")?;
        clients.retain(|c| c.mapped && !c.hidden && c.pid != i64::from(std::process::id()));
        clients.sort_by_key(|c| c.focus_order);
        Ok(clients.into_iter().filter_map(Client::identity).collect())
    }

    fn run(&mut self, permit: Permit<DesktopOp>, stop: &mut dyn StopMonitor) -> Result<String> {
        if !self.hyprctl {
            return Ok("it failed: not a Hyprland session".into());
        }
        run::run(permit.into_op(), stop)
    }

    fn switch_to(&mut self, permit: Permit<WindowOp>) -> Result<()> {
        let WindowOp(window) = permit.into_op();
        if !is_hypr_address(&window.address)
            || atspi::process(window.process.pid) != Some(window.process)
        {
            return Err(PlatformError::Unavailable("that window is gone".into()));
        }
        if focus_address(&window.address) {
            Ok(())
        } else {
            Err(PlatformError::Unavailable(format!(
                "Hyprland did not focus {}",
                window.class
            )))
        }
    }
}

/// Whether `ancestor` is `pid` or one of the processes that started it, going by each
/// one's `/proc/<pid>/stat`. A terminal that serves all its windows from one process counts
/// for each of them, as they cannot be told apart.
fn started_by(mut pid: u32, ancestor: u32, stat: impl Fn(u32) -> Option<String>) -> bool {
    // Process 1 started everything.
    while pid > 1 {
        if pid == ancestor {
            return true;
        }
        let parent = stat(pid).and_then(|stat| {
            // The name before the last `) ` may hold anything; then come state and parent.
            let (_, rest) = stat.rsplit_once(") ")?;
            rest.split(' ').nth(1)?.parse().ok()
        });
        let Some(parent) = parent else { return false };
        pid = parent;
    }
    false
}

/// Ask Hyprland to focus a window, and wait a moment to see that it did.
fn focus_address(address: &str) -> bool {
    let lua = format!(r#"hl.dsp.focus({{ window = "address:{address}" }})"#);
    let reply = tool::run(
        Command::new("hyprctl").args(["dispatch", &lua]),
        &[],
        TIMEOUT,
    );
    let lua_ok = reply.as_ref().is_ok_and(|out| {
        let text = String::from_utf8_lossy(out);
        let trimmed = text.trim();
        !trimmed.starts_with("error") && !trimmed.starts_with("Invalid")
    });
    if !lua_ok {
        let target = format!("address:{address}");
        let _ = tool::run(
            Command::new("hyprctl").args(["dispatch", "focuswindow", &target]),
            &[],
            TIMEOUT,
        );
    }
    for _ in 0..10 {
        if let Ok(clients) = hyprctl::<Vec<Client>>("clients")
            && clients
                .iter()
                .any(|c| c.address == address && c.focus_order == 0)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Binary PPM as `grim` writes it: `P6 <width> <height> 255`, then RGB.
fn parse_ppm(bytes: &[u8]) -> Option<Frame> {
    let mut at = 0;
    let mut field = || {
        let len = bytes[at..].iter().position(u8::is_ascii_whitespace)?;
        let text = std::str::from_utf8(&bytes[at..at + len]).ok()?;
        at += len + 1;
        Some(text)
    };
    if field()? != "P6" {
        return None;
    }
    let (width, height) = (field()?.parse().ok()?, field()?.parse().ok()?);
    if field()? != "255" {
        return None;
    }
    Frame::new(width, height, bytes[at..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitors_keep_negative_origins_and_become_logical() {
        let json = br#"[
          {"name":"DP-1","width":1920,"height":1080,"x":1920,"y":-210,"scale":1.0,"transform":0,
           "focused":true,"disabled":false,"mirrorOf":"none"},
          {"name":"DP-2","width":3840,"height":2160,"x":-1440,"y":-600,"scale":1.5,"transform":1,
           "focused":false,"disabled":false,"mirrorOf":"none"},
          {"name":"DP-3","width":1920,"height":1080,"x":0,"y":0,"scale":1.0,"transform":0,
           "focused":false,"disabled":false,"mirrorOf":"1"}]"#;
        let displays = parse_displays(json).unwrap();
        let rects: Vec<_> = displays.iter().map(|d| (d.name.as_str(), d.rect)).collect();
        assert_eq!(
            rects,
            [
                ("DP-1", GlobalRect::new(1920.0, -210.0, 1920.0, 1080.0)),
                ("DP-2", GlobalRect::new(-1440.0, -600.0, 1440.0, 2560.0)),
            ]
        );
    }

    #[test]
    fn a_terminal_that_started_kite_is_found_up_the_process_chain() {
        // 30 is Kite, started by the shell 20 in the terminal 10.
        let stat = |pid| match pid {
            30 => Some("30 (kite) S 20 30".to_owned()),
            20 => Some("20 (a ) b) S 10 20".to_owned()),
            10 => Some("10 (foot) S 1 10".to_owned()),
            _ => None,
        };
        assert!(started_by(30, 10, stat));
        assert!(!started_by(30, 11, stat));
        assert!(!started_by(30, 1, stat));
    }

    #[test]
    fn only_a_window_that_is_shown_above_covers_another() {
        let client = |address: &str, workspace: i64, more: &str| {
            format!(
                r#"{{"address":"{address}","pid":1,"at":[100,100],"size":[200,200],"title":"",
                "class":"","mapped":true,"hidden":false,"focusHistoryID":1,
                "workspace":{{"id":{workspace}}}{more}}}"#
            )
        };
        let monitors = br#"[{"activeWorkspace":{"id":1},"specialWorkspace":{"id":-99}},
          {"activeWorkspace":{"id":2},"specialWorkspace":{"id":0}}]"#;
        let monitors: Vec<Showing> = parse("monitors", monitors).unwrap();
        let covered = |ours: i64, other: String, x: f64| {
            let json = format!("[{},{other}]", client("0x1", ours, ""));
            let clients: Vec<Client> = parse("clients", json.as_bytes()).unwrap();
            let window = WindowIdentity {
                process: atspi::process(std::process::id()).unwrap(),
                address: "0x1".into(),
                title: String::new(),
                class: String::new(),
                bounds: GlobalRect::new(0.0, 0.0, 900.0, 900.0),
            };
            covers(&window, &clients, &monitors, GlobalPt { x, y: 150.0 })
        };
        let floating = r#","floating":true"#;
        assert!(covered(1, client("0x2", 1, floating), 150.0));
        assert!(covered(1, client("0x2", -99, ""), 150.0));
        assert!(!covered(1, client("0x2", 1, floating), 350.0));
        assert!(!covered(1, client("0x2", 1, ""), 150.0));
        assert!(!covered(1, client("0x2", 7, floating), 150.0));
        assert!(!covered(-99, client("0x2", 1, floating), 150.0));
    }

    #[test]
    fn ppm_must_match_its_header() {
        let frame = parse_ppm(b"P6\n2 1\n255\n\x0a\x20\x0dabc").unwrap();
        assert_eq!(
            (frame.width(), frame.height(), frame.rgb()),
            (2, 1, &b"\x0a\x20\x0dabc"[..])
        );
        assert!(parse_ppm(b"P6\n2 1\n255\nabc").is_none());
        assert!(parse_ppm(b"").is_none());
    }

    #[test]
    fn hypr_addresses_and_refocus_guards() {
        assert!(is_hypr_address("0x55ca0aad23c0"));
        assert!(!is_hypr_address("0x"));
        assert!(!is_hypr_address("0x123\"});os.execute()"));
        assert!(!is_hypr_address("55ca"));

        let me = atspi::process(std::process::id()).unwrap();
        // Hyprland 0.57.2 omits `id` from `specialWorkspace` when no special workspace is active.
        let monitors: Vec<Showing> = parse(
            "monitors",
            br#"[{"activeWorkspace":{"id":1},"specialWorkspace":{"address":"","type":"","name":""}}]"#,
        )
        .unwrap();
        assert_eq!(monitors[0].active.id, 1);
        assert_eq!(monitors[0].special.id, 0);
        let client = |addr: &str, ws: i64, order: i64, x: i64, floating: bool| {
            format!(
                r#"{{"address":"{addr}","pid":{},"at":[{x},100],"size":[200,200],"title":"",
                "class":"","mapped":true,"hidden":false,"focusHistoryID":{order},
                "floating":{floating},"workspace":{{"id":{ws}}}}}"#,
                me.pid
            )
        };
        let target = WindowIdentity {
            process: me,
            address: "0x1".into(),
            title: String::new(),
            class: String::new(),
            bounds: GlobalRect::new(100.0, 100.0, 200.0, 200.0),
        };
        let check = |json: String| {
            let clients: Vec<Client> = parse("clients", json.as_bytes()).unwrap();
            can_refocus(&target, &clients, &monitors)
        };
        // Sibling tiled window focused via follow_mouse -> refocus.
        assert_eq!(
            check(format!(
                "[{},{}]",
                client("0x1", 1, 1, 100, false),
                client("0x2", 1, 0, 310, false)
            )),
            RefocusAction::Refocus
        );
        // Already focused.
        assert_eq!(
            check(format!("[{}]", client("0x1", 1, 0, 100, false))),
            RefocusAction::AlreadyFocused
        );
        // Different workspace / closed / moved bounds -> skip.
        assert_eq!(
            check(format!("[{}]", client("0x1", 2, 1, 100, false))),
            RefocusAction::Skip
        );
        assert_eq!(check("[]".into()), RefocusAction::Skip);
        assert_eq!(
            check(format!("[{}]", client("0x1", 1, 1, 150, false))),
            RefocusAction::Skip
        );
        // Floating target overlapped by a newer focused window -> skip.
        assert_eq!(
            check(format!(
                "[{},{}]",
                client("0x1", 1, 1, 100, true),
                client("0x2", 1, 0, 150, true)
            )),
            RefocusAction::Skip
        );
        // Tiled target overlapped by a newer floating/popup window -> skip.
        assert_eq!(
            check(format!(
                "[{},{}]",
                client("0x1", 1, 1, 100, false),
                client("0x2", 1, 0, 150, true)
            )),
            RefocusAction::Skip
        );
    }
}
