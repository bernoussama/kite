//! Kill switches: a stop file, `SIGUSR1`, and the user touching their own devices.

use super::{config_dir, private};
use crate::TakeoverPolicy;
use kite_core::os::{Result, StopChannel, StopMonitor};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Ask any running Kite to stop, by touching `~/.config/kite/stop`.
pub fn request_stop() -> Result<PathBuf> {
    let dir = config_dir()?;
    write_stop_file(&dir)?;
    Ok(dir.join("stop"))
}

fn write_stop_file(dir: &Path) -> Result<()> {
    private::ensure_dir(dir)?;
    let mut file = private::open_write(&dir.join("stop"))?;
    // New contents every time, so a second request is a visible change too.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    file.set_len(0)?;
    writeln!(file, "{}", stamp.as_nanos())?;
    file.sync_all()?;
    Ok(())
}

/// Kill switches armed from now on, for a run that starts later than its platform.
pub fn arm_stop(policy: TakeoverPolicy) -> Box<dyn StopMonitor> {
    Box::new(LinuxStop::arm(policy))
}

const EVENT_SIZE: usize = 24;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const SYN_DROPPED: u16 = 3;
const KEY_ESC: u16 = 1;
const DOUBLE_TAP: Duration = Duration::from_millis(500);

/// Kite injects through Wayland virtual devices, which never appear in `/dev/input`, so
/// everything read here is a person (or `ydotool`, which is why Kite does not use it).
struct Takeover {
    policy: TakeoverPolicy,
    last_escape: Option<Duration>,
    question: Question,
}

/// How long the mouse must rest after an answer before moving it is a takeover again.
const RESTED: Duration = Duration::from_millis(300);
/// A hand that has not come to rest by then wants the mouse back.
const RESTLESS: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Question {
    None,
    /// The user is answering: only the emergency double Escape stops.
    Open,
    /// They answered at `since`, and the pointer last moved at `moved`. A key or a button
    /// already stops; so does moving on until `RESTLESS`.
    Over {
        since: Instant,
        moved: Instant,
    },
}

impl Takeover {
    /// Feed raw 64-bit `struct input_event`s; true when the user has taken over.
    fn feed(&mut self, bytes: &[u8]) -> bool {
        bytes.as_chunks::<EVENT_SIZE>().0.iter().any(|event| {
            let word =
                |at: usize| u64::from_ne_bytes(event[at..at + 8].try_into().expect("8 bytes"));
            let half = |at: usize| u16::from_ne_bytes([event[at], event[at + 1]]);
            let value = i32::from_ne_bytes(event[20..24].try_into().expect("4 bytes"));
            let time = Duration::from_secs(word(0)) + Duration::from_micros(word(8));
            self.event(time, half(16), half(18), value)
        })
    }

    fn event(&mut self, time: Duration, kind: u16, code: u16, value: i32) -> bool {
        let dropped = (kind, code) == (EV_SYN, SYN_DROPPED);
        let moved_on = match &mut self.question {
            // Only a moving mouse overflows, and that is how the user gets to the answer.
            Question::Open if dropped => Some(false),
            Question::Over { since, moved } if dropped || kind == EV_REL => {
                *moved = Instant::now();
                Some(moved.duration_since(*since) > RESTLESS)
            }
            _ => None,
        };
        if let Some(moved_on) = moved_on {
            return moved_on && self.policy == TakeoverPolicy::AnyInput;
        }
        // Events were lost, and one of them may have been the stop.
        if dropped {
            return true;
        }
        // Releases do not count: the key that launched a run comes up after it starts.
        let pressed = kind == EV_KEY && value == 1;
        let policy = match self.question {
            Question::Open => TakeoverPolicy::DoubleEscape,
            _ => self.policy,
        };
        match policy {
            TakeoverPolicy::AnyInput => pressed || kind == EV_REL,
            TakeoverPolicy::DoubleEscape if pressed => {
                let last = self.last_escape.take();
                if code == KEY_ESC {
                    self.last_escape = Some(time);
                }
                let gap = last.and_then(|t| time.checked_sub(t));
                code == KEY_ESC && gap.is_some_and(|g| g <= DOUBLE_TAP)
            }
            TakeoverPolicy::DoubleEscape => false,
        }
    }

