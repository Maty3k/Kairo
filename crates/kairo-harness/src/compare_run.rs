// SPDX-License-Identifier: GPL-3.0-or-later
//! `compare`, SP1's quick look (docs/research/17-loadgen-bench/README.md §4.13; the pure parts are
//! `crate::compare`): setup, the wait for the game, a beep, the six runs, two beeps and the report,
//! in a new folder in the logs folder; every way out of a phase that made the folder leaves
//! `harness.json` in it. PresentMon, FFmpeg and kairo-tone run with no console window, their output
//! in files in the folder. FFmpeg ends by a `q`, PresentMon by its own timer; one that doesn't end
//! in time is killed and reaped, so nothing of ours runs on after the harness.
//!
//! PresentMon's trace session outlives a PresentMon that was killed. The harness stops one that it
//! left itself; when `kairo-devrun` stops the whole job, `pc harness compare` does.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use kairo_core::job::decode_text;
use kairo_core::layout::{DEFAULT_ROOT, Layout};
use kairo_display::{ColorMode, Rect};
use kairo_window::platform::KeepDisplayOn;

use crate::cli::CompareRequest;
use crate::compare::{
    self, AWAY_S, CAPTURE_UP_S, Capture, CaptureFacts, CompareReport, Condition, GAP_S, Next,
    ORDER, PICTURES_UP, PRESENTMON, Phase, Picture, Pulse, Recording, RunFacts, RunOutcome,
    STEADY_S, STOP_S, STOP_SESSION_ARGS, Scene, Settle, Watch,
};
use crate::outcome::Outcome;
use crate::phases::exit;
use crate::platform::{self, CREATE_NO_WINDOW, Front};
use crate::prune;
use crate::report::{self, PhaseOutcome, last_line};
use crate::run::{Guarded, LOG_MAX, code, files, output_file, read_capped, room_for_logs};

/// How often the harness looks at the window in front, PresentMon and FFmpeg.
const LOOK: Duration = Duration::from_millis(250);
/// The most of what PresentMon prints, and of FFmpeg's progress, that the harness reads.
const PRINTED_MAX: u64 = 1 << 20;

/// Where the programs and folders are.
struct Paths {
    logs: PathBuf,
    folder: PathBuf,
    ffmpeg: PathBuf,
    pin: PathBuf,
    presentmon: PathBuf,
    tone: PathBuf,
}

impl Paths {
    fn new(run_id: &str) -> Result<Paths, Outcome> {
        let layout = Layout::new(DEFAULT_ROOT);
        let (logs, tools) = (
            PathBuf::from(layout.logs_dir()),
            PathBuf::from(layout.tools_dir()),
        );
        let exe = std::env::current_exe()
            .map_err(|_| Outcome::new(exit::INTERNAL, "the harness can't find itself"))?;
        Ok(Paths {
            folder: logs.join(run_id),
            logs,
            ffmpeg: tools.join("ffmpeg").join("bin").join("ffmpeg.exe"),
            pin: tools.join("ffmpeg").join("KAIRO-PIN.json"),
            presentmon: tools.join("presentmon").join(PRESENTMON),
            tone: exe.with_file_name("kairo-tone.exe"),
        })
    }
}

/// How long the waits for the game take. A test has shorter ones.
struct Waits {
    /// For it to come to the front.
    find: Duration,
    /// How long it must then stay there.
    steady: Duration,
    /// How long it must be there before each run.
    gap: Duration,
    /// How long it may still be away between the runs.
    away: Duration,
}

impl Waits {
    fn new() -> Waits {
        let seconds = |s: u32| Duration::from_secs(s.into());
        Waits {
            find: seconds(Phase::Game.limit_s(0)),
            steady: seconds(STEADY_S),
            gap: seconds(GAP_S),
            away: seconds(AWAY_S),
        }
    }
}

/// Says which window is in front.
type Eyes<'a> = &'a mut dyn FnMut() -> Option<Front>;

/// What the job found and holds.
struct Ctx<'a> {
    request: &'a CompareRequest,
    paths: Paths,
    report: CompareReport,
    eyes: Eyes<'a>,
    waits: Waits,
    /// The game's process.
    game: u32,
    /// What every recording has in common. The window is looked up anew for each.
    capture: Option<Capture>,
    /// How often PresentMon was told to stop the session: for its files' names.
    stops: u32,
    /// PresentMon was killed, so its session still runs.
    session_left: bool,
}

