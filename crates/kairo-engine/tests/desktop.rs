// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder on a real desktop (docs/milestones/M3.md, "Proof on GitHub's machine", test B): the
//! real `testbed.exe` in front, the real `kairo-cli.exe` on the real pipe, and `kairo-engine.exe`
//! itself. GitHub's machine has no sound device. So the clip that the gate judges has made-up
//! sound, and the clips of `kairo-engine.exe` are silent.
//!
//! **Windows' yellow border.** Windows draws one around what a program captures, unless its user
//! lets apps turn that off (Settings, Privacy & security, Screenshot borders). If a window fills the
//! screen, the border is in its picture, two pixels at each edge. On GitHub's machine that setting
//! is off, and a step in `ci.yml` turns it on, there and nowhere else. `KAIRO_CI_NO_BORDER` says so,
//! and then these tests insist on pictures without a border. Without it they say that Windows draws
//! its border, and don't judge the colours. What a PC's owner has chosen there, they don't show.
//!
//! These tests need all of a screen, so they run only where `KAIRO_CI_DESKTOP` is set.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

#[expect(dead_code, reason = "made_up.rs uses its pictures")]
mod kit;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_capture::capture::{self, Source, Target, request_borderless};
use kairo_capture::interval::rule_hns;
use kairo_core::rpc::RpcError;
use kairo_core::testbed_log::TestbedLog;
use kairo_core::time;
use kairo_core::timeline::FrameRate;
use kairo_display::DisplayTarget;
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_engine::cli::exit;
use kairo_engine::log::{self, Log};
use kairo_engine::parts::{OpenPictures, Settings, Sources};
use kairo_engine::recorder::Recorder;
use kairo_engine::service::Control;
use kairo_engine::shell::Shell;
use kairo_gpu::Gpu;
use kairo_pipe::{Server, Service};
use kairo_rpc::{ClipSaveParams, EngineInfo, EngineStatus, ErrorData, JobRef};
use kairo_verify::Report;
use kairo_verify::profile::Press;
use kit::{Show, failed, judged_by};
use serde_json::{Value, json};

/// How long to wait for something that has to come.
const LIMIT: Duration = Duration::from_secs(20);
/// The engine's own limit for its end, unless a clip is being written.
const ENDS: Duration = Duration::from_secs(10);
/// The longest that one test may take, so that one that hangs doesn't hold up the machine.
const TEST_LIMIT: Duration = Duration::from_secs(300);
const RATE: FrameRate = FrameRate::Fps60;

/// One test at a time: there is one screen and one pipe.
struct Alone {
    /// Ends the watch when it is dropped.
    _running: Sender<()>,
    _one: MutexGuard<'static, ()>,
}

/// The primary display, once no other test uses it; `None` where there is no desktop to use.
fn desktop() -> Option<(Alone, DisplayTarget)> {
    static ONE: Mutex<()> = Mutex::new(());
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (running, over) = channel::<()>();
    thread::spawn(move || {
        if over.recv_timeout(TEST_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a test of the recorder hangs");
            std::process::exit(101);
        }
    });
    kairo_encode::mux::quiet();
    kairo_display::make_dpi_aware();
    let mut targets = kairo_display::targets().unwrap().into_iter();
    let alone = Alone {
        _running: running,
        _one: one,
    };
    Some((alone, targets.find(|target| target.primary).unwrap()))
}

