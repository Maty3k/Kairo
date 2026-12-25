// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-devrun.exe` on a real desktop: jobs run in `C:\kairo` while programs start and windows
//! come up around them.
//!
//! Only on Windows CI's desktop (`KAIRO_CI_DESKTOP`), one test at a time. They cover the screen and
//! start a program under a game's name, which nobody wants on a PC they are using.

#![cfg(windows)]
#![deny(unsafe_code)]
// clippy.toml allows these in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(unsafe_code)]
mod platform;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::job::{ABORT_EXIT_CODE, Covers, EndReason, JobResult};
use kairo_core::layout::Layout;
use kairo_core::time;
use kairo_core::watch::{BUSY_INPUT_WINDOW_MS, WatchStatus};
use kairo_window::platform::{Frame, Window, take_foreground};
use serde_json::json;

/// A stop's budget (docs/PLAN.md §3.1).
const BUDGET: Duration = Duration::from_secs(2);
/// How long anything else may take on a busy runner.
const PATIENCE: Duration = Duration::from_secs(20);

static DESKTOP: Mutex<()> = Mutex::new(());

/// The desktop, for one test at a time; `None` anywhere but on CI's.
fn desktop() -> Option<MutexGuard<'static, ()>> {
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("not CI's desktop: skipped");
        return None;
    }
    kairo_display::make_dpi_aware();
    Some(DESKTOP.lock().unwrap_or_else(PoisonError::into_inner))
}