/// Runs `request`; returns the exit code.
pub fn run(request: &CompareRequest) -> u8 {
    match Paths::new(&request.run_id) {
        Ok(paths) => run_in(request, paths, Waits::new(), &mut platform::front),
        Err(o) => {
            complain(o.reason);
            o.code
        }
    }
}

fn run_in(request: &CompareRequest, paths: Paths, waits: Waits, eyes: Eyes<'_>) -> u8 {
    // The folder first, so every later way out leaves a report in it.
    if let Err(e) = fs::create_dir(&paths.folder) {
        complain(if e.kind() == std::io::ErrorKind::AlreadyExists {
            "the run folder exists already: another run has this id"
        } else {
            "the run folder couldn't be made"
        });
        return exit::USAGE;
    }
    let _display = KeepDisplayOn::new();
    let started = kairo_core::time::now_utc();
    let mut ctx = Ctx {
        request,
        paths,
        report: CompareReport::new(&request.run_id, started, request.asked()),
        eyes,
        waits,
        game: 0,
        capture: None,
        stops: 0,
        session_left: false,
    };
    let outcome = ctx.phases();
    ctx.finish(&outcome)
}

fn complain(reason: &str) {
    let _ = writeln!(std::io::stderr(), "kairo-harness: {reason}");
}

