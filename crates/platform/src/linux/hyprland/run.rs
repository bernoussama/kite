//! Approved desktop commands. Kite writes the Hyprland dispatches itself, so nothing a
//! model says reaches `hyprctl` as text, and every command reports what came of it.

use super::{Client, TIMEOUT, hyprctl, is_hypr_address};
use crate::tool;
use kite_core::desktop::{DesktopCommand, DesktopOp, WindowVerb, Workspace};
use kite_core::os::{PlatformError, Result, StopMonitor};
use kite_core::screen_graph::WindowIdentity;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);
/// How long an app may take to show a window.
const APP_WINDOW: Duration = Duration::from_secs(15);
/// The same for Omarchy's launchers, which may only add a tab to an open window.
const LAUNCHER_WINDOW: Duration = Duration::from_secs(6);
/// A splash screen is followed by the real window, so wait until no more turn up.
const WINDOWS_SETTLED: Duration = Duration::from_secs(1);
const COMMAND: Duration = Duration::from_secs(30);
const REPORT: usize = 2000;

/// What goes wrong is told to the model. Only a stop ends the run.
pub(super) fn run(op: DesktopOp, stop: &mut dyn StopMonitor) -> Result<String> {
    match perform(op, stop) {
        Ok(report) => Ok(report),
        Err(stopped @ PlatformError::Stopped(_)) => Err(stopped),
        Err(why) => Ok(format!("it failed: {why}")),
    }
}

fn perform(op: DesktopOp, stop: &mut dyn StopMonitor) -> Result<String> {
    let DesktopOp { command, window } = op;
    let focused = || {
        window
            .as_ref()
            .filter(|w| is_hypr_address(&w.address))
            .ok_or_else(|| PlatformError::Unavailable("no window is focused".into()))
    };
    match command {
        DesktopCommand::Open { app, new_workspace } => open(&app, new_workspace, stop),
        DesktopCommand::Workspace(to) => {
            dispatch(&focus_workspace(to))?;
            now_on()
        }
        DesktopCommand::MoveToWorkspace(to) => {
            dispatch(&move_window(focused()?, to))?;
            now_on()
        }
        DesktopCommand::Window(verb) => {
            let window = focused()?;
            dispatch(&window_call(window, verb))?;
            if verb != WindowVerb::Close {
                return Ok("done".into());
            }
            let gone = wait(Duration::from_secs(2), stop, || {
                let open = clients()?.iter().any(|c| c.address == window.address);
                Ok((!open).then_some(()))
            })?;
            Ok(match gone {
                Some(()) => "the window closed".into(),
                None => "the window is still open; it may be asking something".into(),
            })
        }
        DesktopCommand::Omarchy { program, args } => {
            let mut command = Command::new(&program);
            command.args(&args);
            // Window scripts act on whatever is focused, which the gate just checked.
            if program.starts_with("omarchy-launch-") {
                launch(command, LAUNCHER_WINDOW, stop)
            } else {
                capture(command, stop)
            }
        }
    }
}

fn workspace_name(to: Workspace) -> String {
    match to {
        Workspace::Number(n) => n.to_string(),
        Workspace::Next => "r+1".into(),
        Workspace::Previous => "r-1".into(),
        Workspace::Empty => "empty".into(),
    }
}

fn focus_workspace(to: Workspace) -> String {
    format!("hl.dsp.focus({{ workspace = \"{}\" }})", workspace_name(to))
}

fn move_window(window: &WindowIdentity, to: Workspace) -> String {
    format!(
        "hl.dsp.window.move({{ workspace = \"{}\", window = \"address:{}\" }})",
        workspace_name(to),
        window.address
    )
}

fn window_call(window: &WindowIdentity, verb: WindowVerb) -> String {
    let at = format!("window = \"address:{}\"", window.address);
    match verb {
        WindowVerb::Close => format!("hl.dsp.window.close({{ {at} }})"),
        WindowVerb::Fullscreen => {
            format!("hl.dsp.window.fullscreen({{ mode = \"fullscreen\", {at} }})")
        }
        WindowVerb::Float => format!("hl.dsp.window.float({{ action = \"toggle\", {at} }})"),
    }
}

