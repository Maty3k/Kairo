// SPDX-License-Identifier: GPL-3.0-or-later
//! AMD's hotkeys (docs/research/13-amd-performance.md §4.3; cookbook §7.2 and P18). Adrenalin
//! keeps them as values named `*Hotkey` under `HKLM\SOFTWARE\AMD\DVR`, as `Mod+Mod,Key` text
//! according to research 13. Both the names and the form stay unverified until SP9's diff
//! confirms them, so a value that reads as no chord is reported as unknown, never guessed at,
//! and a key that holds no `*Hotkey` value at all rules no clash out either ([`Report::judged`]).
//! AMD's in-game hook (`amdihk64.dll`) catches its chords inside a game whatever
//! `RegisterHotKey` says, so a clash here is one of AMD's values on one of Kairo's chords, never
//! a registration's result. `HKCU\Software\AMD\DVR\HotkeysDisabled` = 1 turns AMD's hotkeys
//! off (research 13, a medium-confidence source); the probe reports it beside the clashes,
//! which count either way, since research 13 has Alt+Z registered even then.
//!
//! The Windows-only `platform` module reads the values, opening the keys for reading only; this
//! module parses, judges and names them. A value's name shows only when it is plain
//! ([`shown_name`]), and its data only as the chord it reads as or, when it reads as none, as
//! its type and size, a number, or a short plain text ([`plain_text`]) that can't hold a path.

use super::binding::{Binding, Chord};

/// The key under `HKEY_LOCAL_MACHINE`, in its 64-bit view, that holds AMD's hotkeys.
pub const DVR_KEY: &str = "SOFTWARE\\AMD\\DVR";
/// The key under `HKEY_CURRENT_USER` that holds [`HOTKEYS_DISABLED`].
pub const USER_DVR_KEY: &str = "Software\\AMD\\DVR";
/// The DWORD that turns AMD's hotkeys off when it is 1.
pub const HOTKEYS_DISABLED: &str = "HotkeysDisabled";
/// The most values the probe reads from [`DVR_KEY`].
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

/// What reading [`DVR_KEY`] gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The key isn't there: AMD Software isn't installed, or keeps no hotkeys.
    Absent,
    /// The key or its values couldn't be read; the error, as an HRESULT.
    Unreadable(i32),
    /// Every value of the key, up to [`MAX_VALUES`].
    Values(Vec<RawValue>),
}

/// Whether a value's name is one of AMD's hotkeys': it ends with `Hotkey`, in any case
/// (cookbook §7.2's `*Hotkey`).
pub fn is_hotkey_name(name: &str) -> bool {
    name.len()
        .checked_sub("Hotkey".len())
        .and_then(|start| name.get(start..))
        .is_some_and(|end| end.eq_ignore_ascii_case("Hotkey"))
}

/// What a hotkey value reads as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A chord.
    Chord(Chord),
    /// No chord: empty text, or `None`.
    Unset,
    /// Something the probe can't read as a chord: a clash can't be ruled out.
    Unknown(Unknown),
}

/// What the probe says about a value it can't read as a chord.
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
/// chord when [`Chord::parse`] reads it, unset when it is empty or `None`, and unknown
/// otherwise; a DWORD or QWORD of the right size is an unknown number; anything else is unknown
/// bytes.
pub fn parse(raw: &RawValue) -> Value {
    let unknown_bytes = || {
        Value::Unknown(Unknown::Bytes {
            kind: raw.kind,
            len: raw.size,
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
                Value::Unknown(Unknown::Number {
                    kind: raw.kind,
                    value: u64::from(u32::from_le_bytes(bytes)),
                })
            },
        ),
        kind::QWORD => <[u8; 8]>::try_from(raw.data.as_slice()).map_or_else(
            |_| unknown_bytes(),
            |bytes| {
                Value::Unknown(Unknown::Number {
                    kind: raw.kind,
                    value: u64::from_le_bytes(bytes),
                })
            },
        ),
        _ => unknown_bytes(),
    }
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
    Some(match Chord::parse(text) {
        Some(chord) => Value::Chord(chord),
        None => Value::Unknown(Unknown::Text {
            kind,
            chars: text.chars().count(),
            plain: plain_text(text).map(str::to_owned),
        }),
    })
}

/// `text` when it may show: 1 to 32 ASCII letters, digits, spaces and `+ , _`, with no 16 hex
/// digits in a row. Nothing that passes can hold a path, a drive, a file's extension, an
/// address, a SID, a GUID or an adapter's LUID.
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
    /// What it reads as.
    pub value: Value,
    /// The default binding on the same chord, if any: a clash.
    pub clash: Option<&'static Binding>,
}

