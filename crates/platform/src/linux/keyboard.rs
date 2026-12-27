//! Typing over `zwp_virtual_keyboard_v1` with one fixed US keymap, whatever layout the
//! user has.
//!
//! `wtype` types what that keymap lacks. It is only the fallback because it uploads a
//! new keymap per call and puts every key on made-up keycodes, which breaks shortcuts
//! in GTK and in apps that read physical keys. `ydotool` is not used at all: it needs a
//! daemon, and its uinput events look like the user's own, which would trip the
//! takeover kill switch.

use super::wayland::{self, SETTLE, State, check, failed};
use crate::tool;
use kite_core::action::Modifier;
use kite_core::os::{Result, StopMonitor};
use rustix::fs::{MemfdFlags, memfd_create};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;
use wayland_client::delegate_noop;
use wayland_client::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// The compositor resolves the includes against its own XKB data.
const KEYMAP: &str = r#"xkb_keymap {
  xkb_keycodes { include "evdev+aliases(qwerty)" };
  xkb_types { include "complete" };
  xkb_compat { include "complete" };
  xkb_symbols { include "pc+us+inet(evdev)" };
};"#;
const SHIFT: u32 = 1;
/// Lets an app keep up, and a stop land between keys.
const KEY_GAP: Duration = Duration::from_millis(4);
const WTYPE_CHUNK: usize = 16;
const WTYPE_TIMEOUT: Duration = Duration::from_secs(5);

/// Evdev keycode of a character, and whether it needs Shift.
fn char_key(c: char) -> Option<(u32, bool)> {
    const ROWS: [(u32, &str, &str); 4] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
    ];
    match c {
        '\n' => return Some((28, false)),
        '\t' => return Some((15, false)),
        ' ' => return Some((57, false)),
        _ => {}
    }
    ROWS.iter().find_map(|(first, plain, shifted)| {
        let at = |row: &str| row.chars().position(|k| k == c).map(|i| first + i as u32);
        at(plain)
            .map(|k| (k, false))
            .or_else(|| at(shifted).map(|k| (k, true)))
    })
}

/// Evdev keycode of a named key, in XKB's spelling or the ones models tend to use.
fn named_key(name: &str) -> Option<u32> {
    let name = name.to_lowercase().replace('_', "");
    Some(match name.as_str() {
        "escape" | "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "return" | "enter" => 28,
        "space" => 57,
        "home" => 102,
        "up" | "arrowup" => 103,
        "pageup" | "prior" => 104,
        "left" | "arrowleft" => 105,
        "right" | "arrowright" => 106,
        "end" => 107,
        "down" | "arrowdown" => 108,
        "pagedown" | "next" => 109,
        "insert" => 110,
        "delete" => 111,
        // Tapped alone, as for a launcher. `wtype` knows no key by these names.
        "super" | "superl" | "meta" | "logo" | "win" => 125,
        _ => match name.strip_prefix('f')?.parse().ok()? {
            n @ 1..=10 => 58 + n,
            n @ 11..=12 => 76 + n,
            _ => return None,
        },
    })
}

fn chord_key(key: &str) -> Option<(u32, bool)> {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        // `Ctrl+C` means the C key. Shift is only pressed when asked for.
        (Some(c), None) if c.is_ascii_alphabetic() => char_key(c.to_ascii_lowercase()),
        (Some(c), None) => char_key(c),
        _ => named_key(key).map(|code| (code, false)),
    }
}

/// XKB real-modifier mask.
fn mask(m: Modifier) -> u32 {
    match m {
        Modifier::Shift => SHIFT,
        Modifier::Ctrl => 1 << 2,
        Modifier::Alt => 1 << 3,
        Modifier::Super => 1 << 6,
    }
}

struct Keyboard {
    session: wayland::Session,
    device: ZwpVirtualKeyboardV1,
}