    /// Call after reading what the devices had to say so far.
    fn end_question(&mut self) -> bool {
        let now = Instant::now();
        match self.question {
            Question::None => return true,
            Question::Open => {
                self.question = Question::Over {
                    since: now,
                    moved: now,
                }
            }
            Question::Over { moved, .. } if now.duration_since(moved) >= RESTED => {
                self.question = Question::None;
                return true;
            }
            Question::Over { .. } => {}
        }
        // Nothing to rest from.
        if self.policy == TakeoverPolicy::DoubleEscape {
            self.question = Question::None;
        }
        self.question == Question::None
    }
}

/// `eventN` names of the keyboards (and mice, unless `keyboards_only`) in
/// `/proc/bus/input/devices`.
fn device_names(listing: &str, keyboards_only: bool) -> Vec<&str> {
    listing
        .lines()
        .filter_map(|line| line.strip_prefix("H: Handlers="))
        .filter(|h| {
            h.split_whitespace()
                .any(|w| w == "kbd" || (!keyboards_only && w.starts_with("mouse")))
        })
        .filter_map(|h| h.split_whitespace().find(|w| w.starts_with("event")))
        .collect()
}

fn open_devices(policy: TakeoverPolicy) -> Vec<File> {
    if cfg!(not(target_pointer_width = "64")) {
        return Vec::new(); // `struct input_event` has another layout there.
    }
    let listing = fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    let nonblock = rustix::fs::OFlags::NONBLOCK.bits() as i32;
    device_names(&listing, policy == TakeoverPolicy::DoubleEscape)
        .into_iter()
        .filter_map(|name| {
            let path = Path::new("/dev/input").join(name);
            OpenOptions::new()
                .read(true)
                .custom_flags(nonblock)
                .open(path)
                .ok()
        })
        .collect()
}

/// What the stop file looked like; any difference is a stop request.
#[derive(Debug, PartialEq, Eq)]
enum Mark {
    Absent,
    File {
        inode: u64,
        modified: (i64, i64),
        size: u64,
    },
    /// A symlink, or something unreadable. Never trusted.
    Suspect,
}

fn mark(path: &Path) -> Mark {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Mark::File {
            inode: m.ino(),
            modified: (m.mtime(), m.mtime_nsec()),
            size: m.size(),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Mark::Absent,
        _ => Mark::Suspect,
    }
}

pub struct LinuxStop {
    /// The stop file and how it looked when armed, so an old request does not
    /// block every later run.
    file: Option<(PathBuf, Mark)>,
    signal: Option<Arc<AtomicBool>>,
    devices: Vec<File>,
    takeover: Takeover,
    fired: Option<StopChannel>,
}

impl LinuxStop {
    pub fn arm(policy: TakeoverPolicy) -> Self {
        Self {
            file: config_dir().ok().and_then(|dir| watch(dir.join("stop"))),
            signal: signal_flag(),
            devices: open_devices(policy),
            takeover: Takeover {
                policy,
                last_escape: None,
                question: Question::None,
            },
            fired: None,
        }
    }

    pub(super) fn describe(&self, channel: StopChannel) -> String {
        match channel {
            StopChannel::StopFile => match &self.file {
                Some((path, _)) => format!("`kite stop` writes {}", path.display()),
                None => "not armed".into(),
            },
            StopChannel::Signal => "kill -USR1 <pid>".into(),
            StopChannel::PhysicalInput => {
                format!(
                    "{:?} on {} devices",
                    self.takeover.policy,
                    self.devices.len()
                )
            }
            StopChannel::User => "Stop or Cancel in the overlay".into(),
        }
    }

