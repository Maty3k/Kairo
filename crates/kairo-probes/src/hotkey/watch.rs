// SPDX-License-Identifier: GPL-3.0-or-later
//! The watch's bookkeeping (cookbook §7.2; PLAN §2.5), pure so it is tested everywhere: the
//! foreground window's elevation and its cache, the side buttons' presses from the 8 ms poll,
//! the rule that ignores them while a Kairo window is in front, the tally the last line
//! reports, and the run's clock.

use std::collections::HashMap;

use kairo_core::timeline::HNS_PER_SECOND;

use super::binding::{Binding, DEFAULTS, vk};

/// The side buttons' poll period in ms (cookbook §7.2; PLAN §2.5).
pub const POLL_MS: u32 = 8;
/// The longest wait between two looks at the clock and standard input, in ms.
pub const MAX_WAIT_MS: u32 = 250;

/// A process's elevation, from its token (`TokenElevation`). PLAN §2.5 counts a press with an
/// elevated or unknown foreground as unmeasured, never as a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Elevation {
    /// Its token is elevated.
    Elevated,
    /// Its token isn't elevated.
    NotElevated,
    /// Unknown: no foreground window, or Windows refused the query (access denied is unknown,
    /// never elevated).
    Unknown,
}

impl Elevation {
    /// Its name in the output.
    pub fn name(self) -> &'static str {
        match self {
            Elevation::Elevated => "elevated",
            Elevation::NotElevated => "not_elevated",
            Elevation::Unknown => "unknown",
        }
    }

    /// The elevation `TOKEN_ELEVATION.TokenIsElevated` says.
    pub fn of_token(is_elevated: u32) -> Elevation {
        if is_elevated == 0 {
            Elevation::NotElevated
        } else {
            Elevation::Elevated
        }
    }
}

/// How many foreground processes the cache holds before it starts over.
const CACHE_LIMIT: usize = 256;

/// The foreground processes' elevations, asked once each (cookbook §7.2: "Cache per PID"). The
/// key is the process id with the id of the thread that made the window, so a process id that
/// Windows hands to a new process, as it soon does, isn't taken for the old one. Only an
/// answer is kept: an unknown one is asked again at the next press.
#[derive(Debug, Default)]
pub struct ElevationCache {
    known: HashMap<(u32, u32), Elevation>,
}

impl ElevationCache {
    /// The elevation of process `pid`, whose thread `thread` made the foreground window, from
    /// the cache or from `query`.
    pub fn get(&mut self, pid: u32, thread: u32, query: impl FnOnce() -> Elevation) -> Elevation {
        if let Some(&known) = self.known.get(&(pid, thread)) {
            return known;
        }
        let elevation = query();
        if elevation != Elevation::Unknown {
            if self.known.len() >= CACHE_LIMIT {
                self.known.clear();
            }
            self.known.insert((pid, thread), elevation);
        }
        elevation
    }
}

/// A mouse side button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// `VK_XBUTTON1`, usually "back".
    X1,
    /// `VK_XBUTTON2`, usually "forward".
    X2,
}

impl Side {
    /// Both, in order.
    pub const BOTH: [Side; 2] = [Side::X1, Side::X2];

    /// Its name in the output.
    pub fn name(self) -> &'static str {
        match self {
            Side::X1 => "xbutton1",
            Side::X2 => "xbutton2",
        }
    }

    /// Its virtual-key code: the only two codes the probe ever reads the state of.
    pub fn vk(self) -> u16 {
        match self {
            Side::X1 => vk::XBUTTON1,
            Side::X2 => vk::XBUTTON2,
        }
    }

    fn index(self) -> usize {
        match self {
            Side::X1 => 0,
            Side::X2 => 1,
        }
    }
}

/// Turns the side buttons' state at each poll into presses: a button is pressed when it is down
/// at a poll and was up at the one before. A button already down at the first poll isn't a
/// press, and holding one down is one press.
#[derive(Debug, Default)]
pub struct Presses {
    last: Option<[bool; 2]>,
}

impl Presses {
    /// The buttons pressed since the last poll, given which are `down` now (in [`Side::BOTH`]'s
    /// order).
    pub fn update(&mut self, down: [bool; 2]) -> Vec<Side> {
        let pressed = match self.last {
            None => Vec::new(),
            Some(last) => Side::BOTH
                .into_iter()
                .filter(|side| down[side.index()] && !last[side.index()])
                .collect(),
        };
        self.last = Some(down);
        pressed
    }
}