/// A folder of the test's own, which goes with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let name = format!("kairo-desktop-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    /// Where the recorder's clips go.
    fn clips(&self) -> PathBuf {
        self.0.join("clips")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn until<T>(what: &str, limit: Duration, mut done: impl FnMut() -> Option<T>) -> T {
    let began = Instant::now();
    loop {
        if let Some(done) = done() {
            return done;
        }
        assert!(began.elapsed() < limit, "not after {limit:?}: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// One of the workspace's programs. CI has built all of them before. If one is missing, this builds
/// it: Cargo builds only those of the package it tests.
fn program(name: &str) -> Command {
    let path = Path::new(env!("CARGO_BIN_EXE_kairo-engine")).with_file_name(name);
    if !path.exists() {
        let mut build = Command::new(env!("CARGO"));
        build.args("build --locked -p kairo-testbed -p kairo-cli".split(' '));
        if !cfg!(debug_assertions) {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success());
    }
    Command::new(path)
}

/// A program that ends with the test.
struct Running(Child);

impl Running {
    fn ends(&mut self, limit: Duration) -> ExitStatus {
        until("the program ends", limit, || self.0.try_wait().unwrap())
    }

    /// Prints what it uses: its own memory in MB, and the seconds of processor time so far.
    fn print_uses(&self, when: &str) {
        let one = format!(
            "$p = Get-CimInstance Win32_Process -Filter 'ProcessId = {}'",
            self.0.id()
        );
        let both = "'{0:n0} MB, {1:n1} s' -f \
                    ($p.PrivatePageCount / 1MB), (($p.UserModeTime + $p.KernelModeTime) / 1e7)";
        let said = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &format!("{one}; {both}")])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&said.stdout);
        let buffer = &cli("status")["result"]["buffer"];
        eprintln!("NUMBERS {when}: {}, with {buffer}", said.trim());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `testbed.exe`, which fills the screen.
struct Testbed {
    program: Running,
    log: PathBuf,
    hwnd: i64,
    /// What it shows. The sound that goes with it is made up.
    show: Show,
}

impl Testbed {
    /// One that runs for `seconds`. `run_tag` tells its pictures from another one's.
    fn start(folder: &Folder, display: &DisplayTarget, run_tag: u8, seconds: u32) -> Testbed {
        let file = |kind: &str| folder.0.join(format!("{run_tag}.{kind}"));
        let (log, ready) = (file("log"), file("json"));
        let program = program("testbed.exe")
            .args(["--monitor", &display.device_path])
            .args("--topmost --activate --pace timer --fps 60 --load none --beep off".split(' '))
            .args(["--run-tag", &run_tag.to_string()])
            .args(["--seconds", &seconds.to_string()])
            .args([Path::new("--log"), &log, Path::new("--ready"), &ready])
            .stdin(Stdio::null())
            .spawn();
        let mut program = Running(program.unwrap());
        let ready: Value = until("the testbed is there", LIMIT, || {
            assert_eq!(program.0.try_wait().unwrap(), None);
            serde_json::from_str(&fs::read_to_string(&ready).ok()?).ok()
        });
        let size = (display.rect.width(), display.rect.height());
        Testbed {
            program,
            log,
            hwnd: ready["hwnd"].as_i64().unwrap(),
            show: Show::since(ready["start_hns"].as_i64().unwrap(), size, run_tag),
        }
    }

    /// Waits until its time is over, and gives what it logged.
    fn log(&mut self) -> TestbedLog {
        assert!(self.program.ends(LIMIT).success());
        TestbedLog::parse(&fs::read_to_string(&self.log).unwrap()).unwrap()
    }
}

/// Starts `kairo-cli`.
fn ask(line: &str) -> Child {
    let mut cli = program("kairo-cli.exe");
    let cli = cli.args(line.split(' ')).stdout(Stdio::piped());
    cli.spawn().unwrap()
}

/// The object that `kairo-cli` prints.
fn answer(cli: Child) -> Value {
    let ended = cli.wait_with_output().unwrap();
    let report: Value = serde_json::from_slice(&ended.stdout).unwrap();
    assert_eq!(report["ok"], json!(ended.status.success()));
    report
}

fn cli(line: &str) -> Value {
    answer(ask(line))
}

fn until_state(state: &str) {
    until(state, LIMIT, || {
        (cli("status")["result"]["state"] == state).then_some(())
    });
}

/// What `kairo-verify` says of the clip that `kairo-cli` reports in `saved`: its checks that the
/// clip didn't pass, but for those `known` to fail here. `seconds` is the length it was asked for.
fn missing(
    (folder, show, log): (&Folder, &Show, &TestbedLog),
    (seconds, saved): (u32, &Value),
    known: &[&str],
) -> Vec<(&'static str, String)> {
    assert_eq!(saved["ok"], true, "{saved:#}");
    let clip = &saved["result"];
    let press = Press {
        at_hns: saved["pressed_qpc"].as_i64().unwrap(),
        seconds,
        shortened: !clip["shortened"].is_null(),
    };
    let file = folder.clips().join(clip["fileName"].as_str().unwrap());
    let report: Report = judged_by(show, &file, press, log.clone());
    let took = &saved["took_ms"];
    eprintln!("NUMBERS saved in {took} ms: {clip}\n{}", report.to_text());
    assert_eq!(report.error, None);
    let is_known = |(id, _): &(&str, String)| known.contains(id);
    failed(&report)
        .into_iter()
        .filter(|one| !is_known(one))
        .collect()
}

/// The gate's checks that a clip of a real window can't pass on this machine. `border` says whether
/// Windows draws its own around that window.
fn hopeless(border: bool) -> Vec<&'static str> {
    // Windows doesn't give it 60 pictures a second, nor always say when one was shown.
    let mut checks = vec!["cadence.drops_dups", "content.window"];
    if border {
        let promised = std::env::var_os("KAIRO_CI_NO_BORDER").is_some();
        assert!(!promised, "the step in ci.yml doesn't work any more");
        eprintln!("skipped: Windows draws its border here, so the colours aren't judged");
        checks.push("content.bars");
    }
    checks
}

/// The whole recorder with the testbed's real pictures and made-up sound, and `kairo-cli save` over
/// the real pipe.
#[test]
fn a_clip_of_the_testbed_passes_each_check_that_this_machine_can_show() {
    let Some((_alone, display)) = desktop() else {
        return;
    };
    let folder = Folder::new("gate");
    // Built and asked before the testbed's seconds begin.
    program("kairo-cli.exe");
    let border = request_borderless(LIMIT) != "allowed";
    let mut testbed = Testbed::start(&folder, &display, 42, 42);
    let show = testbed.show;

    let settings = Settings {
        gpu: Gpu::software().unwrap(),
        new_gpu: Box::new(Gpu::software),
        video: VideoSettings {
            encoder: Encoder::MediaFoundation,
            frames: Frames::Memory,
            size: (display.rect.width(), display.rect.height()),
            rate: RATE,
            bit_rate: 25_000_000,
            peak: 40_000_000,
        },
        keep_seconds: 30,
        folder: folder.clips(),
        log: Log::open(&folder.0.join("logs")),
    };
    let capture = capture::Settings {
        target: Target::Window(testbed.hwnd as isize),
        interval_hns: Some(rule_hns(display.refresh.millihertz(), RATE)),
        cursor: false,
    };
    let pictures = move || -> OpenPictures {
        let display = display.clone();
        Box::new(move |gpu| {
            let mut source = Source::open(gpu, &display, &capture)?;
            source.start()?;
            Ok(Box::new(source))
        })
    };
    let sources = Sources {
        pictures: Box::new(pictures),
        levels: Box::new(|| None),
        game: show.game(),
        mic: show.microphone(),
    };
    let log = settings.log.clone();
    let (tell, news) = channel();
    let tell = move |what| {
        let _ = tell.send(what);
    };
    let recorder = Arc::new(Recorder::start(settings, sources, tell).unwrap());
    let engine = thread::spawn(move || {
        let shell = Shell::new().unwrap();
        let control = Control::new(recorder, log);
        let server = pipe(Arc::clone(&control) as _);
        shell.run(&control, news, Some(Box::new(server)))
    });
    until_state("recording");
    thread::sleep(Duration::from_secs(33));
    let saved = cli("save --length 30");
    assert_eq!(cli("shutdown")["ok"], true);
    assert_eq!(engine.join().unwrap(), exit::OK);

    let of = (&folder, &show, &testbed.log());
    assert_eq!(missing(of, (30, &saved), &hopeless(border)), []);
}

/// The engine's pipe, which this process has instead of `kairo-engine.exe`.
fn pipe(service: Arc<dyn Service>) -> Server {
    let info = EngineInfo {
        name: "kairo-engine".to_owned(),
        version: "0.0.0".to_owned(),
        pid: std::process::id(),
        started_at: time::now_utc(),
    };
    Server::start(&kairo_pipe::address().unwrap(), info, service).unwrap()
}

/// `kairo-engine.exe` with what this machine has instead of a graphics card.
fn engine_with(folder: &Folder, more: &[&str]) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_kairo-engine"));
    program
        .args("--device software --frames memory --keep 90 --out".split(' '))
        .arg(folder.clips())
        .args(more)
        .stdin(Stdio::null());
    program
}

/// The same, started.
fn engine(folder: &Folder, more: &[&str]) -> Running {
    Running(engine_with(folder, more).spawn().unwrap())
}

/// What the engine with this process ID has logged, line by line.
fn logged(pid: u32) -> Vec<Value> {
    let text = fs::read_to_string(log::folder().join("engine.log")).unwrap();
    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
    lines.filter(|line: &Value| line["pid"] == pid).collect()
}

/// `kairo-engine.exe` from its start to its end, through two games: it finds them by itself, a match
/// that has just ended can still be saved, and a minute later it can't.
#[test]
fn the_program_records_what_fills_the_screen() {
    let Some((_alone, display)) = desktop() else {
        return;
    };
    let folder = Folder::new("program");
    program("kairo-cli.exe");
    let mut engine = engine(&folder, &["--encoder", "mf"]);
    until_state("idle");
    engine.print_uses("nothing to record");
    let nothing = cli("save --length 5");
    assert_eq!(nothing["error"]["data"]["reason"], "noFootage");
    let mut second_engine = self::engine(&folder, &[]);
    assert_eq!(second_engine.ends(ENDS).code(), Some(exit::FAILED.into()));

    let mut first = Testbed::start(&folder, &display, 42, 20);
    until_state("recording");
    thread::sleep(Duration::from_secs(6));
    let two = [ask("save --length 5"), ask("save --length 5")].map(answer);
    engine.print_uses("recording");
    let border = logged(engine.0.id());
    let border = border.iter().any(|line| line["event"] == "border");
    // It has no real sound.
    let known = [hopeless(border), vec!["av.offset", "audio.routing"]].concat();
    let log = first.log();
    until_state("idle");
    thread::sleep(Duration::from_secs(5));
    let late = cli("save --length 8");
    engine.print_uses("the first one is over");
    let of = (&folder, &first.show, &log);
    for saved in &two {
        assert_eq!(saved["result"]["shortened"], Value::Null);
        assert_eq!(missing(of, (5, saved), &known), []);
    }
    assert_ne!(two[0]["result"]["fileName"], two[1]["result"]["fileName"]);
    // It counts back from the last picture, not from the press.
    assert_eq!(late["result"]["shortened"], Value::Null);
    assert_eq!(missing(of, (8, &late), &known), []);

    // In the first one's minute, so both have their memory.
    let mut second = Testbed::start(&folder, &display, 43, 15);
    until_state("recording");
    thread::sleep(Duration::from_secs(6));
    engine.print_uses("the second one, with the first one's buffer");
    let saved = cli("save --length 5");
    let log = second.log();
    let of = (&folder, &second.show, &log);
    assert_eq!(missing(of, (5, &saved), &known), []);
    until_state("idle");
    thread::sleep(Duration::from_secs(62));
    engine.print_uses("a minute after the second one");
    let nothing = cli("save --length 90");
    assert_eq!(nothing["error"]["data"]["reason"], "noFootage");

    let began = Instant::now();
    assert_eq!(cli("shutdown")["ok"], true);
    assert_eq!(engine.ends(ENDS).code(), Some(exit::OK.into()));
    eprintln!("NUMBERS ended in {:?}", began.elapsed());
    let files = fs::read_dir(folder.clips()).unwrap();
    let files = files.map(|file| file.unwrap().path());
    let clips = files.map(|file| file.extension().unwrap().to_owned());
    assert_eq!(clips.collect::<Vec<_>>(), ["mp4"; 4]);
    let lines = logged(engine.0.id());
    eprintln!("{lines:#?}");
    let states = lines.iter().filter(|line| line["event"] == "recorder");
    let states: Vec<&Value> = states.map(|line| &line["state"]).collect();
    assert_eq!(states, ["recording", "idle", "recording", "idle"]);
}

/// It records a monitor. Its clips can't be written, because a file is in their folder's place: it
/// says so at its start and with each save, and goes on.
#[test]
fn a_folder_that_takes_no_files_is_said_at_once() {
    let Some((_alone, display)) = desktop() else {
        return;
    };
    let folder = Folder::new("no-clips");
    fs::write(folder.clips(), "").unwrap();
    let more = ["--encoder", "mf", "--monitor", &display.device_path];
    let mut engine = engine(&folder, &more);
    until_state("recording");
    thread::sleep(Duration::from_secs(2));
    let failed = cli("save --length 1");
    assert_eq!(failed["error"]["data"]["reason"], "cannotWrite");
    assert_eq!(cli("status")["result"]["state"], "recording");
    assert_eq!(cli("shutdown")["ok"], true);
    assert_eq!(engine.ends(ENDS).code(), Some(exit::OK.into()));
    let lines = logged(engine.0.id());
    eprintln!("{failed:#}\n{lines:#?}");
    assert!(lines.iter().any(|line| line["event"] == "noFolder"));
}

/// Started for one window or monitor, it ends if that can't be recorded, and its exit code says why.
#[test]
fn the_program_says_why_it_cannot_record() {
    let Some((_alone, display)) = desktop() else {
        return;
    };
    let folder = Folder::new("refused");
    let no_window = ["--encoder", "mf", "--window", "1"];
    // This machine has no AMD card.
    let no_encoder = ["--encoder", "amf", "--monitor", &display.device_path];
    for (more, code) in [(no_window, exit::TARGET), (no_encoder, exit::DEVICE)] {
        let mut engine = engine(&folder, &more);
        assert_eq!(engine.ends(LIMIT).code(), Some(code.into()), "{}", more[1]);
        let lines = logged(engine.0.id());
        eprintln!("{lines:#?}");
    }
}

/// Somebody has the pipe who isn't the engine.
struct Nobody;

impl Service for Nobody {
    fn status(&self) -> EngineStatus {
        unreachable!("nobody asks")
    }

    fn save(&self, _save: ClipSaveParams) -> Result<JobRef, RpcError> {
        Err(ErrorData::Busy.error("nobody asks"))
    }

    fn shutdown(&self) {}
}

/// Without its pipe the engine ends, and says why on the console and in the log: whoever started it
/// would only hear that no engine runs. The pipe's name isn't said, since it has the user's ID.
#[test]
fn a_pipe_that_somebody_else_has_is_said() {
    let Some((_alone, _)) = desktop() else {
        return;
    };
    let folder = Folder::new("no-pipe");
    let other = pipe(Arc::new(Nobody));
    let mut program = engine_with(&folder, &["--encoder", "mf"]);
    let mut engine = Running(program.stderr(Stdio::piped()).spawn().unwrap());
    assert_eq!(engine.ends(ENDS).code(), Some(exit::FAILED.into()));
    other.close();
    let mut said = String::new();
    let mut console = engine.0.stderr.take().unwrap();
    console.read_to_string(&mut said).unwrap();
    let lines = logged(engine.0.id());
    eprintln!("{said}{lines:#?}");
    assert!(said.contains("the engine's pipe can't be made: another program has it"));
    let address = kairo_pipe::address().unwrap();
    let (_, user) = address.split_once("kairo-").unwrap();
    assert!(!said.contains(user));
    let no_pipe = lines.iter().find(|line| line["event"] == "noPipe");
    // ERROR_PIPE_BUSY: the other one has as many places as the engine's would have.
    assert_eq!(no_pipe.unwrap()["error"], 231);
    let ending = lines.iter().find(|line| line["event"] == "ending");
    assert_eq!(ending.unwrap()["why"], "pipe");
}