impl Ctx<'_> {
    /// Runs the phases in order; the first that went wrong says why.
    fn phases(&mut self) -> Outcome {
        let ready = self
            .step(Phase::Setup, Self::setup)
            .and_then(|()| self.step(Phase::Game, Self::find_game));
        if let Err(o) = ready {
            return o;
        }
        // A PC without sound measures as well. The report says that nobody heard anything.
        let _ = self.step(Phase::Tone, |me| me.beep(1));
        let measured = self.step(Phase::Runs, Self::runs);
        // Also after runs that failed: whoever stands still in the game waits for it.
        let _ = self.step(Phase::Done, |me| me.beep(2));
        match measured {
            Ok(()) => Outcome::new(exit::OK, "six runs were measured"),
            Err(o) => o,
        }
    }

    /// Runs one phase and records how long it took and how it went.
    fn step(
        &mut self,
        phase: Phase,
        run: impl FnOnce(&mut Self) -> Result<(), Outcome>,
    ) -> Result<(), Outcome> {
        let start = Instant::now();
        let result = run(self);
        let how = match &result {
            Ok(()) => PhaseOutcome::Ok,
            Err(o) if o.code == exit::REFUSED => PhaseOutcome::Refused,
            Err(_) => PhaseOutcome::Failed,
        };
        self.report.phase(phase, start.elapsed().as_secs_f64(), how);
        result
    }

    /// Phase 0: pruning, the disk, the programs, and a trace session that an earlier job left.
    fn setup(&mut self) -> Result<(), Outcome> {
        platform::no_error_dialogs();
        kairo_display::make_dpi_aware();
        let (keep, kind) = (prune::KEEP_COMPARE, prune::Kind::Compare);
        self.report.prune = prune::prune(&self.paths.logs, keep, kind);
        room_for_logs(&self.paths.logs)?;
        let refuse = |reason| Err(Outcome::new(exit::REFUSED, reason));
        for (path, reason) in [
            (
                &self.paths.ffmpeg,
                "FFmpeg isn't installed in the tools folder",
            ),
            (&self.paths.pin, "FFmpeg's pin file is missing"),
            (
                &self.paths.presentmon,
                "PresentMon isn't installed in the tools folder",
            ),
            (
                &self.paths.tone,
                "kairo-tone.exe isn't deployed beside the harness",
            ),
        ] {
            if !path.is_file() {
                return refuse(reason);
            }
        }
        for (image, reason) in [
            (
                "ffmpeg.exe",
                "another FFmpeg is running: one encoder session at a time",
            ),
            (PRESENTMON, "another of Kairo's PresentMons is running"),
        ] {
            match platform::count_processes_named(image) {
                Ok(0) => {}
                Ok(_) => return refuse(reason),
                Err(_) => return refuse("the running programs can't be listed"),
            }
        }
        self.report.ffmpeg = report::pin(read_capped(&self.paths.pin, PRINTED_MAX).as_deref());
        self.report.leftover_session = self.stop_session()?;
        Ok(())
    }

    /// Has PresentMon stop Kairo's trace session; whether there was one.
    fn stop_session(&mut self) -> Result<bool, Outcome> {
        self.stops += 1;
        let name = format!("session-{}.err", self.stops);
        let err = output_file(&self.paths.folder, &name)?;
        let mut presentmon = Command::new(&self.paths.presentmon)
            .args(STOP_SESSION_ARGS)
            .current_dir(&self.paths.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "PresentMon didn't start"))?;
        let status = presentmon.wait_until(Instant::now() + Duration::from_secs(STOP_S.into()));
        drop(presentmon);
        compare::session_stopped(code(status), &printed(&self.paths.folder.join(name)))
    }

    /// Phase 1: the game's window comes to the front and stays there.
    fn find_game(&mut self) -> Result<(), Outcome> {
        let start = Instant::now();
        let mut settle = Settle::new(self.waits.steady);
        // The process that was in front at the last look, and whether it is the game.
        let mut last = (0, false);
        while start.elapsed() < self.waits.find {
            let front = (self.eyes)();
            if let Some(front) = front.filter(|f| f.pid != last.0) {
                last = (front.pid, platform::is_named(front.pid, &self.request.game));
            }
            let game = front.filter(|f| last == (f.pid, true));
            let long_enough = settle.look(game.is_some(), start.elapsed());
            if let Some(front) = game.filter(|_| long_enough) {
                self.game = front.pid;
                return self.look_at(front.window);
            }
            std::thread::sleep(LOOK);
        }
        let running = platform::count_processes_named(&self.request.game);
        Err(Outcome::new(
            exit::REFUSED,
            match running {
                Ok(0) => "no program with the game's file name is running",
                _ => "the game runs, but its window didn't come to the front and stay there",
            },
        ))
    }

    /// The screen that the game's `window` is on, and the recording that goes with it.
    fn look_at(&mut self, window: isize) -> Result<(), Outcome> {
        let refuse = |reason| Outcome::new(exit::REFUSED, reason);
        let targets = kairo_display::targets()
            .map_err(|_| Outcome::new(exit::FAILED, "the displays can't be listed"))?;
        let screens: Vec<Rect> = targets.iter().map(|t| t.rect).collect();
        let place = platform::place_of(window).unwrap_or(Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        });
        let target = compare::screen_of(place, &screens)
            .and_then(|at| targets.get(at))
            .ok_or_else(|| refuse("the game's window is on no screen"))?;
        let adapter = kairo_display::adapter_for_luid(target.adapter_luid)
            .map_err(|_| refuse("the adapter of the game's screen can't be found"))?;
        let refresh_mhz = target.refresh.millihertz();
        let interval_hns = compare::interval_hns(refresh_mhz);
        self.report.scene = Some(Scene {
            window: (place.width(), place.height()),
            refresh_mhz,
            hdr: target.hdr.active || target.hdr.mode == Some(ColorMode::Hdr),
            interval_hns,
        });
        self.capture = Some(Capture {
            target: self.request.target,
            window,
            hmonitor: target.hmonitor,
            adapter_index: adapter.dxgi_index,
            device: format!("{:04x}:{:04x}", adapter.vendor_id, adapter.device_id),
            interval_hns,
            encoder: self.request.encoder,
            picture: self.request.picture,
            seconds: self.request.seconds,
        });
        Ok(())
    }

    /// Phases 2 and 4: `count` beeps, a second apart.
    fn beep(&mut self, count: u32) -> Result<(), Outcome> {
        let limit = Duration::from_secs(Phase::Tone.limit_s(0).into());
        let count = count.to_string();
        let start = Instant::now();
        let status = Command::new(&self.paths.tone)
            .args([
                "beeps",
                "--seconds",
                &count,
                "--every-second",
                "--dbfs",
                "-30",
            ])
            .current_dir(&self.paths.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .ok()
            .and_then(|mut tone| tone.wait_until(start + limit));
        self.report.tones.push(code(status));
        if code(status) == Some(0) {
            return Ok(());
        }
        Err(Outcome::new(exit::FAILED, "kairo-tone couldn't beep"))
    }

    /// Phase 3: the six runs in order, each void one again in its place.
    fn runs(&mut self) -> Result<(), Outcome> {
        for (n, condition) in (1..).zip(ORDER) {
            let mut attempt = 1;
            loop {
                let run = self.run_once(n, condition, attempt)?;
                let outcome = run.outcome;
                self.report.runs.push(run);
                match compare::next(outcome, self.report.repeats) {
                    Next::Go => break,
                    Next::Repeat => {
                        self.report.repeats += 1;
                        attempt += 1;
                    }
                    Next::Stop(o) => return Err(o),
                }
            }
        }
        Ok(())
    }

    /// One run: the gap, FFmpeg's recording in B, PresentMon's, and FFmpeg's end.
    fn run_once(
        &mut self,
        n: usize,
        condition: Condition,
        attempt: u32,
    ) -> Result<RunFacts, Outcome> {
        let window = self.gap()?;
        let start = Instant::now();
        let mut run = RunFacts {
            n,
            condition,
            attempt,
            outcome: RunOutcome::Ok,
            seconds: 0.0,
            files: compare::stem(n, condition, attempt),
            recording: None,
            capture: None,
        };
        let mut camera = None;
        if condition == Condition::Recorded {
            let no_capture = Outcome::new(exit::INTERNAL, "no capture");
            let mut capture = self.capture.clone().ok_or(no_capture)?;
            capture.window = window;
            let camera = camera.insert(Camera::start(&self.paths, &run.files, capture)?);
            run.outcome = self.wait_for_pictures(camera);
        }
        if run.outcome == RunOutcome::Ok {
            let (outcome, recording) = self.record(&run.files, camera.as_mut())?;
            run.outcome = outcome;
            run.recording = Some(recording);
        }
        if let Some(camera) = camera {
            let facts = camera.end(run.outcome);
            // It counts what the capture delivered only at its own end.
            let clean = facts.exit_code == Some(0) && facts.delivery.is_some();
            if run.outcome == RunOutcome::Ok && !clean {
                run.outcome = RunOutcome::CaptureStuck;
            }
            run.capture = Some(facts);
        }
        run.seconds = millis(start);
        Ok(run)
    }

    /// Before each run, nothing of ours runs until the game has been in front for a while without a
    /// break; what it is away for beyond that comes out of one allowance for the whole job. Returns
    /// the game's window.
    fn gap(&mut self) -> Result<isize, Outcome> {
        let start = Instant::now();
        let mut settle = Settle::new(self.waits.gap);
        loop {
            let front = (self.eyes)().filter(|f| f.pid == self.game);
            let now = start.elapsed();
            let long_enough = settle.look(front.is_some(), now);
            let away = now.saturating_sub(self.waits.gap);
            match front {
                Some(front) if long_enough => {
                    self.waits.away = self.waits.away.saturating_sub(away);
                    return Ok(front.window);
                }
                None if !self.game_runs() => {
                    let ended = "the game ended during the comparison";
                    return Err(Outcome::new(exit::FAILED, ended));
                }
                _ if away > self.waits.away => {
                    let away = "the game was away from the front for more than a minute in all";
                    return Err(Outcome::new(exit::FAILED, away));
                }
                _ => std::thread::sleep(LOOK),
            }
        }
    }

    fn game_runs(&self) -> bool {
        platform::is_named(self.game, &self.request.game)
    }

    /// Takes a look at the window in front: why the run is over, if the game has left it.
    fn gone(&mut self, watch: &mut Watch) -> Option<RunOutcome> {
        let in_front = (self.eyes)().is_some_and(|f| f.pid == self.game);
        watch.left(in_front).then(|| {
            if self.game_runs() {
                RunOutcome::NotInFront
            } else {
                RunOutcome::GameEnded
            }
        })
    }

    /// Waits until FFmpeg delivers, then reads in its log whether it records as it was told.
    fn wait_for_pictures(&mut self, camera: &mut Camera) -> RunOutcome {
        let limit = Instant::now() + Duration::from_secs(CAPTURE_UP_S.into());
        let mut watch = Watch::default();
        loop {
            let ended = camera.child.ended().is_some();
            let pictures = camera.pictures();
            if !ended && pictures >= PICTURES_UP {
                let log = camera.log();
                camera.problems = compare::problems(&log, &camera.capture);
                self.report.read_back(compare::table(&log, &camera.capture));
                camera.pulse = Some(Pulse::new(camera.start.elapsed(), pictures));
                return if camera.problems.is_empty() {
                    RunOutcome::Ok
                } else {
                    RunOutcome::OtherCapture
                };
            }
            // A capture ends with its window: then the game is what went.
            if let Some(gone) = self.gone(&mut watch) {
                return gone;
            }
            if ended || Instant::now() >= limit {
                return RunOutcome::NoCapture;
            }
            std::thread::sleep(LOOK);
        }
    }

    /// PresentMon records the game's frames, while the game must stay in front and FFmpeg, in B,
    /// keep delivering.
    fn record(
        &mut self,
        name: &str,
        mut camera: Option<&mut Camera>,
    ) -> Result<(RunOutcome, Recording), Outcome> {
        let folder = &self.paths.folder;
        let (csv, out, err) = (
            format!("{name}.csv"),
            format!("{name}.pm.out"),
            format!("{name}.pm.err"),
        );
        let seconds = self.request.seconds;
        let mut presentmon = Command::new(&self.paths.presentmon)
            .args(compare::presentmon_args(self.game, &csv, seconds))
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(output_file(folder, &out)?)
            .stderr(output_file(folder, &err)?)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "PresentMon didn't start"))?;
        let limit = compare::presentmon_limit_s(seconds);
        let limit = Instant::now() + Duration::from_secs(limit.into());
        let mut watch = Watch::default();
        // Ends with PresentMon, or with a reason why its recording is void.
        let mut void = None;
        let mut status = None;
        while status.is_none() && void.is_none() {
            status = presentmon.wait_until(limit.min(Instant::now() + LOOK));
            void = self
                .gone(&mut watch)
                .or_else(|| camera.as_mut().and_then(|c| c.trouble()));
            if status.is_none() && void.is_none() && Instant::now() >= limit {
                void = Some(RunOutcome::NotRecorded);
            }
        }
        if status.is_none() {
            // Stopping its session ends it with a whole CSV. Kill it only if that doesn't work.
            let deadline = Instant::now() + Duration::from_secs(STOP_S.into());
            let _ = self.stop_session();
            status = presentmon.wait_until(deadline);
            if status.is_none() {
                presentmon.kill();
                self.session_left = true;
            }
        }
        let folder = &self.paths.folder;
        let mut recording = Recording {
            exit_code: code(status),
            killed: presentmon.killed,
            csv_bytes: fs::metadata(folder.join(&csv)).ok().map(|m| m.len()),
            csv_whole: ends_a_line(&folder.join(&csv)),
            ..Recording::default()
        };
        recording.said(&printed(&folder.join(out)), &printed(&folder.join(err)));
        Ok((void.unwrap_or_else(|| recording.outcome()), recording))
    }

    /// The end: a session that was left stopped, `harness.json` and the summary.
    fn finish(mut self, outcome: &Outcome) -> u8 {
        if self.session_left {
            let _ = self.stop_session();
        }
        self.report.skip_the_rest();
        self.report.exit_code = outcome.code;
        self.report.reason = outcome.text();
        self.report.ended_utc = kairo_core::time::now_utc();
        self.report.files = files(&self.paths.folder);
        self.report.files.push(report::REPORT.to_owned());
        self.report.files.sort();
        if self.report.write(&self.paths.folder).is_err() {
            self.report.exit_code = exit::INTERNAL;
            self.report.reason = "harness.json couldn't be written".to_owned();
        }
        let _ = write!(std::io::stdout(), "{}", self.report.summary());
        if self.report.exit_code != exit::OK {
            complain(&self.report.reason);
        }
        self.report.exit_code
    }
}

