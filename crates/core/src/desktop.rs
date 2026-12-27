//! The desktop commands a model may ask for, and which of them wait for a yes.
//!
//! What is not listed here does not run and is not asked about. Commands are argument
//! lists matched word for word, never shell text. Left out on purpose: anything that runs
//! what it is given (`hyprctl`, `launch-tui`, `launch-or-focus`, `restart-app`), and
//! installing or removing software.

use crate::screen_graph::WindowIdentity;

/// One allowed command form. Its words are literals, `a|b` choices or `<kind>` values.
/// A trailing `?` makes a word optional.
struct Rule {
    form: &'static str,
    /// Why it waits for a yes, if it does.
    ask: Option<&'static str>,
}

const fn free(form: &'static str) -> Rule {
    Rule { form, ask: None }
}

const fn ask(form: &'static str, why: &'static str) -> Rule {
    Rule {
        form,
        ask: Some(why),
    }
}

const RECORDS: &str = "This records your screen";
const POWER: &str = "This ends your session";
const NETWORK: &str = "This drops your connections for a moment";
const DISPLAY: &str = "This can leave the screen hard to read";

const RULES: &[Rule] = &[
    free("open <app> new-workspace?"),
    free("workspace <workspace>"),
    free("move-to-workspace <workspace>"),
    free("window fullscreen|float"),
    ask(
        "window close",
        "This closes the window, and unsaved work with it",
    ),
    free("omarchy-launch-terminal"),
    free("omarchy-launch-files"),
    free("omarchy-launch-browser <url>?"),
    free("omarchy-launch-webapp <url>"),
    free("omarchy-audio-output-volume raise|lower|mute-toggle|<change>"),
    free("omarchy-audio-output-switch"),
    free("omarchy-audio-input-mute"),
    free("omarchy-audio-source-switch next|previous?"),
    free("omarchy-brightness-display <percent>"),
    free("omarchy-brightness-keyboard up|down|cycle"),
    free("omarchy-theme-list"),
    free("omarchy-theme-current"),
    free("omarchy-theme-set <name>"),
    free("omarchy-theme-bg-next"),
    free("omarchy-font-list"),
    free("omarchy-font-current"),
    free("omarchy-font-set <name>"),
    free("omarchy-toggle-nightlight"),
    free("omarchy-toggle-notification-silencing"),
    free("omarchy-toggle-screensaver"),
    free("omarchy-toggle-idle stay-awake|allow-idle?"),
    free("omarchy-toggle-bar on|off?"),
    free("omarchy-toggle-animations on|off?"),
    free("omarchy-toggle-fullscreen-desktop on|off?"),
    free("omarchy-powerprofiles-list"),
    free("omarchy-powerprofiles-set ac|battery|autodetect power-saver|balanced|performance"),
    free("omarchy-hyprland-window-pop"),
    free("omarchy-hyprland-window-tile"),
    free("omarchy-hyprland-window-gaps-toggle"),
    free("omarchy-hyprland-window-transparency-toggle"),
    free("omarchy-hyprland-window-tiled-fullscreen-toggle"),
    free("omarchy-hyprland-window-single-square-aspect-toggle"),
    free("omarchy-hyprland-workspace-layout-toggle"),
    free("omarchy-capture-screenshot fullscreen copy|save"),
    free("omarchy-capture-screenrecording --stop-recording"),
    free("omarchy-system-lock"),
    free("omarchy-restart-shell"),
    ask(
        "omarchy-capture-screenrecording --fullscreen --with-desktop-audio? --with-microphone-audio?",
        RECORDS,
    ),
    ask("omarchy-system logout|reboot|shutdown", POWER),
    ask("omarchy-restart-wifi", NETWORK),
    ask("omarchy-restart-bluetooth", NETWORK),
    ask("omarchy-hyprland-monitor-scaling up|down", DISPLAY),
    ask(
        "omarchy-toggle-touchpad",
        "This turns the touchpad on or off",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workspace {
    Number(u8),
    Next,
    Previous,
    /// The first workspace with no windows.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowVerb {
    Close,
    Fullscreen,
    Float,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopCommand {
    /// Start an installed app, named as the launcher names it.
    Open {
        app: String,
        new_workspace: bool,
    },
    Workspace(Workspace),
    /// Take the focused window to a workspace and follow it.
    MoveToWorkspace(Workspace),
    Window(WindowVerb),
    /// An Omarchy program and its arguments.
    Omarchy {
        program: String,
        args: Vec<String>,
    },
}

impl DesktopCommand {
    /// Whether it changes whichever window is focused, so that must still be the one the
    /// model saw.
    pub fn on_focused_window(&self) -> bool {
        match self {
            Self::MoveToWorkspace(_) | Self::Window(_) => true,
            Self::Omarchy { program, .. } => program.starts_with("omarchy-hyprland-window-"),
            Self::Open { .. } | Self::Workspace(_) => false,
        }
    }
}

/// An approved desktop command, with the window it acts on if it acts on one.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopOp {
    pub command: DesktopCommand,
    pub window: Option<WindowIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub command: DesktopCommand,
    /// Why it waits for a yes, if it does.
    pub ask: Option<&'static str>,
}

/// Match an argument list against the list of allowed commands.
pub fn parse(argv: &[String]) -> Option<Parsed> {
    let rule = RULES.iter().find(|rule| matches(rule.form, argv))?;
    let word = |i: usize| argv.get(i).map(String::as_str);
    let command = match word(0)? {
        "open" => DesktopCommand::Open {
            app: word(1)?.to_owned(),
            new_workspace: word(2).is_some(),
        },
        "workspace" => DesktopCommand::Workspace(workspace(word(1)?)?),
        "move-to-workspace" => DesktopCommand::MoveToWorkspace(workspace(word(1)?)?),
        "window" => DesktopCommand::Window(match word(1)? {
            "close" => WindowVerb::Close,
            "fullscreen" => WindowVerb::Fullscreen,
            "float" => WindowVerb::Float,
            _ => return None,
        }),
        program => DesktopCommand::Omarchy {
            program: program.to_owned(),
            args: argv[1..].to_vec(),
        },
    };
    Some(Parsed {
        command,
        ask: rule.ask,
    })
}

/// The list as the model is told it.
pub fn catalog() -> String {
    let lines = |asks: bool| {
        let forms = RULES.iter().filter(|r| r.ask.is_some() == asks);
        forms.map(|r| r.form).collect::<Vec<_>>().join("\n")
    };
    format!(
        "Run without asking:\n{}\nAsk the user first:\n{}\n\
         <app> is an installed app's name. <workspace> is 1-10, next, previous or empty. \
         <percent> is like 40%, +5% or 5%-. <change> is like +5 or -5. A word with ? is optional.",
        lines(false),
        lines(true)
    )
}

fn matches(form: &str, argv: &[String]) -> bool {
    let mut left = argv.iter().peekable();
    for part in form.split(' ') {
        let (part, optional) = part.strip_suffix('?').map_or((part, false), |p| (p, true));
        match left.peek() {
            Some(word) if fits(part, word) => {
                left.next();
            }
            _ if optional => {}
            _ => return false,
        }
    }
    left.next().is_none()
}

fn fits(part: &str, word: &str) -> bool {
    part.split('|').any(|choice| match choice {
        "<app>" | "<name>" => is_name(word),
        "<workspace>" => workspace(word).is_some(),
        "<change>" => word.strip_prefix(['+', '-']).is_some_and(is_amount),
        "<percent>" => {
            let plain = word.strip_suffix('%');
            let down = word.strip_suffix("%-");
            let up = plain.and_then(|w| w.strip_prefix('+'));
            // Zero would black the screen out.
            down.or(up).or(plain).is_some_and(is_amount)
        }
        "<url>" => is_url(word),
        literal => literal == word,
    })
}

fn is_amount(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit()) && matches!(text.parse(), Ok(1..=100u8))
}

/// A name, never an option or a path.
fn is_name(word: &str) -> bool {
    word.chars().count() <= 64
        && word.starts_with(char::is_alphanumeric)
        && !word.contains("..")
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || " -_.+".contains(c))
}