/// How reading [`DVR_KEY`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The key isn't there, so AMD has no hotkeys to clash.
    Absent,
    /// The key couldn't be read; the error, as an HRESULT.
    Unreadable(i32),
    /// The key was read.
    Read,
}

/// AMD's hotkeys against Kairo's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// How reading the key went.
    pub state: State,
    /// Its `*Hotkey` values, by name.
    pub hotkeys: Vec<Hotkey>,
    /// [`HOTKEYS_DISABLED`]: `None` when it isn't there (or isn't a DWORD).
    pub disabled: Option<bool>,
}

impl Report {
    /// AMD's hotkeys on a default chord.
    pub fn clashes(&self) -> usize {
        self.hotkeys.iter().filter(|h| h.clash.is_some()).count()
    }

    /// AMD's hotkeys that read as no chord.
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

    /// Whether every clash could be ruled in or out. With no key there is no AMD hotkey to
    /// clash. A key that was read must hold at least one `*Hotkey` value, every one reading as a
    /// chord or as unset: a key with none means AMD keeps its hotkeys elsewhere or by other
    /// names than research 13's, so nothing could be compared.
    pub fn judged(&self) -> bool {
        match self.state {
            State::Absent => true,
            State::Unreadable(_) => false,
            State::Read => !self.hotkeys.is_empty() && self.unknown() == 0,
        }
    }
}