    fn touched(&mut self) -> bool {
        let takeover = &mut self.takeover;
        let mut hit = false;
        self.devices.retain_mut(|device| {
            let mut buffer = [0; EVENT_SIZE * 64];
            loop {
                match device.read(&mut buffer) {
                    Ok(0) => return false,
                    Ok(n) => hit |= takeover.feed(&buffer[..n]),
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                    Err(_) => return false, // Unplugged.
                }
                if hit {
                    return true;
                }
            }
        });
        hit
    }
}

/// A flag that `SIGUSR1` raises, instead of killing the process.
fn signal_flag() -> Option<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGUSR1, flag.clone()).ok()?;
    Some(flag)
}

fn watch(path: PathBuf) -> Option<(PathBuf, Mark)> {
    let now = mark(&path);
    (now != Mark::Suspect).then_some((path, now))
}

impl StopMonitor for LinuxStop {
    fn armed(&self) -> Vec<StopChannel> {
        let mut armed = Vec::new();
        if self.file.is_some() {
            armed.push(StopChannel::StopFile);
        }
        if self.signal.is_some() {
            armed.push(StopChannel::Signal);
        }
        if !self.devices.is_empty() {
            armed.push(StopChannel::PhysicalInput);
        }
        armed
    }

    fn poll(&mut self) -> Option<StopChannel> {
        if self.fired.is_none() {
            self.fired = if self
                .signal
                .as_ref()
                .is_some_and(|s| s.load(Ordering::Relaxed))
            {
                Some(StopChannel::Signal)
            } else if self
                .file
                .as_ref()
                .is_some_and(|(path, armed)| mark(path) != *armed)
            {
                Some(StopChannel::StopFile)
            } else if self.touched() {
                Some(StopChannel::PhysicalInput)
            } else {
                None
            };
        }
        self.fired
    }

    fn any_input_stops(&self) -> bool {
        !self.devices.is_empty()
            && self.takeover.policy == TakeoverPolicy::AnyInput
            && self.takeover.question == Question::None
    }

    fn begin_question(&mut self) {
        // What the user did before it was asked still counts.
        self.poll();
        self.takeover.question = Question::Open;
    }

