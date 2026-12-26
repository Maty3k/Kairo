// SPDX-License-Identifier: GPL-3.0-or-later
//! The probe's output (M1, Formats): one JSON object per line on standard output, which
//! `kairo-devrun` keeps as the job's `.out.log`, each written in one piece so a run stopped
//! midway leaves whole lines. A line's first key says what it is, and its keys keep the order
//! written here. Times are QPC in 100 ns (`qpc_hns`), as in the testbed's log.
//!
//! 1. The header ([`header()`]): `{"kairo_hotkey_probe":1,"mode":"check"|"watch",
//!    "elevation":…}`, the probe's own elevation, plus `seconds` and `poll_ms` for a watch.
//! 2. One line per default ([`binding()`]): `{"binding":"clip_30s","chord":"Alt+F8",
//!    "key_name":"F8","status":"registered"|"in_use"|"reserved"|"failed"}`, with `error` (an
//!    HRESULT) when it failed. `key_name` is the keyboard layout's name for the key, or null.
//! 3. AMD's lines ([`amd()`]): `{"amd":"absent"|"unreadable"|"read","hklm_dvr":…,"hkcu_dvr":…,
//!    "hkcu_cn":…,"hotkeys":n,"unset":n,"unknown":n,"clashes":n,"disabled":true|false|null}`, each
//!    key `absent`, `read` or, when it couldn't be read, its HRESULT; then one
//!    `{"amd_hotkey":NAME,"key":"hklm_dvr"|"hkcu_dvr"|"hkcu_cn",…}` per hotkey, by name: `chord`
//!    (null when unset), `button` (a mouse button), or `unknown` (its registry type) with `chars`
//!    and `text` (plain text or null), `value` (a number) or `bytes` (a size); and `clash` naming
//!    the default binding it clashes with.
//! 4. A watch's start ([`watch_start()`]), `{"watch":"start","qpc_hns":…,"until_hns":…}`, then
//!    one line per press ([`hotkey_press()`], [`side_press()`]): `{"press":"clip_30s",
//!    "chord":"Alt+F8","qpc_hns":…,"foreground":"elevated"|"not_elevated"|"unknown"}` or
//!    `{"press":"xbutton1","qpc_hns":…,"foreground":…}`.
//! 5. The last line ([`end()`]): `{"end":"checked"|"seconds"|"stdin"|"error","registered":n,
//!    "clashes":n,…,"exit":n}`, with a watch's `presses` (per binding and button), `ignored`,
//!    `elevated` and `unknown` counts.
//!
//! Nothing here names a window, a process, a file or a person: the strings are the probe's own
//! words, chords, HRESULTs, plain AMD value names ([`shown_name`]) and plain texts.

use serde_json::Value as Json;

use super::amd::{self, Hotkey, Key, Report, State, Unknown, Value, shown_name};
use super::binding::{Binding, DEFAULTS, Status, hresult_text};
use super::cli::exit;
use super::watch::{Elevation, End, POLL_MS, Side, Tally};

/// The format's version: the header's `kairo_hotkey_probe`.
pub const FORMAT: u32 = 1;

/// The longest `key_name` shown.
const MAX_KEY_NAME: usize = 32;

/// The layout's name for a key when it may show: 1 to [`MAX_KEY_NAME`] letters, digits and
/// spaces in any script (`F8`, `Num 8`, `Échap`), so nothing but a key's name passes.
fn shown_key_name(name: &str) -> Option<&str> {
    let plain = !name.is_empty()
        && name.chars().count() <= MAX_KEY_NAME
        && name.chars().all(|c| c.is_alphanumeric() || c == ' ');
    plain.then_some(name)
}

/// One line, its keys in the order they are added.
struct Line(String);

impl Line {
    fn new(key: &str, value: impl Into<Json>) -> Line {
        let mut line = Line(String::from("{"));
        line.push(key, value.into());
        line
    }

    fn with(mut self, key: &str, value: impl Into<Json>) -> Line {
        self.0.push(',');
        self.push(key, value.into());
        self
    }

    fn push(&mut self, key: &str, value: Json) {
        self.0.push_str(&Json::from(key).to_string());
        self.0.push(':');
        self.0.push_str(&value.to_string());
    }

    fn end(mut self) -> String {
        self.0.push_str("}\n");
        self.0
    }
}

/// The first line. `watch` is the watch's `--seconds`, `None` for `check`; `own` is the probe's
/// own elevation (it should run unelevated, like the engine).
pub fn header(watch: Option<u32>, own: Elevation) -> String {
    let mode = if watch.is_some() { "watch" } else { "check" };
    let line = Line::new("kairo_hotkey_probe", FORMAT)
        .with("mode", mode)
        .with("elevation", own.name());
    match watch {
        Some(seconds) => line.with("seconds", seconds).with("poll_ms", POLL_MS),
        None => line,
    }
    .end()
}

