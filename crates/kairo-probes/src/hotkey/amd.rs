// SPDX-License-Identifier: GPL-3.0-or-later
//! AMD's hotkeys (docs/research/13-amd-performance.md §4.3; cookbook §7.2 and P18). Adrenalin
//! keeps them in the registry, in three keys ([`Key`]): its defaults, the user's own changes, and
//! the toggles of Chill, Anti-Lag and Boost. Most are text such as `Ctrl+Shift,S`,
//! `Ctrl+Alt,VK_UP` or `MOUSE_MIDDLE`; the toggles are numbers ([`parse_number`]). All this comes
//! from other people's PCs and stays unverified until SP9's diff confirms it, so a value that
//! reads as no hotkey is reported as unknown, never guessed at, and when AMD's recording keys
//! hold no hotkey at all, no clash is ruled out either ([`Report::judged`]).
//!
//! AMD's in-game hook (`amdihk64.dll`) catches its chords inside a game whatever
//! `RegisterHotKey` says, so a clash here is one of AMD's values on one of Kairo's chords, never
//! a registration's result. `HKCU\Software\AMD\DVR\HotkeysDisabled` = 1 turns AMD's hotkeys
//! off (research 13, a medium-confidence source); the probe reports it beside the clashes,
//! which count either way, since research 13 has Alt+Z registered even then.
//!
//! The Windows-only `platform` module reads the values, opening the keys for reading only; this
//! module parses, judges and names them. A value that isn't a hotkey is dropped here. A
//! hotkey's name shows only when it is plain ([`shown_name`]), and its data only as the hotkey it
//! reads as or, when it reads as none, as its type and size, a number, or a short plain text
//! ([`plain_text`]) that can't hold a path.

use super::binding::{Binding, Chord, Mods, key_name, split_text};

/// AMD's registry keys, in the order the probe reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// `HKLM\SOFTWARE\AMD\DVR`, in its 64-bit view: AMD's defaults.
    Machine,
    /// `HKCU\Software\AMD\DVR`: what the user changed, and [`HOTKEYS_DISABLED`]. A value here
    /// counts instead of [`Key::Machine`]'s of the same name.
    User,
    /// `HKCU\Software\AMD\CN`: the toggles of Chill, Anti-Lag and Boost.
    Toggles,
}

impl Key {
    /// All three, in order.
    pub const ALL: [Key; 3] = [Key::Machine, Key::User, Key::Toggles];

    /// Its path under its root: `HKEY_LOCAL_MACHINE` for [`Key::Machine`], otherwise
    /// `HKEY_CURRENT_USER`.
    pub fn path(self) -> &'static str {
        match self {
            Key::Machine => "SOFTWARE\\AMD\\DVR",
            Key::User => "Software\\AMD\\DVR",
            Key::Toggles => "Software\\AMD\\CN",
        }
    }

    /// Its name in the output.
    pub fn name(self) -> &'static str {
        match self {
            Key::Machine => "hklm_dvr",
            Key::User => "hkcu_dvr",
            Key::Toggles => "hkcu_cn",
        }
    }
}

/// The DWORD in [`Key::User`] that turns AMD's hotkeys off when it is 1.
pub const HOTKEYS_DISABLED: &str = "HotkeysDisabled";
/// The most values the probe reads from a key.
pub const MAX_VALUES: u32 = 1_024;
/// The most bytes the probe reads of one value; a larger one is reported by its size only.
pub const MAX_DATA: usize = 4_096;

/// Registry value types (`winnt.h`), checked on Windows against the `windows` crate's.
pub mod kind {
    /// `REG_SZ`.
    pub const SZ: u32 = 1;
    /// `REG_EXPAND_SZ`.
    pub const EXPAND_SZ: u32 = 2;
    /// `REG_BINARY`.
    pub const BINARY: u32 = 3;
    /// `REG_DWORD`.
    pub const DWORD: u32 = 4;
    /// `REG_MULTI_SZ`.
    pub const MULTI_SZ: u32 = 7;
    /// `REG_QWORD`.
    pub const QWORD: u32 = 11;

    /// A type's name in the output: `reg_sz` and the like, `type_<n>` for any other.
    pub fn name(kind: u32) -> String {
        let named = match kind {
            SZ => "reg_sz",
            EXPAND_SZ => "reg_expand_sz",
            BINARY => "reg_binary",
            DWORD => "reg_dword",
            MULTI_SZ => "reg_multi_sz",
            QWORD => "reg_qword",
            _ => return format!("type_{kind}"),
        };
        named.to_owned()
    }
}