fn dispatch(call: &str) -> Result<()> {
    let said = tool::run(
        Command::new("hyprctl").args(["dispatch", call]),
        &[],
        TIMEOUT,
    )?;
    let said = String::from_utf8_lossy(&said);
    if said.trim() == "ok" {
        Ok(())
    } else {
        Err(PlatformError::Unavailable(format!(
            "Hyprland said {:?}",
            said.trim()
        )))
    }
}

fn clients() -> Result<Vec<Client>> {
    let mut clients: Vec<Client> = hyprctl("clients")?;
    clients.retain(|c| c.mapped && !c.hidden);
    Ok(clients)
}

fn describe(c: &Client) -> String {
    format!(
        "id={} class={:?} title={:?} on workspace {}",
        c.address, c.class, c.title, c.workspace.id
    )
}

fn now_on() -> Result<String> {
    let active: super::Workspace = hyprctl("activeworkspace")?;
    let there: Vec<String> = clients()?
        .iter()
        .filter(|c| c.workspace.id == active.id)
        .map(|c| c.class.clone())
        .collect();
    let there = if there.is_empty() {
        "nothing".into()
    } else {
        there.join(", ")
    };
    Ok(format!("now on workspace {}, showing {there}", active.id))
}

/// Ask `check` until it has an answer, the time is up, or the user stops the run.
fn wait<T>(
    limit: Duration,
    stop: &mut dyn StopMonitor,
    mut check: impl FnMut() -> Result<Option<T>>,
) -> Result<Option<T>> {
    let end = Instant::now() + limit;
    loop {
        if let Some(channel) = stop.poll() {
            return Err(PlatformError::Stopped(channel));
        }
        let found = check()?;
        if found.is_some() || Instant::now() >= end {
            return Ok(found);
        }
        std::thread::sleep(POLL);
    }
}

fn start(command: &mut Command) -> Result<Child> {
    command.spawn().map_err(|e| {
        let name = command.get_program().to_string_lossy().into_owned();
        PlatformError::Unavailable(format!("cannot run {name}: {e}"))
    })
}

/// Start something that shows a window, and report the window.
fn launch(mut command: Command, limit: Duration, stop: &mut dyn StopMonitor) -> Result<String> {
    let before: HashSet<String> = clients()?.into_iter().map(|c| c.address).collect();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = start(&mut command)?;
    // Some launchers become the app, so this may run as long as it does.
    std::thread::spawn(move || child.wait());
    let mut latest: (usize, Instant) = (0, Instant::now());
    let new = || -> Result<Vec<Client>> {
        let mut all = clients()?;
        all.retain(|c| !before.contains(&c.address));
        Ok(all)
    };
    wait(limit, stop, || {
        let count = new()?.len();
        if count != latest.0 {
            latest = (count, Instant::now());
        }
        Ok((count > 0 && latest.1.elapsed() >= WINDOWS_SETTLED).then_some(()))
    })?;
    let windows: Vec<String> = new()?.iter().map(describe).collect();
    Ok(if windows.is_empty() {
        format!(
            "started, but no new window appeared within {}s. It may have used a window that was already open, or still be loading",
            limit.as_secs()
        )
    } else {
        format!("opened {}", windows.join("; "))
    })
}

/// Run to the end and return what was printed. The output goes to a file, so a service the
/// script leaves running cannot hold Kite up.
fn capture(mut command: Command, stop: &mut dyn StopMonitor) -> Result<String> {
    let mut output = scratch_file()?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?);
    let mut child = start(&mut command)?;
    let status = match wait(COMMAND, stop, || Ok(child.try_wait()?)) {
        Ok(Some(status)) => status,
        ended => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(match ended {
                Err(err) => err,
                Ok(_) => PlatformError::Timeout("the command".into()),
            });
        }
    };
    let mut bytes = Vec::new();
    output.rewind()?;
    output.take(64 * 1024).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let text: String = text.trim().chars().take(REPORT).collect();
    Ok(match (status.success(), text.is_empty()) {
        (true, true) => "done".into(),
        (true, false) => text,
        (false, _) => format!("it failed ({status}): {text}"),
    })
}

/// A file only this user can read, already removed from the directory.
fn scratch_file() -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let nanos = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = dir.join(format!("kite-run-{}-{nanos}", std::process::id()));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

/// An installed app, from its desktop entry.
#[derive(Clone, Debug, PartialEq)]
struct App {
    /// The entry's file name without `.desktop`.
    id: String,
    name: String,
}