/// A program a test started, stopped when the test ends.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Program {
    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    /// Waits for the program to end by itself, and says when it had, in Unix milliseconds.
    fn ended(&mut self) -> u64 {
        wait_for("the program's end", || !self.runs());
        time::unix_millis_now()
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < until, "waited too long for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The command line that makes this test program play one of its parts, below.
fn part(name: &str) -> Vec<String> {
    let program = std::env::current_exe().unwrap();
    let program = program.to_str().unwrap();
    [program, "--exact", name, "--ignored", "--nocapture"]
        .map(str::to_owned)
        .to_vec()
}

fn folder() -> PathBuf {
    let folder = std::env::temp_dir().join("kairo-devrun-desktop");
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// Starts `kairo-devrun run` with a job that plays the part `name`; `fields` go into the job file.
fn start_job(id: &str, name: &str, fields: serde_json::Value) -> Program {
    let layout = Layout::default();
    let _ = fs::remove_file(layout.job_result_file(id));
    let _ = fs::remove_file(layout.job_stdout_file(id));
    let mut job = json!({"id": id, "cmd": part(name), "max_seconds": 60});
    let fields = fields.as_object().unwrap().clone();
    job.as_object_mut().unwrap().extend(fields);
    let file = folder().join(format!("{id}.json"));
    fs::write(&file, job.to_string()).unwrap();
    let devrun = Command::new(env!("CARGO_BIN_EXE_kairo-devrun"))
        .args([Path::new("run"), Path::new("--job"), &file])
        .spawn()
        .unwrap();
    Program(devrun)
}

fn output(id: &str) -> String {
    fs::read_to_string(Layout::default().job_stdout_file(id)).unwrap_or_default()
}

fn errors(id: &str) -> String {
    fs::read_to_string(Layout::default().job_stderr_file(id)).unwrap_or_default()
}

fn result(id: &str) -> JobResult {
    let file = Layout::default().job_result_file(id);
    let text = fs::read_to_string(file).expect("kairo-devrun wrote a result");
    serde_json::from_str(&text).unwrap()
}

/// Asserts that a job was stopped in time, and prints how long that took: from `since` until
/// `kairo-devrun` had written the result and `ended`.
fn assert_stopped(id: &str, reason: EndReason, since: u64, ended: u64) {
    let took = Duration::from_millis(ended.saturating_sub(since));
    eprintln!("{id}: {reason:?} after {took:?}");
    let result = result(id);
    assert_eq!(result.reason, reason, "{}", errors(id));
    assert!(result.aborted);
    assert_eq!(result.exit_code, Some(ABORT_EXIT_CODE));
    assert!(took < BUDGET, "{took:?}");
    // The program has gone too: its output stands still.
    let before = output(id).len();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(output(id).len(), before);
}

/// Asserts that a job never started.
fn assert_refused(id: &str, reason: EndReason) {
    let result = result(id);
    assert_eq!(result.reason, reason, "{}", errors(id));
    assert!(result.aborted);
    assert_eq!(result.exit_code, None);
    assert_eq!(output(id), "");
}

/// When a window's part says that its window came to the front, in Unix milliseconds.
fn in_front_since(output: &str) -> Option<u64> {
    let mut lines = output.lines();
    let since = lines.find_map(|line| line.strip_prefix("in front since "))?;
    Some(since.parse().unwrap())
}

/// Shows a fullscreen window as another program than the job, and waits until it is in front.
fn another_programs_window() -> (Program, u64) {
    let file = folder().join("window.txt");
    let words = part("part_fullscreen_window");
    let window = Command::new(&words[0])
        .args(&words[1..])
        .stdout(fs::File::create(&file).unwrap())
        .spawn()
        .unwrap();
    let window = Program(window);
    let mut since = None;
    wait_for("the window to come to the front", || {
        since = in_front_since(&fs::read_to_string(&file).unwrap());
        since.is_some()
    });
    (window, since.unwrap())
}

/// The kinds of request (`SYSTEM`, `DISPLAY`) for which Windows lists `kairo-devrun`. It tells
/// administrators only, which CI is.
fn power_requests() -> Vec<String> {
    let output = Command::new("powercfg").arg("/requests").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let (mut kind, mut found) = (String::new(), Vec::new());
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(heading) = line.trim().strip_suffix(':') {
            kind = heading.to_owned();
        } else if line.to_lowercase().contains("kairo-devrun.exe") {
            found.push(kind.clone());
        }
    }
    found
}

/// The device path of the runner's display, and its left, top, right and bottom.
fn display() -> (String, (i32, i32, i32, i32)) {
    let displays = kairo_display::targets().unwrap();
    let display = displays.first().expect("the runner has a display");
    let rect = display.rect;
    let sides = (rect.left, rect.top, rect.right, rect.bottom);
    (display.device_path.clone(), sides)
}

/// What the watch agent writes from now on.
fn next_status() -> WatchStatus {
    let now = time::now_utc();
    let mut status = None;
    wait_for("the watch agent", || {
        status = fs::read(Layout::default().watch_file())
            .ok()
            .and_then(|json| serde_json::from_slice::<WatchStatus>(&json).ok())
            .filter(|status| status.ts_utc > now);
        status.is_some()
    });
    status.unwrap()
}

#[test]
fn a_game_that_starts_stops_the_job_and_then_no_job_starts() {
    let Some(_desktop) = desktop() else { return };
    // Any program under a game's name will do: this one. It runs once before the job, so that a
    // virus scanner's first look at it isn't part of the time below.
    let words = part("part_ticker");
    let game = folder().join("CS2.exe");
    fs::copy(&words[0], &game).unwrap();
    let once = Command::new(&game).arg("--list").output().unwrap();
    assert!(once.status.success());

    let id = "desktop-game";
    let mut job = start_job(id, "part_ticker", json!({}));
    wait_for("the job", || output(id).contains("tick"));
    let since = time::unix_millis_now();
    let game = Command::new(&game)
        .args(&words[1..])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let game = Program(game);
    let ended = job.ended();
    assert_stopped(id, EndReason::Game, since, ended);
    let note = errors(id);
    assert!(
        note.ends_with("kairo-devrun: stopped the job: a game runs: CS2.exe\n"),
        "{note}"
    );

    let id = "desktop-game-refused";
    start_job(id, "part_ticker", json!({})).ended();
    assert_refused(id, EndReason::Game);

    // With the owner at the PC, a test may ask for a game.
    let id = "desktop-game-wanted";
    let fields = json!({"game_stops_off_owner_present": true, "max_seconds": 1});
    start_job(id, "part_ticker", fields).ended();
    assert_eq!(result(id).reason, EndReason::Timeout, "{}", errors(id));

    drop(game);
    let id = "desktop-game-over";
    start_job(id, "part_ticker", json!({"max_seconds": 1})).ended();
    assert_eq!(result(id).reason, EndReason::Timeout, "{}", errors(id));
}

#[test]
fn another_programs_fullscreen_window_stops_the_job_and_then_no_job_starts() {
    let Some(_desktop) = desktop() else { return };
    let id = "desktop-window";
    let mut job = start_job(id, "part_ticker", json!({}));
    wait_for("the job", || output(id).contains("tick"));
    let (window, since) = another_programs_window();
    let ended = job.ended();
    assert_stopped(id, EndReason::Fullscreen, since, ended);
    let name = std::env::current_exe().unwrap();
    let name = name.file_name().unwrap().to_str().unwrap();
    let note = errors(id);
    assert!(
        note.ends_with(&format!("window is in front: {name}\n")),
        "{note}"
    );

    let id = "desktop-window-refused";
    start_job(id, "part_ticker", json!({})).ended();
    assert_refused(id, EndReason::Fullscreen);
    drop(window);
}

#[test]
fn the_jobs_own_fullscreen_window_stops_nothing_and_is_not_the_owners() {
    let Some(_desktop) = desktop() else { return };
    let watch = Command::new(env!("CARGO_BIN_EXE_kairo-devrun"))
        .arg("watch")
        .spawn()
        .unwrap();
    let _watch = Program(watch);
    let id = "desktop-own-window";
    let mut job = start_job(id, "part_fullscreen_window", json!({"max_seconds": 6}));
    wait_for("the job's window", || in_front_since(&output(id)).is_some());
    let status = next_status();
    assert!(job.runs(), "the job ended too early: {}", errors(id));
    assert!(!status.foreground_fullscreen, "{status:?}");
    assert_eq!(status.foreground_exe, None);
    let input = status.last_input_ms_ago.unwrap();
    assert_eq!(status.busy, input < BUSY_INPUT_WINDOW_MS);
    // Nothing but the time limit ended the job. The part ends by itself, so with another reason,
    // when its window isn't in front any more.
    job.ended();
    assert_eq!(result(id).reason, EndReason::Timeout, "{}", errors(id));

    // The same window outside a job is somebody's.
    let (_window, _) = another_programs_window();
    let status = next_status();
    assert!(status.foreground_fullscreen && status.busy, "{status:?}");
    assert!(status.foreground_exe.is_some());
}

#[test]
fn a_job_keeps_the_pc_awake_and_covers_the_display_it_names() {
    let Some(_desktop) = desktop() else { return };
    assert_eq!(platform::cover(), None);
    let (path, sides) = display();
    let id = "desktop-cover";
    let fields = json!({
        "keep_screens_on": true,
        "cover_displays": [path, r"\\?\DISPLAY#NOSUCH#1"],
        "max_seconds": 5,
    });
    let mut job = start_job(id, "part_ticker", fields);
    wait_for("the job", || output(id).contains("tick"));
    assert_eq!(platform::cover(), Some(sides));
    assert_eq!(power_requests(), ["DISPLAY", "SYSTEM"]);
    job.ended();
    let ended = result(id);
    // The cover fills the display, and is no reason to stop.
    assert_eq!(ended.reason, EndReason::Timeout, "{}", errors(id));
    let expected = Covers {
        shown: 1,
        inactive: 1,
    };
    assert_eq!(ended.covers, Some(expected));
    assert_eq!(platform::cover(), None);
    assert_eq!(power_requests(), [""; 0]);

    // A job that doesn't ask leaves the screens alone, but the PC stays awake for it too.
    let id = "desktop-awake";
    let mut job = start_job(id, "part_ticker", json!({"max_seconds": 5}));
    wait_for("the job", || output(id).contains("tick"));
    assert_eq!(platform::cover(), None);
    assert_eq!(power_requests(), ["SYSTEM"]);
    job.ended();
    assert_eq!(result(id).covers, None);
    assert_eq!(power_requests(), [""; 0]);
}

#[test]
fn nothing_is_left_when_kairo_devrun_is_killed() {
    let Some(_desktop) = desktop() else { return };
    let (path, sides) = display();
    let id = "desktop-killed";
    let fields = json!({"keep_screens_on": true, "cover_displays": [path]});
    let job = start_job(id, "part_ticker", fields);
    wait_for("the job", || output(id).contains("tick"));
    assert_eq!(platform::cover(), Some(sides));
    assert_eq!(power_requests(), ["DISPLAY", "SYSTEM"]);
    let since = Instant::now();
    drop(job); // Kills it, so it can't clean up after itself.
    wait_for("the cover to go", || platform::cover().is_none());
    let took = since.elapsed();
    eprintln!("{id}: the cover was gone after {took:?}");
    assert!(took < BUDGET, "{took:?}");
    assert_eq!(power_requests(), [""; 0]);
    let before = output(id).len();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(output(id).len(), before, "the job's program still runs");
}

/// How long a part plays if nobody stops it.
const PART: Duration = Duration::from_secs(60);

#[test]
#[ignore = "a part that the other tests start: a program without a window"]
fn part_ticker() {
    let until = Instant::now() + PART;
    while Instant::now() < until {
        println!("tick");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "a part that the other tests start: a program with a fullscreen window"]
fn part_fullscreen_window() {
    kairo_display::make_dpi_aware();
    let (_, (left, top, right, bottom)) = display();
    let (width, height) = (right - left, bottom - top);
    let (class, title) = ("KairoDesktopTest", "Kairo desktop test");
    let window = Window::create(class, title, Frame::Popup, left, top, width, height).unwrap();
    assert!(
        take_foreground(&window),
        "Windows keeps another window in front"
    );
    // On a line of its own: the test's name stands before the first one.
    println!("\nin front since {}", time::unix_millis_now());
    let until = Instant::now() + PART;
    while Instant::now() < until {
        window.pump();
        assert!(
            platform::in_front(window.hwnd()),
            "another window came to the front"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