/// One value as the registry gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawValue {
    /// Its name.
    pub name: String,
    /// Its type ([`kind`]).
    pub kind: u32,
    /// Its bytes; empty when it is larger than [`MAX_DATA`].
    pub data: Vec<u8>,
    /// Its size in bytes.
    pub size: usize,
}

/// What reading a key gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The key isn't there.
    Absent,
    /// The key or its values couldn't be read; the error, as an HRESULT.
    Unreadable(i32),
    /// Every value of the key, up to [`MAX_VALUES`].
    Values(Vec<RawValue>),
}

/// Whether a value's name is one of AMD's hotkeys', in any case: `*Hotkey` (cookbook §7.2), the
/// toggles' `*Hk`, and the two that hold a hotkey under a name of their own.
pub fn is_hotkey_name(name: &str) -> bool {
    let ends_with = |end: &str| {
        name.len()
            .checked_sub(end.len())
            .and_then(|start| name.get(start..))
            .is_some_and(|own| own.eq_ignore_ascii_case(end))
    };
    ends_with("Hotkey")
        || ends_with("Hk")
        || ["ToggleUpscaling", "ToggleFrameGen"]
            .iter()
            .any(|own| name.eq_ignore_ascii_case(own))
}

/// What a hotkey value reads as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A chord.
    Chord(Chord),
    /// A mouse button with its modifiers, as `Ctrl+MOUSE_5`: never a keyboard's chord.
    Button(String),
    /// No hotkey: empty text, `None`, or 0.
    Unset,
    /// Something the probe can't read as a hotkey: a clash can't be ruled out.
    Unknown(Unknown),
}

/// What the probe says about a value it can't read as a hotkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unknown {
    /// Text: its type, its length in characters and, only if it is plain, the text.
    Text {
        /// `REG_SZ` or `REG_EXPAND_SZ`.
        kind: u32,
        /// Its length in characters.
        chars: usize,
        /// The text, when [`plain_text`] lets it show.
        plain: Option<String>,
    },
    /// A DWORD or a QWORD.
    Number {
        /// `REG_DWORD` or `REG_QWORD`.
        kind: u32,
        /// The number.
        value: u64,
    },
    /// Anything else: its type and size.
    Bytes {
        /// Its type.
        kind: u32,
        /// Its size in bytes.
        len: usize,
    },
}

/// What `raw` reads as. Text (`REG_SZ` or `REG_EXPAND_SZ`, UTF-16 up to its first NUL) is a
/// chord when [`Chord::parse`] reads it, a mouse button when [`button`] does, and unset when it
/// is empty or `None`; a DWORD is what [`parse_number`] makes of it. Anything else is unknown.
pub fn parse(raw: &RawValue) -> Value {
    let unknown_bytes = || {
        Value::Unknown(Unknown::Bytes {
            kind: raw.kind,
            len: raw.size,
        })
    };
    let unknown_number = |value: u64| {
        Value::Unknown(Unknown::Number {
            kind: raw.kind,
            value,
        })
    };
    if raw.data.len() != raw.size {
        return unknown_bytes();
    }
    match raw.kind {
        kind::SZ | kind::EXPAND_SZ => parse_text(raw.kind, &raw.data).unwrap_or_else(unknown_bytes),
        kind::DWORD => <[u8; 4]>::try_from(raw.data.as_slice()).map_or_else(
            |_| unknown_bytes(),
            |bytes| {
                let number = u32::from_le_bytes(bytes);
                parse_number(number).unwrap_or_else(|| unknown_number(number.into()))
            },
        ),
        kind::QWORD => <[u8; 8]>::try_from(raw.data.as_slice()).map_or_else(
            |_| unknown_bytes(),
            |bytes| unknown_number(u64::from_le_bytes(bytes)),
        ),
        _ => unknown_bytes(),
    }
}

