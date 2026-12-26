// SPDX-License-Identifier: GPL-3.0-or-later
//! Kairo's default hotkeys and the chords they are made of (docs/PLAN.md §1.4, J1 step 4, and
//! §2.5; cookbook §7.2). A chord is a key with its modifiers, the way `RegisterHotKey` takes it.
//! Its display name is Kairo's own spelling, the plan's (`Alt+Shift+F8`: Win, Ctrl, Alt, Shift,
//! then the key), the same on every keyboard layout; on Windows the probe also reports the
//! layout's own name for the key (`MapVirtualKeyW` and `GetKeyNameTextW`). [`Chord::parse`]
//! reads a chord back from text, which AMD's values need ([`super::amd`]), and [`Status`] is
//! what the probe reports of a registration.

use std::fmt;

/// The virtual-key codes named here (`winuser.h`), so the pure parts build everywhere; a
/// Windows test checks them against the `windows` crate's.
pub mod vk {
    /// F1; F2 to F24 follow it.
    pub const F1: u16 = 0x70;
    /// F6, the screenshot key.
    pub const F6: u16 = 0x75;
    /// F8, the clip keys'.
    pub const F8: u16 = 0x77;
    /// F12, which Windows keeps for the debugger.
    pub const F12: u16 = 0x7B;
    /// F24, the last function key.
    pub const F24: u16 = 0x87;
    /// The first mouse side button ("back").
    pub const XBUTTON1: u16 = 0x05;
    /// The second mouse side button ("forward").
    pub const XBUTTON2: u16 = 0x06;
}

/// `RegisterHotKey`'s modifier flags (`winuser.h`), checked on Windows against the `windows`
/// crate's.
pub mod flags {
    /// `MOD_ALT`.
    pub const ALT: u32 = 0x0001;
    /// `MOD_CONTROL`.
    pub const CONTROL: u32 = 0x0002;
    /// `MOD_SHIFT`.
    pub const SHIFT: u32 = 0x0004;
    /// `MOD_WIN`.
    pub const WIN: u32 = 0x0008;
    /// `MOD_NOREPEAT`: holding the chord down sends one `WM_HOTKEY`, not one per auto-repeat.
    pub const NOREPEAT: u32 = 0x4000;
}

/// A chord's modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods {
    /// The Windows key.
    pub win: bool,
    /// Ctrl.
    pub ctrl: bool,
    /// Alt.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
}

impl Mods {
    /// No modifier.
    pub const NONE: Mods = Mods {
        win: false,
        ctrl: false,
        alt: false,
        shift: false,
    };
    /// Alt alone.
    pub const ALT: Mods = Mods {
        alt: true,
        ..Mods::NONE
    };
    /// Alt and Shift.
    pub const ALT_SHIFT: Mods = Mods {
        alt: true,
        shift: true,
        ..Mods::NONE
    };
}

impl fmt::Display for Mods {
    /// The modifiers it has, each with its `+`, in the order Win, Ctrl, Alt, Shift.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Mods {
            win,
            ctrl,
            alt,
            shift,
        } = *self;
        for (on, name) in [(win, "Win"), (ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift")] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        Ok(())
    }
}

/// A key and its modifiers, the way `RegisterHotKey` takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    /// The modifiers.
    pub mods: Mods,
    /// The key's virtual-key code.
    pub vk: u16,
}

impl Chord {
    /// The chord of `mods` and the key `vk`.
    pub const fn new(mods: Mods, vk: u16) -> Chord {
        Chord { mods, vk }
    }

    /// Whether Windows keeps the chord for itself (cookbook §7.2): F12 is the debugger's, and
    /// chords with the Windows key are the system's. The probe never tries to register one.
    pub fn reserved(&self) -> bool {
        self.vk == vk::F12 || self.mods.win
    }