impl Keyboard {
    fn new() -> Result<Self> {
        let mut session = wayland::connect()?;
        let handle = session.queue.handle();
        let manager: ZwpVirtualKeyboardManagerV1 =
            session.globals.bind(&handle, 1..=1, ()).map_err(failed)?;
        let seat: WlSeat = session.globals.bind(&handle, 1..=1, ()).map_err(failed)?;
        let device = manager.create_virtual_keyboard(&seat, &handle, ());

        let mut file =
            File::from(memfd_create("kite-keymap", MemfdFlags::CLOEXEC).map_err(failed)?);
        file.write_all(KEYMAP.as_bytes())?;
        file.write_all(&[0])?;
        device.keymap(
            KeymapFormat::XkbV1.into(),
            file.as_fd(),
            KEYMAP.len() as u32 + 1,
        );
        session.sync()?;
        Ok(Self { session, device })
    }

    fn tap(&mut self, code: u32, mods: u32) -> Result<()> {
        self.device.modifiers(mods, 0, 0, 0);
        self.device
            .key(wayland::timestamp(), code, KeyState::Pressed.into());
        self.device
            .key(wayland::timestamp(), code, KeyState::Released.into());
        self.device.modifiers(0, 0, 0, 0);
        self.session.sync()?;
        sleep(KEY_GAP);
        Ok(())
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        // Clients handle keys after we send them; let them finish with this keymap.
        sleep(SETTLE);
        self.device.destroy();
        let _ = self.session.queue.flush();
    }
}

pub(super) fn type_text(text: &str, stop: &mut dyn StopMonitor) -> Result<()> {
    let Some(keys) = text.chars().map(char_key).collect::<Option<Vec<_>>>() else {
        return wtype_text(text, stop);
    };
    let mut keyboard = Keyboard::new()?;
    for (code, shift) in keys {
        check(stop)?;
        keyboard.tap(code, if shift { SHIFT } else { 0 })?;
    }
    Ok(())
}

pub(super) fn chord(mods: &[Modifier], key: &str) -> Result<()> {
    let Some((code, shift)) = chord_key(key) else {
        let args = wtype_chord(mods, key);
        return tool::run(Command::new("wtype").args(args), &[], WTYPE_TIMEOUT).map(drop);
    };
    let held = mods
        .iter()
        .fold(if shift { SHIFT } else { 0 }, |held, m| held | mask(*m));
    Keyboard::new()?.tap(code, held)
}

fn wtype_text(text: &str, stop: &mut dyn StopMonitor) -> Result<()> {
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(WTYPE_CHUNK) {
        check(stop)?;
        // Over stdin: arguments are visible to every process.
        let chunk: String = chunk.iter().collect();
        tool::run(
            Command::new("wtype").arg("-"),
            chunk.as_bytes(),
            WTYPE_TIMEOUT,
        )?;
    }
    Ok(())
}

fn wtype_chord(mods: &[Modifier], key: &str) -> Vec<String> {
    let name = |m: &Modifier| match m {
        Modifier::Ctrl => "ctrl",
        Modifier::Shift => "shift",
        Modifier::Alt => "alt",
        Modifier::Super => "logo",
    };
    let mut args: Vec<String> = mods
        .iter()
        .flat_map(|m| ["-M".to_owned(), name(m).to_owned()])
        .collect();
    // A lone character is text, which `--` keeps from being read as an option.
    let flag = if key.chars().count() == 1 { "--" } else { "-k" };
    args.extend([flag.to_owned(), key.to_owned()]);
    args
}

delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn super_alone_is_a_key() {
        for name in ["super", "Super", "Super_L", "Meta"] {
            assert_eq!(chord_key(name), Some((125, false)), "{name}");
        }
    }

    #[test]
    fn keys_match_linux_input_codes() {
        // From linux/input-event-codes.h.
        for (c, code, shift) in [
            ('1', 2, false),
            ('+', 13, true),
            ('p', 25, false),
            ('A', 30, true),
            ('~', 41, true),
            ('\\', 43, false),
            ('/', 53, false),
        ] {
            assert_eq!(char_key(c), Some((code, shift)), "{c}");
        }
        assert_eq!(char_key('é'), None);
        assert_eq!(chord_key("C"), Some((46, false)));
        assert_eq!(chord_key("F10"), Some((68, false)));
        assert_eq!(chord_key("F11"), Some((87, false)));
        assert_eq!(chord_key("Page_Down"), Some((109, false)));
        assert_eq!(chord_key("XF86AudioPlay"), None);
    }
}