/// A hotkey as AMD's toggles keep it: virtual-key codes, one to a byte, the key in the lowest
/// and its modifiers above it, so 0x127A is Alt (0x12) and F11 (0x7A). 0 is unset. `None` when a
/// byte is no modifier, or the lowest is no key with a name.
///
/// The one source for these numbers has four, and all four read as chords this way: Chill 0x127A
/// (Alt+F11), Anti-Lag 0x124C (Alt+L), Boost 0x124B (Alt+K) and their indicator 0x10124C
/// (Alt+Shift+L).
fn parse_number(number: u32) -> Option<Value> {
    if number == 0 {
        return Some(Value::Unset);
    }
    let [key, held @ ..] = number.to_le_bytes();
    let used = held
        .iter()
        .rposition(|&code| code != 0)
        .map_or(0, |i| i + 1);
    let mut mods = Mods::NONE;
    for code in held.get(..used)? {
        match code {
            0x10 => mods.shift = true,
            0x11 => mods.ctrl = true,
            0x12 => mods.alt = true,
            0x5B | 0x5C => mods.win = true,
            _ => return None,
        }
    }
    let vk = u16::from(key);
    key_name(vk).map(|_| Value::Chord(Chord::new(mods, vk)))
}

/// `text` as a mouse button with its modifiers: `MOUSE_MIDDLE`, `MOUSE_5` or `Ctrl,Mouse4`, that
/// is `MOUSE` and 1 to 8 letters or digits.
fn button(text: &str) -> Option<String> {
    let (mods, key) = split_text(text)?;
    let start = key.get(..5)?;
    let name = key.get(5..)?;
    let name = name.strip_prefix('_').unwrap_or(name);
    let is_button = start.eq_ignore_ascii_case("MOUSE")
        && (1..=8).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric());
    is_button.then(|| format!("{mods}MOUSE_{}", name.to_ascii_uppercase()))
}

/// Text data as a value; `None` when it isn't UTF-16.
fn parse_text(kind: u32, data: &[u8]) -> Option<Value> {
    let (pairs, []) = data.as_chunks::<2>() else {
        return None;
    };
    let units: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16(units.get(..end)?).ok()?;
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("none") {
        return Some(Value::Unset);
    }
    let read = Chord::parse(text)
        .map(Value::Chord)
        .or_else(|| button(text).map(Value::Button));
    Some(read.unwrap_or_else(|| {
        Value::Unknown(Unknown::Text {
            kind,
            chars: text.chars().count(),
            plain: plain_text(text).map(str::to_owned),
        })
    }))
}

/// `text` when it may show: 1 to 32 ASCII letters, digits, spaces and `+ , _`, with no 16 hex
/// digits in a row. So it holds no path, drive, file extension, address, SID or GUID. Plain words
/// do pass, and so would an adapter's LUID written as `luid_0x00000000_0x0000C2F1`; only the
/// values of AMD's hotkeys get here.
pub fn plain_text(text: &str) -> Option<&str> {
    let mut hex_run = 0_usize;
    let mut longest_hex_run = 0_usize;
    for c in text.chars() {
        hex_run = if c.is_ascii_hexdigit() {
            hex_run + 1
        } else {
            0
        };
        longest_hex_run = longest_hex_run.max(hex_run);
    }
    let plain = !text.is_empty()
        && text.len() <= 32
        && longest_hex_run < 16
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '+' | ',' | '_'));
    plain.then_some(text)
}

/// A value's name as the output shows it: itself when it is 1 to 64 ASCII letters, digits and
/// `_` (AMD's names, such as `SaveInstantReplayHotkey`), otherwise `<name len=N>`, its length in
/// characters.
pub fn shown_name(name: &str) -> String {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        name.to_owned()
    } else {
        format!("<name len={}>", name.chars().count())
    }
}

/// One of AMD's hotkeys, judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    /// The value's name (shown through [`shown_name`]).
    pub name: String,
    /// The key it was in.
    pub key: Key,
    /// What it reads as.
    pub value: Value,
    /// The default binding on the same chord, if any: a clash.
    pub clash: Option<&'static Binding>,
}

/// How reading a key went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The key isn't there.
    Absent,
    /// The key couldn't be read; the error, as an HRESULT.
    Unreadable(i32),
    /// The key was read.
    Read,
}

/// AMD's hotkeys against Kairo's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// How reading each key went, in [`Key::ALL`]'s order.
    pub keys: [State; Key::ALL.len()],
    /// AMD's hotkeys, by name.
    pub hotkeys: Vec<Hotkey>,
    /// [`HOTKEYS_DISABLED`]: `None` when it isn't there (or isn't a DWORD).
    pub disabled: Option<bool>,
}