/// FFmpeg, recording beside the game.
struct Camera {
    child: Guarded,
    /// A `q` here ends it. Kept open until it has: closed, it says nothing to FFmpeg.
    stdin: Option<ChildStdin>,
    capture: Capture,
    start: Instant,
    log: PathBuf,
    progress: PathBuf,
    /// Its picture count, from when it delivers.
    pulse: Option<Pulse>,
    problems: Vec<&'static str>,
}

impl Camera {
    fn start(paths: &Paths, name: &str, capture: Capture) -> Result<Camera, Outcome> {
        let (log, progress) = (format!("{name}.ffmpeg.log"), format!("{name}.progress"));
        let mut child = Command::new(&paths.ffmpeg)
            .args(compare::ffmpeg_args(&capture))
            .current_dir(&paths.folder)
            .env_remove("FFREPORT")
            .stdin(Stdio::piped())
            .stdout(output_file(&paths.folder, &progress)?)
            .stderr(output_file(&paths.folder, &log)?)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "FFmpeg didn't start"))?;
        Ok(Camera {
            stdin: child.child.stdin.take(),
            child,
            capture,
            start: Instant::now(),
            log: paths.folder.join(log),
            progress: paths.folder.join(progress),
            pulse: None,
            problems: Vec::new(),
        })
    }

    /// The pictures it has encoded, by its own progress reports, one a second.
    fn pictures(&self) -> u64 {
        read_capped(&self.progress, PRINTED_MAX).map_or(0, |text| compare::pictures(&text))
    }

    /// Its log so far. FFmpeg quotes names in it as they come, so it needn't be UTF-8.
    fn log(&self) -> String {
        let whole = fs::metadata(&self.log).is_ok_and(|m| m.len() <= LOG_MAX);
        let bytes = whole.then(|| fs::read(&self.log).ok()).flatten();
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    }

    /// Why the run is void, if FFmpeg has ended or stands still.
    fn trouble(&mut self) -> Option<RunOutcome> {
        if self.child.ended().is_some() {
            return Some(RunOutcome::CaptureEnded);
        }
        let (now, pictures) = (self.start.elapsed(), self.pictures());
        let beats = self.pulse.as_mut().is_none_or(|p| p.beats(now, pictures));
        (!beats).then_some(RunOutcome::CaptureStalled)
    }

    /// Ends it, after a run that went like `outcome`, and says what it did.
    fn end(mut self, outcome: RunOutcome) -> CaptureFacts {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = stdin.write_all(b"q").and_then(|()| stdin.flush());
        }
        let deadline = Instant::now() + Duration::from_secs(STOP_S.into());
        let status = self.child.wait_until(deadline);
        if status.is_none() {
            self.child.kill();
        }
        let log = self.log();
        let clean = outcome == RunOutcome::Ok && code(status) == Some(0);
        CaptureFacts {
            exit_code: code(status),
            killed: self.child.killed,
            encoded_per_second: self.pulse.and_then(|p| p.per_second()),
            delivery: compare::delivery(&log),
            border: self.capture.picture == Picture::Game
                && log.contains("Failed setting border drawing mode"),
            message: last_line(&log).filter(|_| !clean),
            problems: self.problems,
        }
    }
}

