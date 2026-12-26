// SPDX-License-Identifier: GPL-3.0-or-later
//! One run of `kairo-hotkey-probe` on Windows: `check` or `watch` ([`super::cli`]), tying the
//! Windows calls (`platform`) to the pure parts and writing [`super::lines`]' lines to standard
//! output as they happen. Errors go to standard error, naming no path. Everything runs on the
//! main thread, which made the window and owns its hotkeys: it stamps each `WM_HOTKEY` as it
//! takes it from the queue, and polls the side buttons when the timer fires; only the
//! `--stop-on-stdin-eof` watcher has a thread of its own (`kairo-window`'s).

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kairo_window::platform::{now_hns, opt_out_of_power_throttling};

use super::amd::{self, Report};
use super::binding::{self, DEFAULTS, Status};
use super::cli::{Watch, exit};
use super::lines;
use super::platform::{self, Foreground, Message, MessageWindow, PollTimer, Wake};
use super::watch::{Elevation, ElevationCache, End, POLL_MS, Presses, Tally, until_hns, wait_ms};

/// Writes one line to standard output in one write, flushed, so a run stopped midway (by
/// `kairo-devrun`'s time limit or the owner's input) leaves whole lines. A line that can't be
/// written is lost, and the run goes on.
fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

/// `check`: registers the defaults, reports them and AMD's hotkeys, and lets the chords go as
/// soon as their statuses are known. Returns the exit code.
pub fn check() -> u8 {
    emit(&lines::header(None, platform::own_elevation()));
    let statuses = match MessageWindow::new() {
        // The window, and the chords with it, go at the end of this arm.
        Ok(mut window) => register(&mut window),
        Err(why) => return window_failed(&why),
    };
    let amd = read_amd();
    let code = lines::verdict(&statuses, &amd);
    emit(&lines::end(
        End::Checked,
        lines::registered(&statuses),
        lines::clashes(&statuses, &amd),
        None,
        code,
    ));
    code
}

/// `watch`: what `check` does, then the hotkeys are kept and every press is logged until
/// `--seconds` or, with `--stop-on-stdin-eof`, the end of standard input. Returns the exit
/// code: `check`'s, unless the watch itself failed.
pub fn watch(watch: &Watch) -> u8 {
    emit(&lines::header(
        Some(watch.seconds),
        platform::own_elevation(),
    ));
    let mut window = match MessageWindow::new() {
        Ok(window) => window,
        Err(why) => return window_failed(&why),
    };
    let statuses = register(&mut window);
    let amd = read_amd();
    let (end, tally) = log_presses(watch);
    drop(window);
    let code = match end {
        End::Error => exit::FAILED,
        _ => lines::verdict(&statuses, &amd),
    };
    emit(&lines::end(
        end,
        lines::registered(&statuses),
        lines::clashes(&statuses, &amd),
        Some(&tally),
        code,
    ));
    code
}

/// The window couldn't be made: says so and ends the run (exit 4).
fn window_failed(why: &str) -> u8 {
    eprintln!("kairo-hotkey-probe: can't make its window: {why}");
    emit(&lines::end(End::Error, 0, 0, None, exit::FAILED));
    exit::FAILED
}

/// Registers each default on `window` and reports it.
fn register(window: &mut MessageWindow) -> Vec<Status> {
    DEFAULTS
        .iter()
        .map(|binding| {
            let status = window.register(binding.id, &binding.chord);
            let key_name = platform::key_name(binding.chord.vk);
            emit(&lines::binding(binding, status, key_name.as_deref()));
            status
        })
        .collect()
}

/// Reads and reports AMD's hotkeys.
fn read_amd() -> Report {
    let report = amd::judge(
        platform::read_amd_keys(),
        platform::amd_hotkeys_disabled(),
        &DEFAULTS,
    );
    for line in lines::amd(&report) {
        emit(&line);
    }
    report
}