/// A default binding's line: its chord, the layout's name for its key and its status.
pub fn binding(binding: &Binding, status: Status, key_name: Option<&str>) -> String {
    let line = Line::new("binding", binding.name)
        .with("chord", binding.chord.to_string())
        .with("key_name", key_name.and_then(shown_key_name))
        .with("status", status.name());
    match status {
        Status::Failed(code) => line.with("error", hresult_text(code)),
        _ => line,
    }
    .end()
}

/// AMD's lines: the summary, then each hotkey value.
pub fn amd(report: &Report) -> Vec<String> {
    let state = match report.state() {
        State::Absent => "absent",
        State::Unreadable(_) => "unreadable",
        State::Read => "read",
    };
    let mut summary = Line::new("amd", state);
    for (key, state) in Key::ALL.iter().zip(report.keys) {
        let state = match state {
            State::Absent => "absent".to_owned(),
            State::Unreadable(code) => hresult_text(code),
            State::Read => "read".to_owned(),
        };
        summary = summary.with(key.name(), state);
    }
    let summary = summary
        .with("hotkeys", report.hotkeys.len())
        .with("unset", report.unset())
        .with("unknown", report.unknown())
        .with("clashes", report.clashes())
        .with("disabled", report.disabled);
    let mut lines = vec![summary.end()];
    lines.extend(report.hotkeys.iter().map(amd_hotkey));
    lines
}

/// One of AMD's hotkey values.
fn amd_hotkey(hotkey: &Hotkey) -> String {
    let line = Line::new("amd_hotkey", shown_name(&hotkey.name)).with("key", hotkey.key.name());
    let line = match &hotkey.value {
        Value::Chord(chord) => line.with("chord", chord.to_string()),
        Value::Button(button) => line.with("button", button.clone()),
        Value::Unset => line.with("chord", Json::Null),
        Value::Unknown(Unknown::Text { kind, chars, plain }) => line
            .with("unknown", amd::kind::name(*kind))
            .with("chars", *chars)
            .with("text", plain.clone()),
        Value::Unknown(Unknown::Number { kind, value }) => line
            .with("unknown", amd::kind::name(*kind))
            .with("value", *value),
        Value::Unknown(Unknown::Bytes { kind, len }) => line
            .with("unknown", amd::kind::name(*kind))
            .with("bytes", *len),
    };
    match hotkey.clash {
        Some(binding) => line.with("clash", binding.name),
        None => line,
    }
    .end()
}

/// A watch's start: its QPC time and when it ends.
pub fn watch_start(start_hns: i64, until_hns: i64) -> String {
    Line::new("watch", "start")
        .with("qpc_hns", start_hns)
        .with("until_hns", until_hns)
        .end()
}

/// A `WM_HOTKEY` for `binding`, read at `t_hns`, with `foreground` in front.
pub fn hotkey_press(binding: &Binding, t_hns: i64, foreground: Elevation) -> String {
    Line::new("press", binding.name)
        .with("chord", binding.chord.to_string())
        .with("qpc_hns", t_hns)
        .with("foreground", foreground.name())
        .end()
}

/// A side button pressed, seen by the poll at `t_hns`, with `foreground` in front.
pub fn side_press(side: Side, t_hns: i64, foreground: Elevation) -> String {
    Line::new("press", side.name())
        .with("qpc_hns", t_hns)
        .with("foreground", foreground.name())
        .end()
}

/// The last line: why the run ended, how many defaults were registered, how many clashes it
/// found, a watch's tally, and the exit code.
pub fn end(why: End, registered: usize, clashes: usize, tally: Option<&Tally>, code: u8) -> String {
    let mut line = Line::new("end", why.name())
        .with("registered", registered)
        .with("clashes", clashes);
    if let Some(tally) = tally {
        let mut presses = serde_json::Map::new();
        for (binding, count) in DEFAULTS.iter().zip(tally.hotkeys) {
            presses.insert(binding.name.to_owned(), count.into());
        }
        for (side, count) in Side::BOTH.into_iter().zip(tally.side) {
            presses.insert(side.name().to_owned(), count.into());
        }
        line = line
            .with("presses", presses)
            .with("ignored", tally.ignored)
            .with("elevated", tally.elevated)
            .with("unknown", tally.unknown);
    }
    line.with("exit", code).end()
}