/// Seconds since `start`, to the millisecond.
fn millis(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1_000.0).round() / 1_000.0
}

/// What a program printed into the file at `path`: PresentMon writes UTF-16 there.
fn printed(path: &Path) -> String {
    let small = fs::metadata(path).is_ok_and(|m| m.len() <= PRINTED_MAX);
    let bytes = small.then(|| fs::read(path).ok()).flatten();
    bytes.and_then(|b| decode_text(&b)).unwrap_or_default()
}

/// Whether the file at `path` ends with a whole line. PresentMon writes a row at a time, so a
/// killed one leaves half a row.
fn ends_a_line(path: &Path) -> bool {
    let mut last = [0];
    let read = fs::File::open(path).and_then(|mut file| {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)
    });
    read.is_ok() && last == *b"\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{Encoder, Target};
    use serde_json::{Value, json};

    const RUN: &str = "compare-20261227-201500";

    /// What stands in for PresentMon: it "records" for a second, and knows of no session to stop.
    const RECORDER: &str = "@echo off\r\n\
        if \"%1\"==\"--session_name\" goto stop\r\n\
        echo Started recording.\r\n\
        powershell -NoProfile -Command Start-Sleep 1\r\n\
        echo Application,ProcessID>%4\r\n\
        echo Stopped recording.\r\n\
        exit /b 0\r\n\
        :stop\r\n\
        echo error: no existing sessions found: %2 1>&2\r\n\
        exit /b 7\r\n";

    /// A comparison in a logs folder of its own, removed with it, with FFmpeg's test picture.
    struct Run {
        request: CompareRequest,
        logs: PathBuf,
        ffmpeg: PathBuf,
        tone: PathBuf,
    }

    impl Run {
        /// Its game is this test, unless told otherwise.
        fn new(name: &str) -> Run {
            let logs = format!("kairo-harness-compare-{name}-{}", std::process::id());
            let logs = std::env::temp_dir().join(logs);
            fs::create_dir_all(&logs).unwrap();
            fs::write(logs.join("presentmon.cmd"), RECORDER).unwrap();
            fs::write(logs.join("pin.json"), r#"{"asset": "test.zip"}"#).unwrap();
            // This test runs from target\debug\deps, and kairo-tone.exe is in target\debug.
            let own = std::env::current_exe().unwrap();
            Run {
                request: CompareRequest {
                    run_id: RUN.to_owned(),
                    game: own.file_name().unwrap().to_string_lossy().into_owned(),
                    target: Target::Window,
                    encoder: Encoder::Mf,
                    picture: Picture::Test,
                    seconds: 5,
                },
                ffmpeg: std::env::var_os("FFMPEG_DIR")
                    .map(|dir| PathBuf::from(dir).join("bin").join("ffmpeg.exe"))
                    .unwrap_or_default(),
                tone: own.join("../../kairo-tone.exe"),
                logs,
            }
        }

        fn folder(&self) -> PathBuf {
            self.logs.join(RUN)
        }

        /// The exit code, and the report it left.
        fn go(&self, eyes: Eyes<'_>) -> (u8, Value) {
            let paths = Paths {
                logs: self.logs.clone(),
                folder: self.folder(),
                ffmpeg: self.ffmpeg.clone(),
                pin: self.logs.join("pin.json"),
                presentmon: self.logs.join("presentmon.cmd"),
                tone: self.tone.clone(),
            };
            let short = Duration::from_millis(500);
            let waits = Waits {
                find: Duration::from_secs(2),
                steady: short,
                gap: short,
                away: Duration::from_secs(5),
            };
            let code = run_in(&self.request, paths, waits, eyes);
            let report = fs::read_to_string(self.folder().join(report::REPORT)).unwrap();
            let report: Value = serde_json::from_str(&report).unwrap();
            assert_eq!(report["exit_code"], code, "{report:#}");
            (code, report)
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.logs);
        }
    }

    /// The front, taken by a window of process `pid` that covers the first screen.
    fn front_of(pid: u32) -> Option<Front> {
        let window = platform::whole_screen();
        Some(Front { window, pid })
    }

    /// Each run's place, letter, attempt and outcome.
    fn runs(report: &Value) -> Vec<String> {
        let runs = report["runs"].as_array().unwrap().iter();
        runs.map(|r| {
            let words = ["n", "condition", "attempt", "outcome"].map(|k| r[k].to_string());
            words.join(" ").replace('"', "")
        })
        .collect()
    }

    /// Only with FFmpeg, as in CI; and no other test's may run meanwhile.
    fn ffmpeg_is_there(run: &Run) -> bool {
        let there = run.ffmpeg.is_file();
        if !there {
            eprintln!("skipped: no FFmpeg in FFMPEG_DIR");
        }
        there
    }

    /// Everything but the game, PresentMon and the screen's picture is real. A PC without sound,
    /// like GitHub's, measures as well.
    #[test]
    fn six_runs_from_start_to_report() {
        let _alone = platform::desktop();
        let run = Run::new("six");
        if !ffmpeg_is_there(&run) {
            return;
        }
        let (code, report) = run.go(&mut || front_of(std::process::id()));
        eprintln!("{report:#}");
        assert_eq!(code, exit::OK);
        let six = ["1 a", "2 b", "3 b", "4 a", "5 a", "6 b"].map(|run| format!("{run} 1 ok"));
        assert_eq!(runs(&report), six);
        assert_eq!(report["repeats"], 0);
        for r in report["runs"].as_array().unwrap() {
            assert!(r["recording"]["csv_whole"] == true && r["recording"]["killed"] == false);
            let capture = &r["capture"];
            assert_eq!(capture.is_null(), r["condition"] == "a");
            if !capture.is_null() {
                // It ended by its q, and says what it delivered.
                assert_eq!(capture["exit_code"], 0);
                assert_eq!(capture["problems"], json!([]));
                assert_eq!(capture["delivery"]["new_per_second"], 60.0);
            }
        }
        assert_eq!(report["readback_counts"]["failed"], 0);
        assert_eq!(report["readback_counts"]["verified"], 4);
        assert_eq!(report["tones"].as_array().unwrap().len(), 2);
        let files = report["files"].as_array().unwrap();
        for name in ["run1a-1.csv", "run6b-1.csv", "run2b-1.ffmpeg.log"] {
            assert!(files.contains(&json!(name)), "{name}: {files:?}");
        }
        assert!(!files.contains(&json!("run1a-1.ffmpeg.log")), "{files:?}");
        assert_eq!(platform::count_processes_named("ffmpeg.exe").unwrap(), 0);
    }

    /// Another window comes to the front in the middle of each try.
    #[test]
    fn a_void_run_is_done_again_in_its_place_until_the_third() {
        let _alone = platform::desktop();
        let run = Run::new("void");
        if !ffmpeg_is_there(&run) {
            return;
        }
        let folder = run.folder();
        let (mut tries, mut away) = (0, 0);
        let mut eyes = || {
            let begun = files(&folder)
                .iter()
                .filter(|f| f.ends_with(".pm.out"))
                .count();
            if begun > tries {
                (tries, away) = (begun, 3);
            }
            if away == 0 {
                return front_of(std::process::id());
            }
            away -= 1;
            front_of(4)
        };
        let (code, report) = run.go(&mut eyes);
        assert_eq!(code, exit::FAILED, "{report:#}");
        assert_eq!(
            report["reason"],
            "a third run was void: the game wasn't in front all the time"
        );
        let tries = [1, 2, 3].map(|n| format!("1 a {n} not_in_front"));
        assert_eq!(runs(&report), tries);
        assert_eq!(report["repeats"], 2);
        assert_eq!(report["phases"][3]["outcome"], "failed");
        // Whoever stands still in the game still hears that it is over.
        assert_eq!(report["tones"].as_array().unwrap().len(), 2);
    }

    /// The game is closed while FFmpeg records it: nothing of ours runs on.
    #[test]
    fn a_game_that_ends_ends_the_comparison() {
        let _alone = platform::desktop();
        let mut run = Run::new("ends");
        if !ffmpeg_is_there(&run) {
            return;
        }
        run.request.game = "PowerShell.exe".to_owned();
        let mut game = Guarded::new(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", "Start-Sleep 120"])
                .stdin(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap(),
        );
        let recording = run.folder().join("run2b-1.pm.out");
        let mut eyes = || {
            if recording.exists() {
                game.kill();
            }
            game.ended().is_none().then(|| front_of(game.child.id()))?
        };
        let (code, report) = run.go(&mut eyes);
        assert_eq!(code, exit::FAILED, "{report:#}");
        assert_eq!(report["reason"], "the game ended during the comparison");
        assert_eq!(runs(&report), ["1 a 1 ok", "2 b 1 game_ended"]);
        assert_eq!(report["runs"][1]["capture"]["exit_code"], 0);
        assert_eq!(platform::count_processes_named("ffmpeg.exe").unwrap(), 0);
    }

    /// Whatever the PC refuses, the report says it, and no run starts.
    #[test]
    fn a_refusal_leaves_a_report() {
        let _alone = platform::desktop();
        let mut run = Run::new("refused");
        run.ffmpeg = run.logs.join("ffmpeg-here.exe");
        run.tone = run.logs.join("tone-here.exe");
        let (pin, recorder) = (run.logs.join("pin.json"), run.logs.join("presentmon.cmd"));
        fs::remove_file(&pin).unwrap();
        fs::remove_file(&recorder).unwrap();
        let stuck = RECORDER.replace("no existing sessions found", "failed to terminate");
        let itself = std::mem::replace(&mut run.request.game, "NoSuchGame.exe".to_owned());
        // Each refusal, and what makes it go away.
        for (reason, file, content) in [
            (
                "FFmpeg isn't installed in the tools folder",
                &run.ffmpeg,
                "",
            ),
            ("FFmpeg's pin file is missing", &pin, "{}"),
            (
                "PresentMon isn't installed in the tools folder",
                &recorder,
                &stuck,
            ),
            (
                "kairo-tone.exe isn't deployed beside the harness",
                &run.tone,
                "",
            ),
            (
                "a leftover KairoBench trace session couldn't be stopped",
                &recorder,
                RECORDER,
            ),
        ] {
            let (code, report) = run.go(&mut || None);
            assert_eq!((code, &report["reason"]), (exit::REFUSED, &json!(reason)));
            let phases = report["phases"].as_array().unwrap();
            let how: Vec<&Value> = phases.iter().map(|p| &p["outcome"]).collect();
            assert_eq!(how, ["refused", "skipped", "skipped", "skipped", "skipped"]);
            assert_eq!(report["runs"], json!([]));
            fs::write(file, content).unwrap();
            fs::remove_dir_all(run.folder()).unwrap();
        }
        let none = "no program with the game's file name is running";
        let behind = "the game runs, but its window didn't come to the front and stay there";
        for (game, reason) in [("NoSuchGame.exe", none), (itself.as_str(), behind)] {
            run.request.game = game.to_owned();
            let (code, report) = run.go(&mut || front_of(4));
            assert_eq!((code, &report["reason"]), (exit::REFUSED, &json!(reason)));
            assert_eq!(report["phases"][1]["outcome"], "refused");
            fs::remove_dir_all(run.folder()).unwrap();
        }
        // An id that was used: the earlier run's folder stays as it is.
        fs::create_dir(run.folder()).unwrap();
        fs::write(run.folder().join(report::REPORT), r#"{"exit_code": 2}"#).unwrap();
        let (code, report) = run.go(&mut || None);
        assert_eq!((code, report), (exit::USAGE, json!({"exit_code": 2})));
    }
}