impl Report {
    /// AMD's hotkeys on a default chord.
    pub fn clashes(&self) -> usize {
        self.hotkeys.iter().filter(|h| h.clash.is_some()).count()
    }

    /// AMD's hotkeys that the probe can't read.
    pub fn unknown(&self) -> usize {
        self.hotkeys
            .iter()
            .filter(|h| matches!(h.value, Value::Unknown(_)))
            .count()
    }

    /// AMD's hotkeys that are unset.
    pub fn unset(&self) -> usize {
        self.hotkeys
            .iter()
            .filter(|h| h.value == Value::Unset)
            .count()
    }

    /// The keys together: unreadable when one of them is, absent when all of them are.
    pub fn state(&self) -> State {
        let unreadable = self
            .keys
            .iter()
            .find(|state| matches!(state, State::Unreadable(_)));
        match unreadable {
            Some(&state) => state,
            None if self.keys == [State::Absent; Key::ALL.len()] => State::Absent,
            None => State::Read,
        }
    }

    /// Whether every clash could be ruled in or out. With none of the keys there, AMD Software
    /// isn't installed and has no hotkey to clash. Otherwise every key that is there must be
    /// readable, every hotkey in them too, and the recording keys must hold at least one: with
    /// none, AMD keeps its hotkeys elsewhere or by other names than research 13's, so nothing
    /// could be compared.
    pub fn judged(&self) -> bool {
        match self.state() {
            State::Absent => true,
            State::Unreadable(_) => false,
            State::Read => {
                self.hotkeys.iter().any(|h| h.key != Key::Toggles) && self.unknown() == 0
            }
        }
    }
}