/// The watch itself: logs every `WM_HOTKEY` and side button press until it ends.
fn log_presses(watch: &Watch) -> (End, Tally) {
    let mut tally = Tally::default();
    // The probe runs in the background while a game is in front: no EcoQoS, and no throttled
    // timer resolution (cookbook P16).
    opt_out_of_power_throttling();
    let stdin_eof = Arc::new(AtomicBool::new(false));
    if watch.stop_on_stdin_eof {
        kairo_window::stdin::watch_eof(Arc::clone(&stdin_eof));
    }
    let timer = match PollTimer::new(POLL_MS) {
        Ok(timer) => timer,
        Err(why) => {
            eprintln!("kairo-hotkey-probe: {why}");
            return (End::Error, tally);
        }
    };
    let start = now_hns();
    let until = until_hns(start, watch.seconds);
    emit(&lines::watch_start(start, until));
    let own_pid = std::process::id();
    let mut presses = Presses::default();
    let mut cache = ElevationCache::default();
    loop {
        while let Some(message) = platform::next_message() {
            log_hotkey(message, &mut tally, &mut cache);
        }
        let now = now_hns();
        if now >= until {
            return (End::Seconds, tally);
        }
        if stdin_eof.load(Ordering::Relaxed) {
            return (End::Stdin, tally);
        }
        match platform::wait(&timer, wait_ms(now, until)) {
            Wake::Timer => {
                let t_hns = now_hns();
                for side in presses.update(platform::side_buttons_down()) {
                    let foreground = platform::foreground();
                    if foreground.as_ref().is_some_and(|f| f.is_kairo(own_pid)) {
                        tally.ignored += 1;
                        continue;
                    }
                    let foreground = elevation(foreground.as_ref(), &mut cache);
                    tally.side(side, foreground);
                    emit(&lines::side_press(side, t_hns, foreground));
                }
            }
            Wake::Message | Wake::Timeout => {}
            Wake::Failed => {
                eprintln!(
                    "kairo-hotkey-probe: the wait failed: {}",
                    std::io::Error::last_os_error()
                );
                return (End::Error, tally);
            }
        }
    }
}

/// Counts and logs `message` when it is the `WM_HOTKEY` of a default binding.
fn log_hotkey(message: Message, tally: &mut Tally, cache: &mut ElevationCache) {
    if let Some(binding) = message.hotkey.and_then(binding::by_id) {
        let foreground = elevation(platform::foreground().as_ref(), cache);
        tally.hotkey(binding, foreground);
        emit(&lines::hotkey_press(binding, message.t_hns, foreground));
    }
}

/// The foreground window's elevation, cached per process and window thread; unknown when
/// nothing is in front.
fn elevation(foreground: Option<&Foreground>, cache: &mut ElevationCache) -> Elevation {
    match foreground {
        None => Elevation::Unknown,
        Some(window) => cache.get(window.pid, window.thread, || {
            platform::elevation_of(window.pid)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As platform's tests: a refusal is reported, or fails on CI's desktop.
    fn skip(why: &str) {
        let on_ci_desktop = std::env::var_os("KAIRO_CI_DESKTOP").is_some();
        assert!(!on_ci_desktop, "KAIRO_CI_DESKTOP is set: {why}");
        eprintln!("{why}: reported, not failed");
    }

    // One test registers the defaults, so no other test holds them meanwhile.
    #[test]
    fn a_check_and_a_one_second_watch_run_here() {
        // A runner has no AMD Software and nothing else that takes a default; another PC may.
        let code = check();
        if code != exit::OK {
            return skip(&format!("check gave {code}"));
        }
        let start = std::time::Instant::now();
        let watched = watch(&Watch {
            seconds: 1,
            stop_on_stdin_eof: false,
        });
        assert_eq!(watched, code, "watch");
        let took = start.elapsed();
        assert!(took.as_millis() >= 1_000 && took.as_secs() < 10, "{took:?}");
    }

    // The house rules let nothing post a WM_HOTKEY, not even to its own window.
    #[test]
    fn each_hotkey_message_counts_once() {
        let (mut tally, mut cache) = (Tally::default(), ElevationCache::default());
        // Alt+F8, Alt+F6 and Alt+F8 again, then an id that is no binding's and another message.
        for hotkey in [Some(1), Some(3), Some(1), Some(99), None] {
            let t_hns = now_hns();
            log_hotkey(Message { hotkey, t_hns }, &mut tally, &mut cache);
        }
        assert_eq!(tally.hotkeys, [2, 0, 1]);
        assert_eq!((tally.side, tally.ignored), ([0, 0], 0));
    }
}