    fn end_question(&mut self) -> bool {
        // What they did while answering does not.
        self.poll();
        self.takeover.end_question()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kite_core::os::PlatformError;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn monitor(file: PathBuf) -> LinuxStop {
        LinuxStop {
            file: watch(file),
            signal: None,
            devices: Vec::new(),
            takeover: takeover(TakeoverPolicy::AnyInput),
            fired: None,
        }
    }

    #[test]
    fn stop_file_is_private_and_every_request_fires_once_per_run() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("kite");
        let mut first = monitor(dir.join("stop"));
        assert_eq!(first.poll(), None);

        write_stop_file(&dir).unwrap();
        assert_eq!(first.poll(), Some(StopChannel::StopFile));
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("stop"))), (0o700, 0o600));

        // A later run ignores the old request but still sees a new one.
        let mut second = monitor(dir.join("stop"));
        assert_eq!(second.poll(), None);
        write_stop_file(&dir).unwrap();
        assert_eq!(second.poll(), Some(StopChannel::StopFile));
    }

    #[test]
    fn symlinks_are_refused_and_their_targets_untouched() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("kite");
        fs::create_dir(&dir).unwrap();
        let victim = root.path().join("victim");
        fs::write(&victim, "precious").unwrap();
        symlink(&victim, dir.join("stop")).unwrap();
        assert!(matches!(
            write_stop_file(&dir),
            Err(PlatformError::Refused(_))
        ));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
        assert!(monitor(dir.join("stop")).armed().is_empty());

        let linked = root.path().join("linked");
        symlink(&dir, &linked).unwrap();
        assert!(matches!(
            write_stop_file(&linked),
            Err(PlatformError::Refused(_))
        ));
    }

    #[test]
    fn a_stop_file_swapped_for_a_symlink_stops_the_run() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("stop");
        let mut stop = monitor(path.clone());
        symlink("/nowhere", &path).unwrap();
        assert_eq!(stop.poll(), Some(StopChannel::StopFile));
    }

    #[test]
    fn sigusr1_stops_and_stays_stopped() {
        let root = tempfile::tempdir().unwrap();
        let mut stop = monitor(root.path().join("stop"));
        stop.signal = signal_flag();
        assert_eq!(stop.armed(), [StopChannel::StopFile, StopChannel::Signal]);
        assert_eq!(stop.poll(), None);
        let pid = std::process::id().to_string();
        let sent = std::process::Command::new("kill")
            .args(["-USR1", &pid])
            .status()
            .unwrap();
        assert!(sent.success());
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while stop.poll().is_none() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.signal = None;
        assert_eq!(stop.poll(), Some(StopChannel::Signal));
    }

    fn takeover(policy: TakeoverPolicy) -> Takeover {
        Takeover {
            policy,
            last_escape: None,
            question: Question::None,
        }
    }

    fn raw(events: &[(u64, u16, u16, i32)]) -> Vec<u8> {
        let bytes = events.iter().flat_map(|&(ms, kind, code, value)| {
            let mut e = Vec::new();
            e.extend((ms / 1000).to_ne_bytes());
            e.extend((ms % 1000 * 1000).to_ne_bytes());
            e.extend(kind.to_ne_bytes());
            e.extend(code.to_ne_bytes());
            e.extend(value.to_ne_bytes());
            e
        });
        bytes.collect()
    }

    #[test]
    fn answering_a_question_is_no_takeover_and_moving_on_after_it_is() {
        let mut user = takeover(TakeoverPolicy::AnyInput);
        let motion = raw(&[(0, EV_REL, 0, 3)]);
        let press = raw(&[(0, EV_KEY, 272, 1)]);
        user.question = Question::Open;
        assert!(!user.feed(&motion) && !user.feed(&press));
        assert!(!user.feed(&raw(&[(0, EV_SYN, SYN_DROPPED, 0)])));
        let esc = |ms| (ms, EV_KEY, KEY_ESC, 1);
        assert!(user.feed(&raw(&[esc(900), esc(1200)])));

        // The hand that answered may still move, but not press anything.
        assert!(!user.end_question());
        assert!(!user.feed(&motion) && !user.end_question());
        assert!(user.feed(&press));
        std::thread::sleep(RESTED);
        assert!(user.end_question());
        assert!(user.feed(&motion));

        let long_ago = Instant::now() - RESTLESS - Duration::from_millis(1);
        user.question = Question::Over {
            since: long_ago,
            moved: long_ago,
        };
        assert!(user.feed(&motion));
    }

    #[test]
    fn takeover_policies() {
        let run = |policy, events: &[(u64, u16, u16, i32)]| takeover(policy).feed(&raw(events));
        use TakeoverPolicy::{AnyInput, DoubleEscape};
        let (enter, a) = (28, 30);
        assert!(!run(AnyInput, &[(0, EV_KEY, enter, 0), (0, EV_SYN, 0, 0)]));
        assert!(run(AnyInput, &[(0, EV_KEY, a, 1)]));
        assert!(run(AnyInput, &[(0, EV_REL, 0, -1)]));

        let esc = |ms| (ms, EV_KEY, KEY_ESC, 1);
        assert!(run(
            DoubleEscape,
            &[esc(900), (950, EV_KEY, KEY_ESC, 0), esc(1300)]
        ));
        assert!(!run(DoubleEscape, &[esc(900), esc(1500)]));
        assert!(!run(
            DoubleEscape,
            &[esc(900), (1000, EV_KEY, a, 1), esc(1100)]
        ));
        assert!(run(DoubleEscape, &[(0, EV_SYN, SYN_DROPPED, 0)]));
    }

    #[test]
    fn finds_keyboards_and_mice() {
        let listing = "N: Name=\"kbd\"\nH: Handlers=sysrq kbd event3 leds \n\
                       N: Name=\"mouse\"\nH: Handlers=event5 mouse0 \n\
                       N: Name=\"lid\"\nH: Handlers=event0 \n";
        assert_eq!(device_names(listing, false), ["event3", "event5"]);
        assert_eq!(device_names(listing, true), ["event3"]);
    }
}