    /// The chord's modifiers as `RegisterHotKey`'s flags, without `MOD_NOREPEAT`.
    pub fn modifier_flags(&self) -> u32 {
        let mut bits = 0;
        if self.mods.alt {
            bits |= flags::ALT;
        }
        if self.mods.ctrl {
            bits |= flags::CONTROL;
        }
        if self.mods.shift {
            bits |= flags::SHIFT;
        }
        if self.mods.win {
            bits |= flags::WIN;
        }
        bits
    }

    /// Reads a chord from text ([`split_text`]), such as AMD's `Ctrl+Shift,S` or the plan's
    /// `Alt+Shift+F8`. `None` when a modifier or the key ([`parse_key`]) isn't one it knows.
    pub fn parse(text: &str) -> Option<Chord> {
        let (mods, key) = split_text(text)?;
        parse_key(key).map(|vk| Chord { mods, vk })
    }
}

/// Splits a hotkey's text into its modifiers and its key's name: modifiers joined by `+`, then
/// the key after a comma (AMD's form, `Mod+Mod,Key`) or a last `+`, in any case and with spaces
/// around the parts. A key alone, or after a comma with nothing before it, has no modifiers.
/// `None` for an unknown modifier or an empty part.
pub fn split_text(text: &str) -> Option<(Mods, &str)> {
    let text = text.trim();
    let (mods_text, key) = match text.rsplit_once(',') {
        Some(split) => split,
        None => match text.rsplit_once('+') {
            // `+S`: an empty modifier.
            Some((mods, _)) if mods.trim().is_empty() => return None,
            Some(split) => split,
            None => ("", text),
        },
    };
    let mut mods = Mods::NONE;
    if !mods_text.trim().is_empty() {
        for part in mods_text.split('+') {
            match squeeze(part).as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" => mods.alt = true,
                "shift" => mods.shift = true,
                "win" | "windows" => mods.win = true,
                _ => return None,
            }
        }
    }
    Some((mods, key.trim()))
}

impl fmt::Display for Chord {
    /// `Win+Ctrl+Alt+Shift+Key`, the modifiers it has in that order; a key without a name here
    /// shows as its code (`0xBA`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.mods)?;
        match key_name(self.vk) {
            Some(name) => f.write_str(&name),
            None => write!(f, "0x{:02X}", self.vk),
        }
    }
}

/// The part's letters and digits in lower case, without the spaces, `_` and `-` around or in
/// it: `Page Up` and `page_up` read as `pageup`.
fn squeeze(part: &str) -> String {
    part.chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// A key's name, Kairo's spelling: `A` to `Z`, `0` to `9`, `F1` to `F24`, `Num0` to `Num9`, the
/// arrows and the editing and navigation keys. `None` for any other key.
pub fn key_name(vk: u16) -> Option<String> {
    let named = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "PrintScreen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x30..=0x39 | 0x41..=0x5A => return char::from_u32(u32::from(vk)).map(String::from),
        0x60..=0x69 => return Some(format!("Num{}", vk - 0x60)),
        vk::F1..=vk::F24 => return Some(format!("F{}", vk - vk::F1 + 1)),
        _ => return None,
    };
    Some(named.to_owned())
}

