//! Global hotkeys: how a chord is written, and what becomes of it.

use std::str::FromStr;

#[cfg(target_os = "linux")]
pub use crate::linux::hotkeys::Hotkeys;
#[cfg(not(target_os = "linux"))]
pub use crate::unsupported::Hotkeys;

const MODIFIERS: [(&str, u32); 4] = [("Shift", 1), ("Ctrl", 2), ("Alt", 4), ("Super", 8)];
/// Keys without a character of their own, by X11 keysym.
const NAMED: [(&str, u32); 5] = [
    ("Escape", 0xff1b),
    ("Esc", 0xff1b),
    ("Space", 0x20),
    ("Tab", 0xff09),
    ("Pause", 0xff13),
];
const F1: u32 = 0xffbe;

/// A key with modifiers, written like `Super+Alt+A`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Bits of `xx_hotkey_manager_v1.modifiers`.
    pub(crate) mods: u32,
    /// The key's X11 keysym, unshifted.
    pub(crate) keysym: u32,
}

impl Chord {
    pub const ESCAPE: Self = Self {
        mods: 0,
        keysym: 0xff1b,
    };
}

impl FromStr for Chord {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let find = |list: &[(&str, u32)], name: &str| {
            let found = list.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
            found.map(|(_, value)| *value)
        };
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = parts.pop().unwrap_or_default();
        let mut mods = 0;
        for part in parts {
            mods |= find(&MODIFIERS, part)
                .ok_or_else(|| format!("{text:?}: {part:?} is not Shift, Ctrl, Alt or Super"))?;
        }
        let function = || {
            let number: u32 = key.strip_prefix(['f', 'F'])?.parse().ok()?;
            (1..=24).contains(&number).then(|| F1 + number - 1)
        };
        let character = || match key.as_bytes() {
            [c] if c.is_ascii_graphic() => Some(u32::from(c.to_ascii_lowercase())),
            _ => None,
        };
        let keysym = find(&NAMED, key)
            .or_else(function)
            .or_else(character)
            .ok_or_else(|| format!("{text:?}: unknown key {key:?}"))?;
        Ok(Self { mods, keysym })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyEvent {
    Bound,
    /// Denied, or taken away later. The compositor's explanation may be empty.
    Refused(String),
    Pressed,
    Released,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_parse() {
        let chord = |text: &str| text.parse::<Chord>().map(|c| (c.mods, c.keysym));
        assert_eq!(chord("Super+Alt+A"), Ok((12, 0x61)));
        assert_eq!(chord("ctrl + shift + f12"), Ok((3, 0xffc9)));
        assert_eq!(chord("F"), Ok((0, 0x66)));
        assert_eq!("Esc".parse(), Ok(Chord::ESCAPE));
        for bad in ["", "Super+", "Hyper+A", "Super+F25", "Super+Enter2"] {
            assert!(chord(bad).is_err(), "{bad}");
        }
    }
}