/// A web address without a login in it.
fn is_url(word: &str) -> bool {
    let rest = word
        .strip_prefix("https://")
        .or_else(|| word.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty()
            && !host.contains('@')
            && word.len() <= 300
            && !word.chars().any(|c| c.is_whitespace() || c.is_control())
    })
}

fn workspace(word: &str) -> Option<Workspace> {
    Some(match word {
        "next" => Workspace::Next,
        "previous" => Workspace::Previous,
        "empty" => Workspace::Empty,
        n => Workspace::Number(n.parse().ok().filter(|n| (1..=10).contains(n))?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(line: &str) -> Option<bool> {
        let argv: Vec<String> = line.split(' ').map(Into::into).collect();
        parse(&argv).map(|p| p.ask.is_some())
    }

    #[test]
    fn everyday_commands_are_free_and_risky_ones_ask() {
        for line in [
            "open gimp new-workspace",
            "workspace empty",
            "omarchy-brightness-display 5%-",
            "omarchy-audio-output-volume -5",
            "omarchy-toggle-bar",
            "omarchy-launch-browser https://example.com/a?b=c",
        ] {
            assert_eq!(asked(line), Some(false), "{line}");
        }
        for line in [
            "window close",
            "omarchy-system shutdown",
            "omarchy-capture-screenrecording --fullscreen --with-microphone-audio",
        ] {
            assert_eq!(asked(line), Some(true), "{line}");
        }
    }

    #[test]
    fn what_is_not_listed_is_not_a_command() {
        for line in [
            "hyprctl dispatch exec rm",
            "omarchy-launch-or-focus a b",
            "omarchy-launch-tui bash",
            "omarchy-pkg-remove firefox",
            "omarchy-system-factory-reset",
            "omarchy-system firmware",
            "omarchy-theme-set ../x",
            "omarchy-theme-set --help",
            "omarchy-launch-browser file:///etc/passwd",
            "omarchy-launch-browser https://me@evil.example",
            "omarchy-launch-terminal rm",
            "omarchy-brightness-display 0%",
            "open ./script",
        ] {
            assert_eq!(asked(line), None, "{line}");
        }
        assert!(parse(&[]).is_none());
    }
}