/// Windows' names for keys (`winuser.h`), without their `VK_`, where [`parse_key`] has no such
/// name otherwise. A Windows test checks the codes against the `windows` crate's.
pub const WINUSER_NAMES: [(&str, u16); 45] = [
    ("BACK", 0x08),
    ("CLEAR", 0x0C),
    ("CAPITAL", 0x14),
    ("PRIOR", 0x21),
    ("NEXT", 0x22),
    ("SELECT", 0x29),
    ("PRINT", 0x2A),
    ("EXECUTE", 0x2B),
    ("SNAPSHOT", 0x2C),
    ("HELP", 0x2F),
    ("APPS", 0x5D),
    ("SLEEP", 0x5F),
    ("MULTIPLY", 0x6A),
    ("ADD", 0x6B),
    ("SEPARATOR", 0x6C),
    ("SUBTRACT", 0x6D),
    ("DECIMAL", 0x6E),
    ("DIVIDE", 0x6F),
    ("NUMLOCK", 0x90),
    ("SCROLL", 0x91),
    ("BROWSER_BACK", 0xA6),
    ("BROWSER_FORWARD", 0xA7),
    ("BROWSER_REFRESH", 0xA8),
    ("BROWSER_STOP", 0xA9),
    ("BROWSER_SEARCH", 0xAA),
    ("BROWSER_FAVORITES", 0xAB),
    ("BROWSER_HOME", 0xAC),
    ("VOLUME_MUTE", 0xAD),
    ("VOLUME_DOWN", 0xAE),
    ("VOLUME_UP", 0xAF),
    ("MEDIA_NEXT_TRACK", 0xB0),
    ("MEDIA_PREV_TRACK", 0xB1),
    ("MEDIA_STOP", 0xB2),
    ("MEDIA_PLAY_PAUSE", 0xB3),
    ("OEM_1", 0xBA),
    ("OEM_PLUS", 0xBB),
    ("OEM_COMMA", 0xBC),
    ("OEM_MINUS", 0xBD),
    ("OEM_PERIOD", 0xBE),
    ("OEM_2", 0xBF),
    ("OEM_3", 0xC0),
    ("OEM_4", 0xDB),
    ("OEM_5", 0xDC),
    ("OEM_6", 0xDD),
    ("OEM_7", 0xDE),
];

/// The virtual-key code of a key's name: [`key_name`]'s names in any case, a few other spellings
/// (`Escape`, `Return`, `PgUp`, `Del`, `Up Arrow`, `Numpad5`), and Windows' own after `VK_`
/// (`VK_UP`, `VK_F8`, `VK_PRIOR`), which AMD writes for its arrow keys.
pub fn parse_key(text: &str) -> Option<u16> {
    let text = text.trim();
    let windows = text
        .get(..3)
        .is_some_and(|start| start.eq_ignore_ascii_case("VK_"));
    if windows {
        let name = &text[3..];
        let listed = WINUSER_NAMES
            .iter()
            .find(|(own, _)| own.eq_ignore_ascii_case(name));
        return match listed {
            Some(&(_, vk)) => Some(vk),
            None => parse_plain_key(name),
        };
    }
    parse_plain_key(text)
}

/// A key's name without `VK_`.
fn parse_plain_key(text: &str) -> Option<u16> {
    let name = squeeze(text);
    let vk = match name.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "pause" => 0x13,
        "esc" | "escape" => 0x1B,
        "space" | "spacebar" => 0x20,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" | "pgdown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" | "leftarrow" | "arrowleft" => 0x25,
        "up" | "uparrow" | "arrowup" => 0x26,
        "right" | "rightarrow" | "arrowright" => 0x27,
        "down" | "downarrow" | "arrowdown" => 0x28,
        "printscreen" | "prtsc" | "prtscn" => 0x2C,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        _ => return parse_numbered_key(&name),
    };
    Some(vk)
}

/// A letter, a digit, `f1` to `f24` or `num0` to `num9` (`numpad0` too), already squeezed.
fn parse_numbered_key(name: &str) -> Option<u16> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return match c {
            'a'..='z' => Some(c.to_ascii_uppercase() as u16),
            '0'..='9' => Some(c as u16),
            _ => None,
        };
    }
    let number = |digits: &str, high: u16| {
        digits
            .parse::<u16>()
            .ok()
            .filter(|n| (1..=high).contains(n) || (high == 9 && *n == 0))
            .filter(|_| !digits.starts_with('+') && !(digits.len() > 1 && digits.starts_with('0')))
    };
    if let Some(digits) = name
        .strip_prefix("numpad")
        .or_else(|| name.strip_prefix("num"))
    {
        return number(digits, 9).map(|n| 0x60 + n);
    }
    let digits = name.strip_prefix('f')?;
    number(digits, 24).map(|n| vk::F1 + n - 1)
}