/// What the class names of Kairo's windows start with: `KairoTestbed`, `KairoLoadgen`,
/// `KairoCover`, `KairoHelloWindow` and the probe's own `KairoHotkeyProbe`.
pub const KAIRO_CLASS_PREFIX: &str = "Kairo";

/// Whether the foreground window is a Kairo window, so a side button press is Kairo's own (the
/// engine ignores them then, PLAN §2.5): the window belongs to this process, or its class name
/// starts with [`KAIRO_CLASS_PREFIX`] in any case (class names are case-insensitive). The class
/// name is only compared, never kept.
pub fn is_kairo_window(class: &str, pid: u32, own_pid: u32) -> bool {
    pid == own_pid
        || class
            .get(..KAIRO_CLASS_PREFIX.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(KAIRO_CLASS_PREFIX))
}

/// The presses a watch saw, for its last line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Each default binding's presses, in [`DEFAULTS`]' order.
    pub hotkeys: [u32; DEFAULTS.len()],
    /// Each side button's presses, in [`Side::BOTH`]'s order.
    pub side: [u32; 2],
    /// Side button presses ignored because a Kairo window was in front.
    pub ignored: u32,
    /// Presses logged with an elevated foreground.
    pub elevated: u32,
    /// Presses logged with an unknown foreground.
    pub unknown: u32,
}

impl Tally {
    /// Counts a press of `binding` with `foreground` in front.
    pub fn hotkey(&mut self, binding: &Binding, foreground: Elevation) {
        if let Some(i) = DEFAULTS.iter().position(|b| b.name == binding.name) {
            self.hotkeys[i] += 1;
        }
        self.foreground(foreground);
    }

    /// Counts a press of `side` with `foreground` in front.
    pub fn side(&mut self, side: Side, foreground: Elevation) {
        self.side[side.index()] += 1;
        self.foreground(foreground);
    }

    fn foreground(&mut self, foreground: Elevation) {
        match foreground {
            Elevation::Elevated => self.elevated += 1,
            Elevation::Unknown => self.unknown += 1,
            Elevation::NotElevated => {}
        }
    }
}

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// `check` is done.
    Checked,
    /// `watch` reached `--seconds`.
    Seconds,
    /// Standard input ended (`--stop-on-stdin-eof`).
    Stdin,
    /// The probe failed.
    Error,
}

impl End {
    /// Its name in the output.
    pub fn name(self) -> &'static str {
        match self {
            End::Checked => "checked",
            End::Seconds => "seconds",
            End::Stdin => "stdin",
            End::Error => "error",
        }
    }
}

/// When a watch that started at QPC time `start_hns` ends, in 100 ns.
pub fn until_hns(start_hns: i64, seconds: u32) -> i64 {
    start_hns.saturating_add(i64::from(seconds).saturating_mul(HNS_PER_SECOND))
}