/// Judges what reading each key gave (in [`Key::ALL`]'s order) against `bindings`: finds AMD's
/// hotkeys, the user's value before AMD's default, and marks the ones on a binding's chord.
/// `disabled` is [`HOTKEYS_DISABLED`]'s DWORD.
pub fn judge(
    reads: [Read; Key::ALL.len()],
    disabled: Option<u32>,
    bindings: &'static [Binding],
) -> Report {
    let keys = reads.each_ref().map(|read| match read {
        Read::Absent => State::Absent,
        Read::Unreadable(code) => State::Unreadable(*code),
        Read::Values(_) => State::Read,
    });
    // Every value by its name, which the registry compares in any case: a later key's value takes
    // the place of an earlier one's.
    let mut values: Vec<(Key, RawValue)> = Vec::new();
    for (key, read) in Key::ALL.into_iter().zip(reads) {
        let Read::Values(own) = read else { continue };
        for raw in own {
            values.retain(|(_, other)| !other.name.eq_ignore_ascii_case(&raw.name));
            values.push((key, raw));
        }
    }
    let mut hotkeys: Vec<Hotkey> = values
        .into_iter()
        .filter_map(|(key, raw)| {
            let value = parse(&raw);
            // Text that is a chord with a modifier is a hotkey whatever its name, and every
            // default of Kairo's has a modifier: so AMD can't add one that goes unseen.
            let is_text = matches!(raw.kind, kind::SZ | kind::EXPAND_SZ);
            let is_chord = matches!(&value, Value::Chord(chord) if chord.mods != Mods::NONE);
            if !(is_hotkey_name(&raw.name) || (is_text && is_chord)) {
                return None;
            }
            let clash = match &value {
                Value::Chord(chord) => bindings.iter().find(|b| b.chord == *chord),
                _ => None,
            };
            Some(Hotkey {
                name: raw.name,
                key,
                value,
                clash,
            })
        })
        .collect();
    hotkeys.sort_by(|a, b| a.name.cmp(&b.name));
    Report {
        keys,
        hotkeys,
        disabled: disabled.map(|d| d != 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::binding::DEFAULTS;

    /// A `REG_SZ` value as the registry stores it: UTF-16LE with a closing NUL.
    fn sz(name: &str, text: &str) -> RawValue {
        let data: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        RawValue {
            name: name.to_owned(),
            kind: kind::SZ,
            size: data.len(),
            data,
        }
    }

    fn dword(name: &str, value: u32) -> RawValue {
        RawValue {
            name: name.to_owned(),
            kind: kind::DWORD,
            data: value.to_le_bytes().to_vec(),
            size: 4,
        }
    }

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap()
    }

    /// AMD's defaults alone, as on a PC whose user changed nothing.
    fn defaults(values: Vec<RawValue>) -> [Read; 3] {
        [Read::Values(values), Read::Absent, Read::Absent]
    }

    /// AMD's 20 defaults as its software writes them (research 13 §4.3).
    fn amds_defaults() -> Vec<RawValue> {
        [
            ("ToggleRsHotkey", "Alt,R"),
            ("ToggleRsPerfUiHotkey", "Ctrl+Shift,O"),
            ("ToggleRsPerfRecordingHotkey", "Ctrl+Shift,L"),
            ("ToggleRsPerfOverlayProfileHotkey", "Ctrl+Shift,X"),
            ("Rotation00Hotkey", "Ctrl+Alt,VK_UP"),
            ("Rotation90Hotkey", "Ctrl+Alt,VK_LEFT"),
            ("Rotation180Hotkey", "Ctrl+Alt,VK_DOWN"),
            ("Rotation270Hotkey", "Ctrl+Alt,VK_RIGHT"),
            ("ToggleDvrToolbarHotkey", "Alt,Z"),
            ("ToggleDvrRecordingHotkey", "Ctrl+Shift,E"),
            ("ToggleStreamingHotkey", "Ctrl+Shift,G"),
            ("ToggleCameraHotkey", "Ctrl+Shift,C"),
            ("ToggleMicrophoneHotkey", "Ctrl+Shift,M"),
            ("TakeScreenshotHotkey", "Ctrl+Shift,I"),
            ("SaveInstantReplayHotkey", "Ctrl+Shift,S"),
            ("SaveInstantGifHotkey", "Ctrl+Shift,J"),
            ("SaveInGameReplayHotkey", "Ctrl+Shift,U"),
            ("MicPushToTalkHotkey", "MOUSE_MIDDLE"),
            ("ToggleUpscaling", "Alt,U"),
            ("ToggleFrameGen", "Alt+Shift,G"),
        ]
        .into_iter()
        .map(|(name, text)| sz(name, text))
        .collect()
    }

    /// The default binding that AMD's hotkey `name` is on.
    fn clash(report: &Report, name: &str) -> Option<&'static str> {
        let hotkey = report.hotkeys.iter().find(|h| h.name == name).unwrap();
        hotkey.clash.map(|b| b.name)
    }

    #[test]
    fn hotkey_names_are_amds() {
        for name in [
            "SaveInstantReplayHotkey",
            "takescreenshothotkey",
            "Rotation90HOTKEY",
            "Hotkey",
            "ChillHk",
            "DelagBoostIndicatorHk",
            "ToggleUpscaling",
            "toggleframegen",
        ] {
            assert!(is_hotkey_name(name), "{name}");
        }
        for name in [
            "",
            "k",
            "Hotke",
            "HotkeysDisabled",
            "ToggleUpscaling2",
            "DvrEnabled",
            "Hotkey2",
            "éHotkeÿ",
        ] {
            assert!(!is_hotkey_name(name), "{name}");
        }
    }

    #[test]
    fn text_values_read_as_chords_unset_or_unknown() {
        let parsed = |text: &str| parse(&sz("XHotkey", text));
        assert_eq!(parsed("Ctrl+Shift,S"), Value::Chord(chord("Ctrl+Shift+S")));
        assert_eq!(parsed("Alt,R"), Value::Chord(chord("Alt+R")));
        assert_eq!(parsed("Alt+Shift+F8"), Value::Chord(chord("Alt+Shift+F8")));
        assert_eq!(parsed("Alt,VK_F8"), Value::Chord(chord("Alt+F8")));
        for unset in ["", "  ", "None", "none"] {
            assert_eq!(parsed(unset), Value::Unset, "{unset:?}");
        }
        for (text, button) in [
            ("MOUSE_MIDDLE", "MOUSE_MIDDLE"),
            ("MOUSE_5", "MOUSE_5"),
            ("Shift+Ctrl,Mouse4", "Ctrl+Shift+MOUSE_4"),
        ] {
            assert_eq!(parsed(text), Value::Button(button.to_owned()));
        }
        for text in [
            "Ctrl+Pedal4",
            "MOUSE_",
            "MOUSE_5_6",
            "MOUSE_ABCDEFGHI",
            "Fn,MOUSE_5",
        ] {
            assert_eq!(
                parsed(text),
                Value::Unknown(Unknown::Text {
                    kind: kind::SZ,
                    chars: text.len(),
                    plain: Some(text.to_owned()),
                })
            );
        }
        // Text that isn't plain is reported by its length only.
        assert_eq!(
            parsed("C:\\Users\\someone\\x.exe"),
            Value::Unknown(Unknown::Text {
                kind: kind::SZ,
                chars: 22,
                plain: None,
            })
        );
        // Text after the first NUL isn't part of the value, and a missing NUL is fine.
        let mut raw = sz("XHotkey", "Alt,F6");
        raw.data.extend([0x41, 0x00, 0x00, 0x00]);
        raw.size = raw.data.len();
        assert_eq!(parse(&raw), Value::Chord(chord("Alt+F6")));
        raw.data.truncate(12);
        raw.size = 12;
        assert_eq!(parse(&raw), Value::Chord(chord("Alt+F6")));
        // REG_EXPAND_SZ reads the same way.
        let mut raw = sz("XHotkey", "Alt,F6");
        raw.kind = kind::EXPAND_SZ;
        assert_eq!(parse(&raw), Value::Chord(chord("Alt+F6")));
    }

    #[test]
    fn numbers_read_as_virtual_key_codes() {
        // AMD's four, then one with every modifier it can hold and a key alone.
        for (number, text) in [
            (4_730, "Alt+F11"),
            (4_684, "Alt+L"),
            (4_683, "Alt+K"),
            (1_053_260, "Alt+Shift+L"),
            (0x1210_1177, "Ctrl+Alt+Shift+F8"),
            (0x5B75, "Win+F6"),
            (0x77, "F8"),
        ] {
            assert_eq!(
                parse(&dword("ChillHk", number)),
                Value::Chord(chord(text)),
                "{number:#x}"
            );
        }
        assert_eq!(parse(&dword("ChillHk", 0)), Value::Unset);
        // RegisterHotKey's flags, a gap, a mouse button, a modifier alone, a key above the key.
        for number in [0x0004_0077, 0x0012_0077, 0x1205, 0x12, 0x1200, 0x7712] {
            assert_eq!(
                parse(&dword("ChillHk", number)),
                Value::Unknown(Unknown::Number {
                    kind: kind::DWORD,
                    value: number.into(),
                }),
                "{number:#x}"
            );
        }
    }

    #[test]
    fn other_values_are_unknown_and_never_shown_whole() {
        let qword = RawValue {
            name: "XHotkey".to_owned(),
            kind: kind::QWORD,
            data: 7_u64.to_le_bytes().to_vec(),
            size: 8,
        };
        assert_eq!(
            parse(&qword),
            Value::Unknown(Unknown::Number {
                kind: kind::QWORD,
                value: 7,
            })
        );
        let bytes = |kind: u32, data: Vec<u8>, size: usize| RawValue {
            name: "XHotkey".to_owned(),
            kind,
            data,
            size,
        };
        for (raw, len) in [
            // A DWORD of the wrong size.
            (bytes(kind::DWORD, vec![1, 2, 3], 3), 3),
            (bytes(kind::BINARY, vec![0x41, 0, 0x2C, 0, 0x53, 0], 6), 6),
            (bytes(kind::MULTI_SZ, vec![0x41, 0, 0, 0, 0, 0], 6), 6),
            // Text of an odd size, and text that isn't UTF-16 (a lone surrogate).
            (bytes(kind::SZ, vec![0x41, 0, 0x2C], 3), 3),
            (bytes(kind::SZ, vec![0x00, 0xD8, 0x41, 0x00], 4), 4),
            // A value too large to read.
            (bytes(kind::SZ, Vec::new(), 10_000), 10_000),
        ] {
            assert_eq!(
                parse(&raw),
                Value::Unknown(Unknown::Bytes {
                    kind: raw.kind,
                    len,
                }),
                "{raw:?}"
            );
        }
        assert_eq!(kind::name(kind::SZ), "reg_sz");
        assert_eq!(kind::name(kind::QWORD), "reg_qword");
        assert_eq!(kind::name(42), "type_42");
    }

    #[test]
    fn only_plain_text_and_names_show() {
        assert_eq!(plain_text("Ctrl+Shift,S"), Some("Ctrl+Shift,S"));
        assert_eq!(plain_text("Mouse 4"), Some("Mouse 4"));
        assert_eq!(
            plain_text("Ctrl+Shift+Alt,Backspace"),
            Some("Ctrl+Shift+Alt,Backspace")
        );
        let longest = "Q".repeat(32);
        assert_eq!(plain_text(&longest), Some(longest.as_str()));
        for text in [
            "",
            "C:\\Users\\someone",
            "/home/someone",
            "game.exe",
            "someone@example.com",
            "S-1-5-21-1-2-3",
            "{12345678-1234-1234-1234-123456789012}",
            // A GUID's 32 hex digits, and 16 of them, fit the length but not the rule.
            "0123456789abcdef0123456789ABCDEF",
            "Ctrl 00000000ABCD1234",
            "Ctrl+Ü",
            "tab\there",
            "line\nbreak",
        ] {
            assert_eq!(plain_text(text), None, "{text:?}");
        }
        assert_eq!(plain_text(&"A".repeat(33)), None);
        assert_eq!(
            shown_name("SaveInstantReplayHotkey"),
            "SaveInstantReplayHotkey"
        );
        assert_eq!(shown_name("Rotation_90_Hotkey"), "Rotation_90_Hotkey");
        assert_eq!(shown_name("C:\\Users\\someone\\Hotkey"), "<name len=23>");
        assert_eq!(shown_name("Someone's Hotkey"), "<name len=16>");
        assert_eq!(shown_name("ÜberHotkey"), "<name len=10>");
        assert_eq!(shown_name(""), "<name len=0>");
        let long = format!("{}Hotkey", "A".repeat(59));
        assert_eq!(shown_name(&long), "<name len=65>");
        assert_eq!(shown_name(&long[1..]), long[1..]);
    }

    #[test]
    fn a_clash_is_an_amd_value_on_a_default_chord() {
        let report = judge(
            defaults(vec![
                sz("ToggleRsHotkey", "Alt,R"),
                sz("SaveInstantReplayHotkey", "Alt,F8"),
                sz("TakeScreenshotHotkey", "Shift+Alt,F8"),
                sz("ToggleCameraHotkey", ""),
                sz("SaveInstantGifHotkey", "Ctrl+Shift,Pedal"),
                sz("ToggleUpscaling", "Alt,VK_F6"),
                dword("DvrEnabled", 1),
                sz("Quality", "1"),
            ]),
            Some(1),
            &DEFAULTS,
        );
        assert_eq!(report.state(), State::Read);
        assert_eq!(report.disabled, Some(true));
        let names: Vec<&str> = report.hotkeys.iter().map(|h| h.name.as_str()).collect();
        // Sorted by name. DvrEnabled and Quality aren't hotkeys, though "1" could be a key.
        assert_eq!(
            names,
            [
                "SaveInstantGifHotkey",
                "SaveInstantReplayHotkey",
                "TakeScreenshotHotkey",
                "ToggleCameraHotkey",
                "ToggleRsHotkey",
                "ToggleUpscaling",
            ]
        );
        assert_eq!(clash(&report, "SaveInstantReplayHotkey"), Some("clip_30s"));
        // The modifiers' order doesn't matter: Shift+Alt+F8 is Alt+Shift+F8.
        assert_eq!(clash(&report, "TakeScreenshotHotkey"), Some("clip_2min"));
        assert_eq!(clash(&report, "ToggleUpscaling"), Some("screenshot"));
        assert_eq!(clash(&report, "ToggleRsHotkey"), None);
        assert_eq!(
            (report.clashes(), report.unknown(), report.unset()),
            (3, 1, 1)
        );
        // The unknown value means a clash can't be ruled out.
        assert!(!report.judged());
    }

    #[test]
    fn amds_defaults_clash_with_none_of_kairos() {
        let report = judge(defaults(amds_defaults()), Some(0), &DEFAULTS);
        assert_eq!(report.hotkeys.len(), 20);
        assert_eq!(
            (report.clashes(), report.unknown(), report.unset()),
            (0, 0, 0)
        );
        assert_eq!(report.disabled, Some(false));
        assert!(report.judged());
    }

    #[test]
    fn the_users_own_hotkey_counts_instead_of_amds_default() {
        // As on the PCs that research 13 cites: the default stays in HKLM.
        let moved = judge(
            [
                Read::Values(amds_defaults()),
                Read::Values(vec![
                    sz("saveinstantreplayhotkey", "Alt,F8"),
                    sz("MicPushToTalkHotkey", "MOUSE_5"),
                    dword("HotkeysDisabled", 0),
                ]),
                Read::Absent,
            ],
            Some(0),
            &DEFAULTS,
        );
        assert_eq!(moved.hotkeys.len(), 20);
        assert_eq!(clash(&moved, "saveinstantreplayhotkey"), Some("clip_30s"));
        assert_eq!((moved.clashes(), moved.judged()), (1, true));
        let from_user: Vec<&str> = moved
            .hotkeys
            .iter()
            .filter(|h| h.key == Key::User)
            .map(|h| h.name.as_str())
            .collect();
        assert_eq!(
            from_user,
            ["MicPushToTalkHotkey", "saveinstantreplayhotkey"]
        );
        // The other way round: a clash that the user has moved away, or taken off, is gone.
        for own in ["Alt,F9", ""] {
            let away = judge(
                [
                    Read::Values(vec![sz("SaveInstantReplayHotkey", "Alt,F8")]),
                    Read::Values(vec![sz("SaveInstantReplayHotkey", own)]),
                    Read::Absent,
                ],
                None,
                &DEFAULTS,
            );
            assert_eq!((away.clashes(), away.judged()), (0, true), "{own:?}");
        }
        // With no HKLM key, the user's still counts.
        let alone = [
            Read::Absent,
            Read::Values(vec![sz("SaveInstantReplayHotkey", "Alt,F8")]),
            Read::Absent,
        ];
        let alone = judge(alone, None, &DEFAULTS);
        assert_eq!((alone.clashes(), alone.judged()), (1, true));
        assert_eq!(alone.state(), State::Read);
    }

    #[test]
    fn a_toggle_or_a_new_name_can_clash_too() {
        let judge_toggles = |values| {
            judge(
                [
                    Read::Values(amds_defaults()),
                    Read::Absent,
                    Read::Values(values),
                ],
                None,
                &DEFAULTS,
            )
        };
        // AMD's own toggles don't, whatever else the key holds.
        let report = judge_toggles(vec![
            dword("ChillHk", 4_730),
            dword("DelagHk", 4_684),
            dword("BoostHk", 4_683),
            dword("DelagBoostIndicatorHk", 1_053_260),
            dword("SystemTray", 0x1277),
            sz("LastPage", "home/games"),
        ]);
        assert_eq!(report.hotkeys.len(), 24);
        assert_eq!((report.clashes(), report.judged()), (0, true));
        // Chill moved to Alt+F8.
        let report = judge_toggles(vec![dword("ChillHk", 0x1277)]);
        assert_eq!(clash(&report, "ChillHk"), Some("clip_30s"));
        // A name nobody has seen yet, with a hotkey's text.
        let report = judge_toggles(vec![sz("ToggleSomethingNew", "Alt+Shift,F8")]);
        assert_eq!(clash(&report, "ToggleSomethingNew"), Some("clip_2min"));
        // A toggle in another form can't be judged.
        let report = judge_toggles(vec![dword("ChillHk", 0x0001_0077)]);
        assert_eq!((report.unknown(), report.judged()), (1, false));
    }

    #[test]
    fn no_key_means_no_clash_and_an_unreadable_one_means_unknown() {
        let absent = [Read::Absent, Read::Absent, Read::Absent];
        let absent = judge(absent, None, &DEFAULTS);
        assert_eq!(absent.state(), State::Absent);
        assert!(absent.hotkeys.is_empty());
        assert!(absent.judged());
        // One unreadable key is enough, whatever the others hold.
        let denied = 0x8007_0005_u32 as i32;
        for i in 0..Key::ALL.len() {
            let mut reads = defaults(amds_defaults());
            reads[i] = Read::Unreadable(denied);
            let report = judge(reads, Some(0), &DEFAULTS);
            assert_eq!(report.keys[i], State::Unreadable(denied));
            assert_eq!(report.state(), State::Unreadable(denied));
            assert_eq!((report.clashes(), report.judged()), (0, false));
        }
        // No hotkey where AMD's recording keys should have some: they are somewhere else.
        for reads in [
            defaults(vec![dword("DvrEnabled", 0)]),
            defaults(Vec::new()),
            [
                Read::Absent,
                Read::Absent,
                Read::Values(vec![dword("ChillHk", 4_730)]),
            ],
        ] {
            let report = judge(reads, None, &DEFAULTS);
            assert_eq!(report.state(), State::Read);
            assert_eq!((report.clashes(), report.judged()), (0, false));
        }
    }
}