/// One of Kairo's hotkeys: what it does, its `RegisterHotKey` id and its chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    /// Its name in the output: `clip_30s`, `clip_2min` or `screenshot`.
    pub name: &'static str,
    /// Its id for `RegisterHotKey`, from 1 (an application's ids are 0 to 0xBFFF).
    pub id: i32,
    /// Its chord.
    pub chord: Chord,
}

/// Kairo's default hotkeys (PLAN §1.4, J1 step 4): Alt+F8 saves the last 30 s, Alt+Shift+F8
/// the last 2 minutes, Alt+F6 takes a screenshot.
pub const DEFAULTS: [Binding; 3] = [
    Binding {
        name: "clip_30s",
        id: 1,
        chord: Chord::new(Mods::ALT, vk::F8),
    },
    Binding {
        name: "clip_2min",
        id: 2,
        chord: Chord::new(Mods::ALT_SHIFT, vk::F8),
    },
    Binding {
        name: "screenshot",
        id: 3,
        chord: Chord::new(Mods::ALT, vk::F6),
    },
];

/// The default binding with `RegisterHotKey` id `id` (a `WM_HOTKEY`'s `wParam`).
pub fn by_id(id: usize) -> Option<&'static Binding> {
    DEFAULTS
        .iter()
        .find(|b| usize::try_from(b.id).is_ok_and(|own| own == id))
}

/// `ERROR_HOTKEY_ALREADY_REGISTERED` (1409) as an HRESULT, `HRESULT_FROM_WIN32(1409)`: another
/// registration holds the chord.
pub const HOTKEY_ALREADY_REGISTERED: i32 = 0x8007_0581_u32 as i32;

/// What became of a binding's registration (cookbook §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Registered: Windows delivers the chord to the probe.
    Registered,
    /// Another registration holds the chord (`ERROR_HOTKEY_ALREADY_REGISTERED`).
    InUse,
    /// Windows keeps the chord for itself ([`Chord::reserved`]); not tried.
    Reserved,
    /// `RegisterHotKey` failed otherwise, with this HRESULT.
    Failed(i32),
}

impl Status {
    /// The status of a `RegisterHotKey` call that returned `result` (its error as an HRESULT).
    pub fn of(result: Result<(), i32>) -> Status {
        match result {
            Ok(()) => Status::Registered,
            Err(HOTKEY_ALREADY_REGISTERED) => Status::InUse,
            Err(code) => Status::Failed(code),
        }
    }

    /// Its name in the output.
    pub fn name(&self) -> &'static str {
        match self {
            Status::Registered => "registered",
            Status::InUse => "in_use",
            Status::Reserved => "reserved",
            Status::Failed(_) => "failed",
        }
    }

    /// Whether the chord can't be Kairo's here: in use or reserved. A failure is the probe's
    /// problem, not a clash.
    pub fn clashes(&self) -> bool {
        matches!(self, Status::InUse | Status::Reserved)
    }
}