fn open(wanted: &str, new_workspace: bool, stop: &mut dyn StopMonitor) -> Result<String> {
    let app = find_app(&installed(&data_dirs()), wanted).map_err(PlatformError::Unavailable)?;
    if new_workspace {
        dispatch(&focus_workspace(Workspace::Empty))?;
    }
    let entry = format!("{}.desktop", app.id);
    let command = if tool::find("uwsm-app").is_some() {
        let mut command = Command::new("uwsm-app");
        command.args(["--", &entry]);
        command
    } else {
        let mut command = Command::new("gtk-launch");
        command.arg(&entry);
        command
    };
    Ok(format!(
        "{}: {}",
        app.name,
        launch(command, APP_WINDOW, stop)?
    ))
}

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")));
    let shared = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(std::env::split_paths(&shared))
        .collect()
}

/// The apps a launcher would show. An earlier directory overrides a later one.
fn installed(dirs: &[PathBuf]) -> Vec<App> {
    let mut entries: BTreeMap<String, Option<String>> = BTreeMap::new();
    for dir in dirs {
        let Ok(files) = std::fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for path in files.flatten().map(|f| f.path()) {
            let Some(id) = entry_id(&path) else { continue };
            entries
                .entry(id)
                .or_insert_with(|| shown_name(&std::fs::read_to_string(&path).unwrap_or_default()));
        }
    }
    entries
        .into_iter()
        .filter_map(|(id, name)| Some(App { id, name: name? }))
        .collect()
}

fn entry_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    name.strip_suffix(".desktop").map(str::to_owned)
}

/// The name of a desktop entry that a launcher lists.
fn shown_name(entry: &str) -> Option<String> {
    let mut name = None;
    let mut lines = entry.lines().map(str::trim);
    lines.find(|l| *l == "[Desktop Entry]")?;
    for line in lines.take_while(|l| !l.starts_with('[')) {
        match line.split_once('=') {
            Some(("Name", value)) => name = Some(value.trim().to_owned()),
            Some(("NoDisplay" | "Hidden", value)) if value.trim() == "true" => return None,
            _ => {}
        }
    }
    name
}

/// By id or name; failing that, the only app with the words in either.
fn find_app(apps: &[App], wanted: &str) -> std::result::Result<App, String> {
    let wanted = wanted.to_lowercase();
    let exact = apps
        .iter()
        .find(|a| a.id.to_lowercase() == wanted || a.name.to_lowercase() == wanted);
    if let Some(app) = exact {
        return Ok(app.clone());
    }
    let close: Vec<&App> = apps
        .iter()
        .filter(|a| {
            a.id.to_lowercase().contains(&wanted) || a.name.to_lowercase().contains(&wanted)
        })
        .collect();
    match close.as_slice() {
        [app] => Ok((*app).clone()),
        [] => Err(format!("no installed app is called {wanted:?}")),
        several => {
            let names: Vec<&str> = several.iter().take(10).map(|a| a.name.as_str()).collect();
            Err(format!("{wanted:?} could be any of: {}", names.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_are_found_by_part_of_their_name_and_hidden_ones_are_not_listed() {
        assert_eq!(
            shown_name("[Desktop Entry]\nName=Secret\nNoDisplay=true"),
            None
        );
        let app = |id: &str, name: &str| App {
            id: id.into(),
            name: name.into(),
        };
        let apps = [
            app("org.gimp.GIMP", "GNU Image Manipulation Program"),
            app("foot", "Foot"),
            app("footclient", "Foot Client"),
        ];
        assert_eq!(find_app(&apps, "gimp").unwrap(), apps[0]);
        assert_eq!(find_app(&apps, "foot").unwrap(), apps[1]);
        assert!(find_app(&apps, "oo").unwrap_err().contains("Foot Client"));
    }

    #[test]
    fn output_is_read_without_waiting_for_what_the_script_leaves_behind() {
        struct Never;
        impl StopMonitor for Never {
            fn armed(&self) -> Vec<kite_core::os::StopChannel> {
                Vec::new()
            }
            fn poll(&mut self) -> Option<kite_core::os::StopChannel> {
                None
            }
        }
        let mut command = Command::new("sh");
        command.args(["-c", "echo Nord; sleep 20 &"]);
        let began = Instant::now();
        assert_eq!(capture(command, &mut Never).unwrap(), "Nord");
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