/// The defaults registered.
pub fn registered(statuses: &[Status]) -> usize {
    statuses
        .iter()
        .filter(|s| **s == Status::Registered)
        .count()
}

/// The clashes found: defaults in use or reserved, and AMD's hotkeys on a default chord.
pub fn clashes(statuses: &[Status], amd: &Report) -> usize {
    statuses.iter().filter(|s| s.clashes()).count() + amd.clashes()
}

/// The exit code of a check ([`exit`]): failed if a registration failed otherwise, a clash if
/// a default is in use or reserved or one of AMD's hotkeys is on it, AMD unknown if AMD's
/// hotkeys couldn't all be judged, otherwise ok.
pub fn verdict(statuses: &[Status], amd: &Report) -> u8 {
    if statuses.iter().any(|s| matches!(s, Status::Failed(_))) {
        exit::FAILED
    } else if clashes(statuses, amd) > 0 {
        exit::CLASH
    } else if !amd.judged() {
        exit::AMD_UNKNOWN
    } else {
        exit::OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::amd::{RawValue, Read, judge, kind};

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

    /// A line as JSON, after checking it is one whole line.
    fn parsed(line: &str) -> serde_json::Map<String, Json> {
        assert!(line.ends_with("}\n"), "{line:?}");
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        match serde_json::from_str(line) {
            Ok(Json::Object(map)) => map,
            other => panic!("{line:?}: {other:?}"),
        }
    }

    /// The line's keys, in the order written.
    fn keys(line: &str) -> Vec<String> {
        let map = parsed(line);
        let mut keys: Vec<(usize, String)> = map
            .keys()
            .map(|k| (line.find(&format!("\"{k}\":")).unwrap(), k.clone()))
            .collect();
        keys.sort();
        keys.into_iter().map(|(_, k)| k).collect()
    }

    const DENIED: i32 = 0x8007_0005_u32 as i32;
    const ABSENT: [Read; 3] = [Read::Absent, Read::Absent, Read::Absent];

    /// AMD's keys with `first` as the first and no other.
    fn only(first: Read) -> [Read; 3] {
        [first, Read::Absent, Read::Absent]
    }

    #[test]
    fn the_header_and_the_bindings() {
        assert_eq!(
            header(None, Elevation::NotElevated),
            "{\"kairo_hotkey_probe\":1,\"mode\":\"check\",\"elevation\":\"not_elevated\"}\n"
        );
        assert_eq!(
            header(Some(600), Elevation::Unknown),
            "{\"kairo_hotkey_probe\":1,\"mode\":\"watch\",\"elevation\":\"unknown\",\
             \"seconds\":600,\"poll_ms\":8}\n"
        );
        assert_eq!(
            binding(&DEFAULTS[1], Status::Registered, Some("F8")),
            "{\"binding\":\"clip_2min\",\"chord\":\"Alt+Shift+F8\",\"key_name\":\"F8\",\
             \"status\":\"registered\"}\n"
        );
        assert_eq!(
            binding(&DEFAULTS[2], Status::Failed(DENIED), None),
            "{\"binding\":\"screenshot\",\"chord\":\"Alt+F6\",\"key_name\":null,\
             \"status\":\"failed\",\"error\":\"0x80070005\"}\n"
        );
        let in_use = parsed(&binding(&DEFAULTS[0], Status::InUse, Some("F8")));
        assert_eq!(in_use["status"], "in_use");
        assert!(!in_use.contains_key("error"));
        // The layout's key name shows only when it is short and plain.
        let long = "F".repeat(MAX_KEY_NAME + 1);
        for name in ["", "F8\nx", long.as_str(), "C:\\x", "F8.exe", "Bild-Auf"] {
            let line = parsed(&binding(&DEFAULTS[0], Status::Registered, Some(name)));
            assert_eq!(line["key_name"], Json::Null, "{name:?}");
        }
        for name in ["Échap", "Num 8", "F8"] {
            let line = parsed(&binding(&DEFAULTS[0], Status::Registered, Some(name)));
            assert_eq!(line["key_name"], name);
        }
    }

    #[test]
    fn amds_lines() {
        assert_eq!(
            amd(&judge(ABSENT, None, &DEFAULTS)),
            [
                "{\"amd\":\"absent\",\"hklm_dvr\":\"absent\",\"hkcu_dvr\":\"absent\",\
                 \"hkcu_cn\":\"absent\",\"hotkeys\":0,\"unset\":0,\"unknown\":0,\"clashes\":0,\
                 \"disabled\":null}\n"
            ]
        );
        assert_eq!(
            amd(&judge(only(Read::Unreadable(DENIED)), Some(0), &DEFAULTS)),
            [
                "{\"amd\":\"unreadable\",\"hklm_dvr\":\"0x80070005\",\"hkcu_dvr\":\"absent\",\
                 \"hkcu_cn\":\"absent\",\"hotkeys\":0,\"unset\":0,\"unknown\":0,\"clashes\":0,\
                 \"disabled\":false}\n"
            ]
        );
        let binary = RawValue {
            name: "BlobHotkey".to_owned(),
            kind: kind::BINARY,
            data: vec![1, 2],
            size: 2,
        };
        let number = RawValue {
            name: "NumberHotkey".to_owned(),
            kind: kind::DWORD,
            data: 1_234_u32.to_le_bytes().to_vec(),
            size: 4,
        };
        let report = judge(
            [
                Read::Values(vec![
                    sz("SaveInstantReplayHotkey", "Ctrl+Shift,S"),
                    sz("ToggleRsHotkey", "Alt,R"),
                    sz("ToggleCameraHotkey", ""),
                    sz("MouseHotkey", "Ctrl,MOUSE_4"),
                    sz("PedalHotkey", "Ctrl+Pedal4"),
                    binary,
                ]),
                Read::Values(vec![sz("SaveInstantReplayHotkey", "Alt,F8")]),
                Read::Values(vec![number]),
            ],
            Some(1),
            &DEFAULTS,
        );
        assert_eq!(
            amd(&report),
            [
                "{\"amd\":\"read\",\"hklm_dvr\":\"read\",\"hkcu_dvr\":\"read\",\"hkcu_cn\":\"read\",\
                 \"hotkeys\":7,\"unset\":1,\"unknown\":3,\"clashes\":1,\"disabled\":true}\n",
                "{\"amd_hotkey\":\"BlobHotkey\",\"key\":\"hklm_dvr\",\"unknown\":\"reg_binary\",\
                 \"bytes\":2}\n",
                "{\"amd_hotkey\":\"MouseHotkey\",\"key\":\"hklm_dvr\",\"button\":\"Ctrl+MOUSE_4\"}\n",
                "{\"amd_hotkey\":\"NumberHotkey\",\"key\":\"hkcu_cn\",\"unknown\":\"reg_dword\",\
                 \"value\":1234}\n",
                "{\"amd_hotkey\":\"PedalHotkey\",\"key\":\"hklm_dvr\",\"unknown\":\"reg_sz\",\
                 \"chars\":11,\"text\":\"Ctrl+Pedal4\"}\n",
                "{\"amd_hotkey\":\"SaveInstantReplayHotkey\",\"key\":\"hkcu_dvr\",\
                 \"chord\":\"Alt+F8\",\"clash\":\"clip_30s\"}\n",
                "{\"amd_hotkey\":\"ToggleCameraHotkey\",\"key\":\"hklm_dvr\",\"chord\":null}\n",
                "{\"amd_hotkey\":\"ToggleRsHotkey\",\"key\":\"hklm_dvr\",\"chord\":\"Alt+R\"}\n",
            ]
        );
    }

    #[test]
    fn presses_and_the_end() {
        assert_eq!(
            watch_start(10, 20),
            "{\"watch\":\"start\",\"qpc_hns\":10,\"until_hns\":20}\n"
        );
        assert_eq!(
            hotkey_press(&DEFAULTS[0], 123_456_789, Elevation::Elevated),
            "{\"press\":\"clip_30s\",\"chord\":\"Alt+F8\",\"qpc_hns\":123456789,\
             \"foreground\":\"elevated\"}\n"
        );
        assert_eq!(
            side_press(Side::X2, 5, Elevation::NotElevated),
            "{\"press\":\"xbutton2\",\"qpc_hns\":5,\"foreground\":\"not_elevated\"}\n"
        );
        assert_eq!(
            end(End::Checked, 3, 0, None, exit::OK),
            "{\"end\":\"checked\",\"registered\":3,\"clashes\":0,\"exit\":0}\n"
        );
        let tally = Tally {
            hotkeys: [2, 0, 1],
            side: [0, 4],
            ignored: 1,
            elevated: 1,
            unknown: 0,
        };
        let line = end(End::Seconds, 2, 1, Some(&tally), exit::CLASH);
        assert_eq!(
            keys(&line),
            [
                "end",
                "registered",
                "clashes",
                "presses",
                "ignored",
                "elevated",
                "unknown",
                "exit"
            ]
        );
        let map = parsed(&line);
        assert_eq!(map["end"], "seconds");
        assert_eq!(
            map["presses"],
            serde_json::json!({
                "clip_30s": 2, "clip_2min": 0, "screenshot": 1, "xbutton1": 0, "xbutton2": 4
            })
        );
        assert_eq!(map["exit"], 3);
    }

    #[test]
    fn the_verdict_puts_failures_before_clashes_before_unknowns() {
        let ok = [Status::Registered; 3];
        let absent = judge(ABSENT, None, &DEFAULTS);
        let instant_replay = |text| {
            let values = vec![sz("SaveInstantReplayHotkey", text)];
            judge(only(Read::Values(values)), None, &DEFAULTS)
        };
        let clash = instant_replay("Alt,F6");
        let unknown = instant_replay("Ctrl,Pedal4");
        let unreadable = judge(only(Read::Unreadable(DENIED)), None, &DEFAULTS);
        assert_eq!(verdict(&ok, &absent), exit::OK);
        assert_eq!(verdict(&ok, &clash), exit::CLASH);
        assert_eq!(verdict(&ok, &unknown), exit::AMD_UNKNOWN);
        assert_eq!(verdict(&ok, &unreadable), exit::AMD_UNKNOWN);
        let in_use = [Status::Registered, Status::InUse, Status::Registered];
        assert_eq!(verdict(&in_use, &absent), exit::CLASH);
        assert_eq!(verdict(&in_use, &unknown), exit::CLASH);
        let reserved = [Status::Reserved, Status::Registered, Status::Registered];
        assert_eq!(verdict(&reserved, &absent), exit::CLASH);
        let failed = [Status::Registered, Status::InUse, Status::Failed(DENIED)];
        assert_eq!(verdict(&failed, &clash), exit::FAILED);
        assert_eq!(registered(&failed), 1);
        assert_eq!(clashes(&failed, &clash), 2);
        assert_eq!(clashes(&ok, &absent), 0);
    }

    #[test]
    fn no_line_names_a_window_a_process_a_file_or_a_person() {
        // Hostile AMD values: names and texts holding a path, an account, a program, an address.
        let report = judge(
            only(Read::Values(vec![
                sz("C:\\Users\\someone\\game.exe Hotkey", "Alt,F8"),
                sz("someone@example.com_Hotkey", "C:\\Users\\someone\\game.exe"),
                sz("S-1-5-21-1-2-3-1001Hotkey", "/home/someone/.config"),
                sz("SaveHotkey", "\\\\server\\share\\someone"),
                sz("Plain_Hotkey", "{12345678-1234-1234-1234-123456789012}"),
                // Values that aren't hotkeys say nothing at all, not even that they are there.
                sz("LastGame", "someone"),
                sz("someone", "example"),
            ])),
            None,
            &DEFAULTS,
        );
        let tally = Tally::default();
        let mut lines = vec![
            header(Some(5), Elevation::Elevated),
            header(None, Elevation::NotElevated),
            watch_start(1, 2),
            side_press(Side::X1, 3, Elevation::Unknown),
            end(End::Stdin, 3, 1, Some(&tally), exit::CLASH),
            end(End::Error, 0, 0, None, exit::FAILED),
        ];
        for b in &DEFAULTS {
            lines.push(binding(b, Status::Failed(DENIED), Some("C:\\someone")));
            lines.push(hotkey_press(b, 4, Elevation::NotElevated));
        }
        lines.extend(amd(&report));
        let allowed = [
            "kairo_hotkey_probe",
            "mode",
            "elevation",
            "seconds",
            "poll_ms",
            "binding",
            "chord",
            "key_name",
            "status",
            "error",
            "amd",
            "hotkeys",
            "unset",
            "unknown",
            "clashes",
            "disabled",
            "hklm_dvr",
            "hkcu_dvr",
            "hkcu_cn",
            "amd_hotkey",
            "key",
            "button",
            "chars",
            "text",
            "value",
            "bytes",
            "clash",
            "watch",
            "qpc_hns",
            "until_hns",
            "press",
            "foreground",
            "end",
            "registered",
            "presses",
            "ignored",
            "elevated",
            "exit",
        ];
        for line in &lines {
            for key in parsed(line).keys() {
                assert!(allowed.contains(&key.as_str()), "{key} in {line}");
            }
            for private in [
                "someone", "example", "\\", "/", ".exe", "@", "S-1-5", "12345678",
            ] {
                assert!(!line.contains(private), "{private} in {line}");
            }
        }
        // The hostile names show as their lengths; the clash still counts.
        assert!(lines.iter().any(|l| l.contains("\"<name len=32>\"")));
        assert_eq!((report.clashes(), report.hotkeys.len()), (1, 5));
    }
}