/// How long to wait at most, in ms, at QPC time `now_hns` before `until_hns`: the time left,
/// rounded up, at least 1 ms and at most [`MAX_WAIT_MS`], so standard input's end is seen soon.
pub fn wait_ms(now_hns: i64, until_hns: i64) -> u32 {
    let left_hns = u64::try_from(until_hns.saturating_sub(now_hns)).unwrap_or(0);
    u32::try_from(left_hns.div_ceil(10_000)).map_or(MAX_WAIT_MS, |ms| ms.clamp(1, MAX_WAIT_MS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevations_and_their_names() {
        assert_eq!(Elevation::of_token(0), Elevation::NotElevated);
        assert_eq!(Elevation::of_token(1), Elevation::Elevated);
        let names: Vec<&str> = [
            Elevation::Elevated,
            Elevation::NotElevated,
            Elevation::Unknown,
        ]
        .into_iter()
        .map(Elevation::name)
        .collect();
        assert_eq!(names, ["elevated", "not_elevated", "unknown"]);
    }

    #[test]
    fn the_cache_asks_once_per_process_and_window_thread_and_never_keeps_unknown() {
        let mut cache = ElevationCache::default();
        let asked = std::cell::Cell::new(0);
        let ask = |cache: &mut ElevationCache, pid, thread, answer| {
            cache.get(pid, thread, || {
                asked.set(asked.get() + 1);
                answer
            })
        };
        assert_eq!(
            ask(&mut cache, 10, 11, Elevation::Elevated),
            Elevation::Elevated
        );
        // Asked again, the answer comes from the cache, even if the process would now say
        // otherwise.
        assert_eq!(
            ask(&mut cache, 10, 11, Elevation::NotElevated),
            Elevation::Elevated
        );
        // The same process id with another window thread: a new process, asked anew.
        assert_eq!(
            ask(&mut cache, 10, 99, Elevation::NotElevated),
            Elevation::NotElevated
        );
        // Unknown is asked again each time.
        assert_eq!(
            ask(&mut cache, 20, 21, Elevation::Unknown),
            Elevation::Unknown
        );
        assert_eq!(
            ask(&mut cache, 20, 21, Elevation::NotElevated),
            Elevation::NotElevated
        );
        assert_eq!(
            ask(&mut cache, 20, 21, Elevation::Elevated),
            Elevation::NotElevated
        );
        assert_eq!(asked.get(), 4);
        // It starts over when full.
        for pid in 0..2_000 {
            ask(&mut cache, 1_000 + pid, 1, Elevation::NotElevated);
        }
        assert!(cache.known.len() <= CACHE_LIMIT);
    }

    #[test]
    fn a_press_is_a_button_going_down() {
        let mut presses = Presses::default();
        // Held at the first poll: not a press.
        assert!(presses.update([true, false]).is_empty());
        assert!(presses.update([true, false]).is_empty());
        assert!(presses.update([false, false]).is_empty());
        assert_eq!(presses.update([true, false]), [Side::X1]);
        // Held: still one press.
        assert!(presses.update([true, false]).is_empty());
        assert_eq!(presses.update([true, true]), [Side::X2]);
        assert!(presses.update([false, false]).is_empty());
        assert_eq!(presses.update([true, true]), [Side::X1, Side::X2]);
        let mut fresh = Presses::default();
        assert!(fresh.update([false, false]).is_empty());
        assert_eq!(fresh.update([false, true]), [Side::X2]);
        assert_eq!(Side::BOTH.map(Side::name), ["xbutton1", "xbutton2"]);
        assert_eq!(Side::BOTH.map(Side::vk), [vk::XBUTTON1, vk::XBUTTON2]);
    }

    #[test]
    fn kairo_windows_are_this_processs_or_named_kairo() {
        let own = 4_242;
        for class in [
            "KairoTestbed",
            "KairoLoadgen",
            "KairoCover",
            "KAIROTESTBED",
            "kairo",
        ] {
            assert!(is_kairo_window(class, 1, own), "{class}");
        }
        for class in [
            "",
            "Kair",
            "Chrome_WidgetWin_1",
            "UnrealWindow",
            "ConsoleWindowClass",
        ] {
            assert!(!is_kairo_window(class, 1, own), "{class}");
        }
        assert!(is_kairo_window("Notepad", own, own));
        // A class name that isn't ASCII at the prefix's end is simply not Kairo's.
        assert!(!is_kairo_window("Kair\u{e9}", 1, own));
    }

    #[test]
    fn the_tally_counts_presses_by_key_and_foreground() {
        let mut tally = Tally::default();
        tally.hotkey(&DEFAULTS[0], Elevation::NotElevated);
        tally.hotkey(&DEFAULTS[0], Elevation::Elevated);
        tally.hotkey(&DEFAULTS[2], Elevation::Unknown);
        tally.side(Side::X2, Elevation::NotElevated);
        tally.ignored += 1;
        assert_eq!(
            tally,
            Tally {
                hotkeys: [2, 0, 1],
                side: [0, 1],
                ignored: 1,
                elevated: 1,
                unknown: 1,
            }
        );
        let names: Vec<&str> = [End::Checked, End::Seconds, End::Stdin, End::Error]
            .into_iter()
            .map(End::name)
            .collect();
        assert_eq!(names, ["checked", "seconds", "stdin", "error"]);
    }

    #[test]
    fn the_clock() {
        assert_eq!(until_hns(5, 2), 5 + 2 * HNS_PER_SECOND);
        assert_eq!(until_hns(i64::MAX - 1, 10), i64::MAX);
        assert_eq!(wait_ms(0, 10_000_000), MAX_WAIT_MS);
        assert_eq!(wait_ms(0, 50_000), 5);
        assert_eq!(wait_ms(0, 50_001), 6);
        assert_eq!(wait_ms(0, 1), 1);
        assert_eq!(wait_ms(10, 0), 1);
        assert_eq!(wait_ms(i64::MIN, i64::MAX), MAX_WAIT_MS);
        assert_eq!(POLL_MS, 8);
    }
}