/// An HRESULT as the output shows it: `0x` and 8 upper-case hex digits.
pub fn hresult_text(code: i32) -> String {
    format!("0x{:08X}", code as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_plans_chords() {
        let shown: Vec<(&str, String)> = DEFAULTS
            .iter()
            .map(|b| (b.name, b.chord.to_string()))
            .collect();
        assert_eq!(
            shown,
            [
                ("clip_30s", "Alt+F8".to_owned()),
                ("clip_2min", "Alt+Shift+F8".to_owned()),
                ("screenshot", "Alt+F6".to_owned()),
            ]
        );
        for (i, binding) in DEFAULTS.iter().enumerate() {
            // An application's ids are 0 to 0xBFFF; each binding has its own, and its own chord.
            assert!((1..=0xBFFF).contains(&binding.id), "{binding:?}");
            assert!(!binding.chord.reserved(), "{binding:?}");
            for other in &DEFAULTS[i + 1..] {
                assert_ne!(binding.id, other.id);
                assert_ne!(binding.chord, other.chord);
                assert_ne!(binding.name, other.name);
            }
            assert_eq!(by_id(binding.id as usize), Some(binding));
        }
        assert_eq!(by_id(0), None);
        assert_eq!(by_id(4), None);
        // Alt is 1 and Shift 4; MOD_NOREPEAT is added when registering.
        assert_eq!(DEFAULTS[0].chord.modifier_flags(), 0x1);
        assert_eq!(DEFAULTS[1].chord.modifier_flags(), 0x5);
        assert_eq!(flags::NOREPEAT, 0x4000);
    }

    #[test]
    fn chords_show_win_ctrl_alt_shift_then_the_key() {
        let all = Mods {
            win: true,
            ctrl: true,
            alt: true,
            shift: true,
        };
        assert_eq!(Chord::new(all, vk::F1).to_string(), "Win+Ctrl+Alt+Shift+F1");
        assert_eq!(Chord::new(all, vk::F1).modifier_flags(), 0xF);
        assert_eq!(Chord::new(Mods::NONE, 0x53).to_string(), "S");
        assert_eq!(Chord::new(Mods::NONE, 0xBA).to_string(), "0xBA");
        let named = [
            (0x41, "A"),
            (0x5A, "Z"),
            (0x30, "0"),
            (0x39, "9"),
            (0x60, "Num0"),
            (0x69, "Num9"),
            (vk::F1, "F1"),
            (vk::F24, "F24"),
            (0x26, "Up"),
            (0x22, "PageDown"),
            (0x2C, "PrintScreen"),
        ];
        for (code, name) in named {
            assert_eq!(key_name(code).as_deref(), Some(name));
        }
        for code in [0x00, 0x01, 0x10, 0x11, 0x12, 0x5B, 0x6A, 0x88, 0xBA, 0xFF] {
            assert_eq!(key_name(code), None, "{code:#x}");
        }
    }

    #[test]
    fn every_named_chord_reads_back() {
        let mods = [
            Mods::NONE,
            Mods::ALT,
            Mods::ALT_SHIFT,
            Mods {
                ctrl: true,
                shift: true,
                ..Mods::NONE
            },
            Mods {
                win: true,
                ctrl: true,
                alt: true,
                shift: true,
            },
        ];
        for code in 0..=0xFF_u16 {
            if key_name(code).is_none() {
                continue;
            }
            for mods in mods {
                let chord = Chord::new(mods, code);
                assert_eq!(Chord::parse(&chord.to_string()), Some(chord), "{chord}");
            }
        }
    }

    #[test]
    fn reads_amds_form_and_other_spellings() {
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            ..Mods::NONE
        };
        for (text, chord) in [
            ("Ctrl+Shift,S", Chord::new(ctrl_shift, 0x53)),
            ("Alt,R", Chord::new(Mods::ALT, 0x52)),
            ("Ctrl+Shift+O", Chord::new(ctrl_shift, 0x4F)),
            (" alt + SHIFT , f8 ", Chord::new(Mods::ALT_SHIFT, vk::F8)),
            ("Shift+Alt,F8", Chord::new(Mods::ALT_SHIFT, vk::F8)),
            ("Alt+Alt,F8", Chord::new(Mods::ALT, vk::F8)),
            (
                "Ctrl+Alt,VK_UP",
                Chord::new(
                    Mods {
                        ctrl: true,
                        alt: true,
                        ..Mods::NONE
                    },
                    0x26,
                ),
            ),
            ("Alt,VK_F8", Chord::new(Mods::ALT, vk::F8)),
            ("alt+shift, vk_f8", Chord::new(Mods::ALT_SHIFT, vk::F8)),
            ("Alt,VK_S", Chord::new(Mods::ALT, 0x53)),
            ("Alt,VK_NUMPAD5", Chord::new(Mods::ALT, 0x65)),
            ("Alt,VK_PRIOR", Chord::new(Mods::ALT, 0x21)),
            ("VK_OEM_3", Chord::new(Mods::NONE, 0xC0)),
            (
                "Control+Alt,Up Arrow",
                Chord::new(
                    Mods {
                        ctrl: true,
                        alt: true,
                        ..Mods::NONE
                    },
                    0x26,
                ),
            ),
            ("F8", Chord::new(Mods::NONE, vk::F8)),
            (",F8", Chord::new(Mods::NONE, vk::F8)),
            (
                "Ctrl,Page_Up",
                Chord::new(
                    Mods {
                        ctrl: true,
                        ..Mods::NONE
                    },
                    0x21,
                ),
            ),
            ("Alt,Escape", Chord::new(Mods::ALT, 0x1B)),
            ("Alt,Numpad5", Chord::new(Mods::ALT, 0x65)),
            ("Alt,num0", Chord::new(Mods::ALT, 0x60)),
            (
                "Win+Alt,G",
                Chord::new(
                    Mods {
                        win: true,
                        alt: true,
                        ..Mods::NONE
                    },
                    0x47,
                ),
            ),
        ] {
            assert_eq!(Chord::parse(text), Some(chord), "{text:?}");
        }
        for text in [
            "",
            "  ",
            "Ctrl+",
            "Ctrl,",
            "Ctrl+Shift",
            "Ctrl++",
            "Ctrl+Shift,,",
            "+S",
            "Hyper,S",
            "Ctrl,Mouse4",
            "Ctrl,SS",
            "Alt,F0",
            "Alt,F25",
            "Alt,F08",
            "Alt,F+8",
            "Alt,Num10",
            "Alt,é",
            "Ctrl Shift,S",
            // Windows' names only as Windows writes them, and only after VK_.
            "Alt,VK_",
            "Alt,VK_VK_UP",
            "Alt,VK_NOSUCHKEY",
            "Alt,VKUP",
            "Alt,Prior",
            "Alt,OEM_3",
            "Alt,VK_XBUTTON1",
        ] {
            assert_eq!(Chord::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn f12_and_the_windows_key_are_reserved() {
        assert!(Chord::new(Mods::NONE, vk::F12).reserved());
        assert!(Chord::new(Mods::ALT, vk::F12).reserved());
        assert!(
            Chord::new(
                Mods {
                    win: true,
                    ..Mods::NONE
                },
                0x58
            )
            .reserved()
        );
        assert!(!Chord::new(Mods::ALT, vk::F8).reserved());
        assert!(!Chord::new(Mods::ALT, 0x7A).reserved());
    }

    #[test]
    fn registration_results_map_to_statuses() {
        assert_eq!(Status::of(Ok(())), Status::Registered);
        assert_eq!(Status::of(Err(HOTKEY_ALREADY_REGISTERED)), Status::InUse);
        // ERROR_ACCESS_DENIED as an HRESULT.
        let denied = 0x8007_0005_u32 as i32;
        assert_eq!(Status::of(Err(denied)), Status::Failed(denied));
        // Win32 error 1409 itself is not an HRESULT; only the HRESULT means "in use".
        assert_eq!(Status::of(Err(1_409)), Status::Failed(1_409));
        let names: Vec<&str> = [
            Status::Registered,
            Status::InUse,
            Status::Reserved,
            Status::Failed(denied),
        ]
        .iter()
        .map(Status::name)
        .collect();
        assert_eq!(names, ["registered", "in_use", "reserved", "failed"]);
        assert!(Status::InUse.clashes() && Status::Reserved.clashes());
        assert!(!Status::Registered.clashes() && !Status::Failed(denied).clashes());
        assert_eq!(hresult_text(denied), "0x80070005");
        assert_eq!(hresult_text(HOTKEY_ALREADY_REGISTERED), "0x80070581");
    }
}