/// Judges what reading [`DVR_KEY`] gave against `bindings`: keeps the `*Hotkey` values, reads
/// each, and marks the ones on a binding's chord. `disabled` is [`HOTKEYS_DISABLED`]'s DWORD.
pub fn judge(read: Read, disabled: Option<u32>, bindings: &'static [Binding]) -> Report {
    let (state, values) = match read {
        Read::Absent => (State::Absent, Vec::new()),
        Read::Unreadable(code) => (State::Unreadable(code), Vec::new()),
        Read::Values(values) => (State::Read, values),
    };
    let mut hotkeys: Vec<Hotkey> = values
        .into_iter()
        .filter(|raw| is_hotkey_name(&raw.name))
        .map(|raw| {
            let value = parse(&raw);
            let clash = match &value {
                Value::Chord(chord) => bindings.iter().find(|b| b.chord == *chord),
                _ => None,
            };
            Hotkey {
                name: raw.name,
                value,
                clash,
            }
        })
        .collect();
    hotkeys.sort_by(|a, b| a.name.cmp(&b.name));
    Report {
        state,
        hotkeys,
        disabled: disabled.map(|d| d != 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::binding::{DEFAULTS, Mods, vk};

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

    #[test]
    fn hotkey_names_end_with_hotkey() {
        for name in [
            "SaveInstantReplayHotkey",
            "ToggleRsHotkey",
            "takescreenshothotkey",
            "Rotation90HOTKEY",
            "Hotkey",
        ] {
            assert!(is_hotkey_name(name), "{name}");
        }
        for name in [
            "",
            "Hotke",
            "HotkeysDisabled",
            "ToggleUpscaling",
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
        for unset in ["", "  ", "None", "none"] {
            assert_eq!(parsed(unset), Value::Unset, "{unset:?}");
        }
        assert_eq!(
            parsed("Ctrl+Mouse4"),
            Value::Unknown(Unknown::Text {
                kind: kind::SZ,
                chars: 11,
                plain: Some("Ctrl+Mouse4".to_owned()),
            })
        );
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
    fn other_values_are_unknown_and_never_shown_whole() {
        assert_eq!(
            parse(&dword("XHotkey", 0x0004_0077)),
            Value::Unknown(Unknown::Number {
                kind: kind::DWORD,
                value: 0x0004_0077,
            })
        );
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
            // A GUID's 32 hex digits, and a LUID's 16, fit the length but not the rule.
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
        let read = Read::Values(vec![
            sz("ToggleRsHotkey", "Alt,R"),
            sz("SaveInstantReplayHotkey", "Alt,F8"),
            sz("TakeScreenshotHotkey", "Shift+Alt,F8"),
            sz("ToggleCameraHotkey", ""),
            sz("SaveInstantGifHotkey", "Ctrl+Shift,Mouse4"),
            dword("DvrEnabled", 1),
            sz("ToggleUpscaling", "Alt,F6"),
        ]);
        let report = judge(read, Some(1), &DEFAULTS);
        assert_eq!(report.state, State::Read);
        assert_eq!(report.disabled, Some(true));
        let names: Vec<&str> = report.hotkeys.iter().map(|h| h.name.as_str()).collect();
        // Sorted by name; DvrEnabled and ToggleUpscaling aren't `*Hotkey` values.
        assert_eq!(
            names,
            [
                "SaveInstantGifHotkey",
                "SaveInstantReplayHotkey",
                "TakeScreenshotHotkey",
                "ToggleCameraHotkey",
                "ToggleRsHotkey",
            ]
        );
        let clash = |name: &str| {
            report
                .hotkeys
                .iter()
                .find(|h| h.name == name)
                .and_then(|h| h.clash)
                .map(|b| b.name)
        };
        assert_eq!(clash("SaveInstantReplayHotkey"), Some("clip_30s"));
        // The modifiers' order doesn't matter: Shift+Alt+F8 is Alt+Shift+F8.
        assert_eq!(clash("TakeScreenshotHotkey"), Some("clip_2min"));
        assert_eq!(clash("ToggleRsHotkey"), None);
        assert_eq!(
            (report.clashes(), report.unknown(), report.unset()),
            (2, 1, 1)
        );
        // The unknown value means a clash can't be ruled out.
        assert!(!report.judged());
    }

    #[test]
    fn research_13s_amd_defaults_clash_with_none_of_kairos() {
        // Research 13 §4.3's table of Adrenalin's default hotkeys, in AMD's form.
        let defaults = [
            ("ToggleRsHotkey", "Alt,R"),
            ("ToggleRsPerfUiHotkey", "Ctrl+Shift,O"),
            ("ToggleRsPerfRecordingHotkey", "Ctrl+Shift,L"),
            ("ToggleDvrToolbarHotkey", "Alt,Z"),
            ("ToggleDvrRecordingHotkey", "Ctrl+Shift,E"),
            ("ToggleStreamingHotkey", "Ctrl+Shift,G"),
            ("ToggleCameraHotkey", "Ctrl+Shift,C"),
            ("ToggleMicrophoneHotkey", "Ctrl+Shift,M"),
            ("TakeScreenshotHotkey", "Ctrl+Shift,I"),
            ("SaveInstantReplayHotkey", "Ctrl+Shift,S"),
            ("SaveInstantGifHotkey", "Ctrl+Shift,J"),
            ("SaveInGameReplayHotkey", "Ctrl+Shift,U"),
            ("RotationUpHotkey", "Ctrl+Alt,Up"),
            ("RotationLeftHotkey", "Ctrl+Alt,Left"),
        ];
        let values = defaults.iter().map(|(n, t)| sz(n, t)).collect();
        let report = judge(Read::Values(values), Some(0), &DEFAULTS);
        assert_eq!(report.hotkeys.len(), defaults.len());
        assert!(
            report
                .hotkeys
                .iter()
                .all(|h| matches!(h.value, Value::Chord(_)))
        );
        assert_eq!(report.clashes(), 0);
        assert_eq!(report.disabled, Some(false));
        assert!(report.judged());
        // The same table with Kairo's clip key in place of AMD's.
        let mut values: Vec<RawValue> = defaults.iter().map(|(n, t)| sz(n, t)).collect();
        values[9] = sz("SaveInstantReplayHotkey", "Alt,F8");
        let report = judge(Read::Values(values), None, &DEFAULTS);
        assert_eq!(report.clashes(), 1);
        assert_eq!(report.disabled, None);
        assert!(report.judged());
        assert_eq!(
            report.hotkeys.iter().find_map(|h| h.clash).map(|b| b.chord),
            Some(Chord::new(Mods::ALT, vk::F8))
        );
    }

    #[test]
    fn no_key_means_no_clash_and_an_unreadable_one_means_unknown() {
        let absent = judge(Read::Absent, None, &DEFAULTS);
        assert_eq!(absent.state, State::Absent);
        assert!(absent.hotkeys.is_empty());
        assert!(absent.judged());
        let denied = 0x8007_0005_u32 as i32;
        let unreadable = judge(Read::Unreadable(denied), Some(0), &DEFAULTS);
        assert_eq!(unreadable.state, State::Unreadable(denied));
        assert_eq!(unreadable.clashes(), 0);
        assert!(!unreadable.judged());
        // A key with no hotkey values can't be judged: AMD's hotkeys are somewhere else.
        let empty = judge(Read::Values(vec![dword("DvrEnabled", 0)]), None, &DEFAULTS);
        assert!(empty.hotkeys.is_empty());
        assert_eq!((empty.clashes(), empty.judged()), (0, false));
        let none = judge(Read::Values(Vec::new()), None, &DEFAULTS);
        assert!(!none.judged());
    }
}
