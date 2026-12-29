// SPDX-License-Identifier: GPL-3.0-or-later
//! `engine`, the recorder's gate (docs/milestones/M3.md, PR 13; the pure parts are
//! `crate::engine`): setup, the testbed and its warm-up as the other verbs have them, kairo-engine
//! on the testbed's window, the saves through kairo-cli, the end of both programs, and
//! kairo-verify's word on each clip, each phase within its limit, in a new folder in the logs
//! folder; every way out of a phase that made the folder leaves `harness.json` in it. Each program
//! runs with no console window and is killed and reaped before the harness exits.
//!
//! **One engine at a time.** The harness doesn't start beside a kairo-engine that runs already. It
//! never ends one that isn't its own: `kairo-cli shutdown` reaches whichever has the pipe, so it is
//! only sent while the harness's engine is the only one. A clip counts only if it is in the run's
//! own folder, where no other engine saves. Once another engine was there, nothing is judged.
//!
//! **The testbed first.** The engine starts only beside a testbed that has shown, alone and for as
//! long as a clip is, that it runs evenly and knows when its frames were shown. What it misses later
//! may then be the recorder's own cost.
//!
//! **The microphone** is in every clip. Each is deleted once it is judged, and at the end the whole
//! folder, with any clip that no answer named.

use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use kairo_core::layout::{DEFAULT_ROOT, Layout};
use kairo_window::platform::KeepDisplayOn;

use crate::cli::EngineRequest;
use crate::engine::{
    self, CALL_S, CLIPS, Call, END_S, ENGINE, EngineReport, Evenness, FILL_S, HEAD, LENGTH_S,
    NEEDED_MS, OLD_CLI, Phase, Refusal, SAVE_S, SaveFacts, UP_S,
};
use crate::outcome::{self, Outcome};
use crate::phases::{self, exit};
use crate::platform::{self, CREATE_NO_WINDOW};
use crate::probe_run::refuse;
use crate::prune;
use crate::report::{self, PhaseOutcome, last_line};
use crate::run::{
    Guarded, POLL, REPORT_MAX, code, delete, files, output_file, read_capped, room_for_logs,
};
use crate::testbed::{Picture, Start};
use crate::testbed_run::{Monitor, Testbed, WarmedUp, run_tag};
use crate::warmup::Judgement;

/// How often the engine is asked for its status until it can save.
const ASK: Duration = Duration::from_secs(1);
/// The most of what kairo-cli prints that the harness reads.
const PRINTED_MAX: u64 = 1 << 20;
/// The most that one clip takes: 30 s at the encoder's peak of 50 Mbit/s (CLAUDE.md). The disk
/// needs room for all of them, and as much again stays free.
const CLIP_MAX: u64 = 200 << 20;

/// Where the programs and folders are.
struct Paths {
    logs: PathBuf,
    folder: PathBuf,
    testbed: PathBuf,
    engine: PathBuf,
    cli: PathBuf,
    verify: PathBuf,
}

impl Paths {
    /// Those of the run `run_id`, in the logs folder and beside the harness.
    fn new(run_id: &str) -> Result<Paths, Outcome> {
        let logs = PathBuf::from(Layout::new(DEFAULT_ROOT).logs_dir());
        let exe = std::env::current_exe()
            .map_err(|_| Outcome::new(exit::INTERNAL, "the harness can't find itself"))?;
        Ok(Paths {
            folder: logs.join(run_id),
            logs,
            testbed: exe.with_file_name("testbed.exe"),
            engine: exe.with_file_name(ENGINE),
            cli: exe.with_file_name("kairo-cli.exe"),
            verify: exe.with_file_name("kairo-verify.exe"),
        })
    }
}

/// How long things take, or may take, and the room for a clip. A test gives them less.
struct Limits {
    /// How long the testbed runs alone once it is steady, in seconds.
    alone_s: u32,
    /// Until the engine records.
    up: Duration,
    /// From then until its buffer holds a whole clip.
    fill: Duration,
    /// How long `kairo-cli save` may take, in seconds.
    save_s: u32,
    /// From `kairo-cli shutdown` until the engine has ended.
    end: Duration,
    /// The most that a clip takes on the disk, in bytes.
    clip: u64,
}

/// The gate's own.
const LIMITS: Limits = Limits {
    alone_s: LENGTH_S,
    up: Duration::from_secs(UP_S as u64),
    fill: Duration::from_millis(NEEDED_MS + FILL_S as u64 * 1_000),
    save_s: SAVE_S,
    end: Duration::from_secs(END_S as u64),
    clip: CLIP_MAX,
};

/// What the run found and holds.
struct Ctx<'a> {
    request: &'a EngineRequest,
    paths: Paths,
    limits: Limits,
    report: EngineReport,
    monitor: Option<Monitor>,
    testbed: Option<Testbed>,
    /// The testbed's window.
    window: isize,
    /// Until its end is noted.
    engine: Option<Guarded>,
    /// Its process, and when it started.
    started: Option<(u32, Instant)>,
    /// Whether it has answered, and so has the pipe.
    answers: bool,
}

/// Runs `request`; returns the exit code.
pub fn run(request: &EngineRequest) -> u8 {
    Paths::new(&request.run_id).map_or_else(|o| refuse(&o), |paths| run_in(request, paths, LIMITS))
}

fn run_in(request: &EngineRequest, paths: Paths, limits: Limits) -> u8 {
    // The folder first, so every later way out leaves a report in it.
    if let Err(e) = fs::create_dir(&paths.folder) {
        let reason = if e.kind() == std::io::ErrorKind::AlreadyExists {
            "the run folder exists already: another run has this id"
        } else {
            "the run folder couldn't be made"
        };
        return refuse(&Outcome::new(exit::USAGE, reason));
    }
    let _display = KeepDisplayOn::new();
    let started = kairo_core::time::now_utc();
    let mut ctx = Ctx {
        request,
        paths,
        limits,
        report: EngineReport::new(&request.run_id, started, request.asked()),
        monitor: None,
        testbed: None,
        window: 0,
        engine: None,
        started: None,
        answers: false,
    };
    say(&request.asked().opening(&request.run_id));
    let outcome = ctx.phases();
    ctx.finish(&outcome)
}

/// Prints `text` as it is.
fn say(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

impl Ctx<'_> {
    /// Runs the phases in order; the first that went wrong says why.
    fn phases(&mut self) -> Outcome {
        let saved = self
            .step(Phase::Setup, Self::setup)
            .and_then(|()| self.step(Phase::Testbed, Self::start_testbed))
            .and_then(|()| self.step(Phase::Warmup, Self::warm_up))
            .and_then(|()| self.step(Phase::Engine, Self::start_engine))
            .and_then(|()| self.step(Phase::Saves, Self::save_clips));
        self.stop();
        // Also after a run that was cut short: the clips it has still say something.
        let judged = if self.report.saves.is_empty() {
            Ok(())
        } else {
            self.step(Phase::Verify, Self::verify)
        };
        match saved.and(judged) {
            Ok(()) => Outcome::new(exit::OK, "every save was judged"),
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
            Err(o) if o.reason.contains("limit") => PhaseOutcome::Timeout,
            Err(_) => PhaseOutcome::Failed,
        };
        self.report.phase(phase, start.elapsed().as_secs_f64(), how);
        result
    }

    /// Phase 0: earlier runs, the disk, the programs, whatever else encodes, and the monitor.
    fn setup(&mut self) -> Result<(), Outcome> {
        platform::no_error_dialogs();
        kairo_display::make_dpi_aware();
        let paths = &self.paths;
        self.report.prune = prune::prune(&paths.logs, prune::KEEP_ENGINE, prune::Kind::Engine);
        let refuse = |reason| Err(Outcome::new(exit::REFUSED, reason));
        if prune::delete_clips(&paths.logs) > 0 {
            return refuse("an earlier run's clips can't be deleted: delete them by hand");
        }
        room_for_logs(&paths.logs)?;
        let room = 2 * self.limits.clip * u64::from(self.request.saves);
        if platform::free_bytes(&paths.logs).is_ok_and(|free| free < room) {
            return refuse("too little free space for the clips");
        }
        for (path, reason) in [
            (
                &paths.testbed,
                "testbed.exe isn't deployed beside the harness",
            ),
            (
                &paths.engine,
                "kairo-engine.exe isn't deployed beside the harness",
            ),
            (
                &paths.cli,
                "kairo-cli.exe isn't deployed beside the harness",
            ),
            (
                &paths.verify,
                "kairo-verify.exe isn't deployed beside the harness",
            ),
        ] {
            if !path.is_file() {
                return refuse(reason);
            }
        }
        for (image, reason) in [
            (
                ENGINE,
                "kairo-engine is running already: end it first, the gate needs its own",
            ),
            (
                "ffmpeg.exe",
                "another FFmpeg is running: one encoder session at a time",
            ),
        ] {
            match platform::count_processes_named(image) {
                Ok(0) => {}
                Ok(_) => return refuse(reason),
                Err(_) => return refuse("the running programs can't be listed"),
            }
        }
        // The expected colours are SDR's.
        let monitor = Monitor::find(&self.request.monitor, None, false)?;
        self.report.display = Some(monitor.display_facts());
        self.report.adapter = Some(monitor.adapter_facts());
        self.report.run_tag = Some(run_tag());
        self.monitor = Some(monitor);
        Ok(())
    }

    /// Phase 1: the testbed starts, with its whole pattern and its beeps, and writes its ready
    /// file.
    fn start_testbed(&mut self) -> Result<(), Outcome> {
        let monitor = self.monitor.as_ref().ok_or(NO_MONITOR)?;
        let testbed = self.testbed.insert(Testbed::start(
            &self.paths.testbed,
            &self.paths.folder,
            &Start {
                monitor: &self.request.monitor,
                oled: false,
                picture: Picture::Full { beep: true },
                fps: monitor.fps,
                seconds: engine::testbed_seconds(self.request.saves, self.request.every),
                run_tag: self.report.run_tag.unwrap_or_default(),
            },
        )?);
        let ready = testbed.wait_ready(&monitor.luid(), monitor.refresh_mhz, false)?;
        self.window = ready.hwnd;
        testbed.check_log(&ready)
    }

    /// Phase 2: the testbed settles until a second of its frames is steady, and then runs alone for
    /// as long as a clip is. The engine starts only if it was even, by the measure of the clips.
    fn warm_up(&mut self) -> Result<(), Outcome> {
        let monitor = self.monitor.as_ref().ok_or(NO_MONITOR)?;
        let testbed = self.testbed.as_mut().ok_or(NO_TESTBED)?;
        match testbed.warm_up(monitor.k)? {
            WarmedUp::Steady(facts) => self.report.warmup = Some(facts),
            WarmedUp::Unsteady(why) => return Err(engine::uneven_alone(&why)),
        }
        let seconds = self.limits.alone_s;
        self.wait_until(Instant::now() + Duration::from_secs(seconds.into()))?;
        let alone = self.testbed_over(seconds);
        self.report.testbed_alone = alone.as_ref().and_then(|a| Evenness::new(seconds, a));
        engine::may_start(alone.as_ref())
    }

    /// How even the testbed's frames were over the last `seconds`; `None` if its log doesn't read.
    fn testbed_over(&self, seconds: u32) -> Option<Judgement> {
        let (monitor, testbed) = self.monitor.as_ref().zip(self.testbed.as_ref())?;
        testbed.judge_capture(monitor.k, seconds.max(1))
    }

    /// Phase 3: the engine starts on the testbed's window, records, and its buffer fills.
    fn start_engine(&mut self) -> Result<(), Outcome> {
        let clips = self.paths.folder.join(CLIPS);
        fs::create_dir(&clips)
            .map_err(|_| Outcome::new(exit::FAILED, "the clips' folder couldn't be made"))?;
        let err = output_file(&self.paths.folder, "engine.err")?;
        let own = &self.request.engine_args;
        let start = Instant::now();
        let engine = Command::new(&self.paths.engine)
            .args(engine::engine_args(self.window, &clips, own))
            .current_dir(&self.paths.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| Outcome::new(exit::FAILED, "kairo-engine didn't start"))?;
        self.started = Some((engine.id(), start));
        self.engine = Some(Guarded::new(engine));
        let mut limit = start + self.limits.up;
        loop {
            let status = self.call(&["status"], CALL_S).status();
            self.both_run()?;
            let not_yet = match status {
                Ok(status) => {
                    if !self.answers {
                        self.only_ours()?;
                        self.answers = true;
                    }
                    let facts = self.report.engine.get_or_insert_default();
                    if status.records() && facts.records_after_s.is_none() {
                        facts.records_after_s = Some(seconds(start));
                        limit = Instant::now() + self.limits.fill;
                    }
                    facts.buffer = Some(status.buffer);
                    status.not_yet()
                }
                Err(refusal) if refusal.why == OLD_CLI => {
                    return Err(Outcome::new(exit::FAILED, OLD_CLI));
                }
                Err(refusal) => Some(refusal),
            };
            match not_yet {
                None => return Ok(()),
                Some(refusal) if Instant::now() >= limit => {
                    if refusal.engines {
                        self.blame("it was never ready to save");
                    }
                    let why = "kairo-engine wasn't ready to save within its limit";
                    return Err(Outcome::new(exit::FAILED, why).with(refusal.why.to_owned()));
                }
                Some(_) => self.wait_until(Instant::now() + ASK)?,
            }
        }
    }

    /// The engine failed by itself, whatever its clips are.
    fn blame(&mut self, why: &'static str) {
        let facts = self.report.engine.get_or_insert_default();
        facts.failed.get_or_insert(why);
    }

    /// Phase 4: the saves, each `every` seconds after the one before, or as soon as that is over.
    /// One that fails costs only itself.
    fn save_clips(&mut self) -> Result<(), Outcome> {
        let (first, length) = (Instant::now(), LENGTH_S.to_string());
        for n in 0..self.request.saves {
            self.wait_until(first + Duration::from_secs((n * self.request.every).into()))?;
            let call = self.call(&["save", "--length", &length], self.limits.save_s);
            let mut save = SaveFacts::read(&self.report.saves, &call);
            let clip = save.clip.as_ref();
            let clip = clip.map(|c| self.paths.folder.join(CLIPS).join(&c.file_name));
            if clip.is_some_and(|clip| !clip.is_file()) {
                // Another engine may have saved it. Then it is that one's.
                let _ = self.only_ours();
                save.lose(Refusal::engines("the clip isn't in this run's folder"));
            }
            self.report.saves.push(save);
            // As it stands, should the job be stopped.
            let _ = self.report.write(&self.paths.folder);
        }
        // A clip says that a pause made it short, but not that the PC is still locked.
        let status = self.call(&["status"], CALL_S).status();
        self.both_run()?;
        match status.ok().and_then(|status| status.on_hold()) {
            Some(why) => Err(self.spoiled(&Outcome::new(exit::REFUSED, why))),
            None => Ok(()),
        }
    }

    /// Waits until `deadline`, while both programs run.
    fn wait_until(&mut self, deadline: Instant) -> Result<(), Outcome> {
        loop {
            self.both_run()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(POLL));
        }
    }

    /// Whether both programs run, or why not. The testbed first: once its window is gone, the
    /// engine may end because of that.
    fn both_run(&mut self) -> Result<(), Outcome> {
        let testbed = self.testbed.as_mut().ok_or(NO_TESTBED)?;
        if !testbed.alive() {
            let its_own = testbed.reason_of_end();
            let why = its_own.unwrap_or_else(|| outcome::testbed_ended(""));
            return Err(self.spoiled(&why));
        }
        let Some(status) = self.engine.as_mut().and_then(Guarded::ended) else {
            return Ok(());
        };
        self.engine = None;
        self.note_engine(Some(status), false);
        // It also ends where another one runs already.
        self.only_ours()?;
        let why = if self.report.saves.is_empty() {
            engine::ended_early(code(Some(status)))
        } else {
            Refusal::engines("the engine ended by itself")
        };
        if why.engines {
            self.blame("it ended by itself");
        }
        Err(Outcome::new(exit::FAILED, why.why))
    }

    /// Whether no engine runs but the harness's: another one could have answered, could take a call,
    /// and takes its share of the graphics card.
    fn only_ours(&mut self) -> Result<(), Outcome> {
        // Asked before the count: one that has just ended may be on Windows' list for a moment.
        let ours = self
            .started
            .is_some_and(|(pid, _)| platform::is_named(pid, ENGINE));
        let why = match platform::count_processes_named(ENGINE) {
            Ok(engines) if engines <= usize::from(ours) => return Ok(()),
            Ok(_) => "another kairo-engine started meanwhile",
            Err(_) => "the running programs can't be listed",
        };
        Err(self.spoiled(&Outcome::new(exit::REFUSED, why)))
    }

    /// Nothing in this run says anything of the recorder, because of `why`.
    fn spoiled(&mut self, why: &Outcome) -> Outcome {
        self.report.spoiled.get_or_insert(why.reason);
        why.clone()
    }

    /// kairo-cli with `args`, killed after `limit_s`. It prints less than a pipe holds.
    fn call(&self, args: &[&str], limit_s: u32) -> Call {
        let start = Instant::now();
        let cli = Command::new(&self.paths.cli)
            .args(args)
            .current_dir(&self.paths.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new);
        let Ok(mut cli) = cli else {
            return Call {
                code: Some(1),
                err: "kairo-cli didn't start".to_owned(),
                ..Call::default()
            };
        };
        let status = cli.wait_until(start + Duration::from_secs(limit_s.into()));
        cli.kill();
        Call {
            code: code(status),
            out: printed(cli.child.stdout.take()),
            err: printed(cli.child.stderr.take()),
        }
    }

    /// Phase 5 and its record, also after a start that failed: the engine ends, while the window
    /// that it records is still there, then the testbed. What doesn't end in time is killed.
    fn stop(&mut self) {
        let start = Instant::now();
        // An engine that has ended since the last look did that by itself.
        if let Some((_, since)) = self.started
            && self.both_run().is_ok()
        {
            let seconds = u32::try_from(since.elapsed().as_secs()).unwrap_or(u32::MAX);
            let beside = self.testbed_over(seconds);
            let beside = beside.and_then(|beside| Evenness::new(seconds, &beside));
            self.report.testbed_beside_the_engine = beside;
        }
        let Some(mut testbed) = self.testbed.take() else {
            return;
        };
        testbed.facts.alive_through_capture = testbed.alive();
        let mut killed = false;
        if let Some(mut engine) = self.engine.take() {
            let told = self.tell_the_engine_to_end();
            let wait = if told.is_ok() {
                self.limits.end
            } else {
                Duration::ZERO
            };
            let status = engine.wait_until(Instant::now() + wait);
            let status = status.or_else(|| engine.kill());
            killed = engine.killed;
            self.note_engine(status, killed);
            self.report.engine.get_or_insert_default().ended(told);
        }
        let limit = phases::Phase::Stop.limit_s(0);
        testbed.end_by(Instant::now() + Duration::from_secs(limit.into()));
        let how = if killed || testbed.facts.killed {
            PhaseOutcome::Timeout
        } else {
            PhaseOutcome::Ok
        };
        self.report.testbed = Some(testbed.facts);
        self.report.phase(Phase::Stop, seconds(start), how);
    }

    /// Tells the engine to end, or says why that can't be: kairo-cli reaches whichever engine has the
    /// pipe, and that has to be the harness's.
    fn tell_the_engine_to_end(&mut self) -> Result<(), &'static str> {
        self.only_ours().map_err(|why| why.reason)?;
        if !self.answers {
            return Err("it never answered");
        }
        match self.call(&["shutdown"], CALL_S).done() {
            // An engine that says no, or nothing, was told all the same.
            Err(why) if !why.engines => Err(why.why),
            _ => Ok(()),
        }
    }

    /// What the engine's end was.
    fn note_engine(&mut self, status: Option<ExitStatus>, killed: bool) {
        let err = read_capped(&self.paths.folder.join("engine.err"), PRINTED_MAX);
        let facts = self.report.engine.get_or_insert_default();
        facts.exit_code = code(status);
        facts.killed = killed;
        facts.message = err.and_then(|err| last_line(&err));
    }

    /// Phase 6: kairo-verify's word on every clip, and the clip's end.
    fn verify(&mut self) -> Result<(), Outcome> {
        say(&format!("{HEAD}\n"));
        let mut result = Ok(());
        for at in 0..self.report.saves.len() {
            if let Some(args) = self.report.saves[at].verify_args() {
                let judged = self.judge(at, &args);
                if let Err(why) = &judged {
                    self.report.saves[at].unjudged(why.reason);
                }
                result = result.and(judged);
                delete(&self.paths.folder.join(&args[1]));
            }
            say(&format!("{}\n", self.report.saves[at].row()));
            let _ = self.report.write(&self.paths.folder);
        }
        result
    }

    /// kairo-verify with `args` on the clip of the save at `at`.
    fn judge(&mut self, at: usize, args: &[String]) -> Result<(), Outcome> {
        let stem = self.report.saves[at].stem();
        let err = output_file(&self.paths.folder, &format!("{stem}.err"))?;
        let start = Instant::now();
        let mut verify = Command::new(&self.paths.verify)
            .args(args)
            .current_dir(&self.paths.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "kairo-verify didn't start"))?;
        let limit = phases::Phase::Verify.limit_s(0);
        let status = verify.wait_until(start + Duration::from_secs(limit.into()));
        drop(verify);
        let said = read_capped(&self.paths.folder.join(format!("{stem}.json")), REPORT_MAX);
        let said = said.and_then(|text| serde_json::from_str(&text).ok());
        self.report
            .judge(at, code(status), seconds(start), said.as_ref())
    }

    /// The end: the clips gone, `harness.json`, and its summary on standard output.
    fn finish(mut self, outcome: &Outcome) -> u8 {
        let clips = self.paths.folder.join(CLIPS);
        let damaged = files(&clips);
        let damaged = damaged.iter().filter(|clip| engine::is_damaged(clip));
        self.report.damaged_clips = damaged.count();
        let gone = delete(&clips);
        self.report.skip_the_rest();
        self.report.exit_code = outcome.code;
        self.report.reason = outcome.text();
        self.report.conclude();
        if !gone {
            self.report.exit_code = exit::FAILED;
            self.report.reason =
                "clips with the microphone in them can't be deleted: delete them by hand"
                    .to_owned();
        }
        self.report.ended_utc = kairo_core::time::now_utc();
        self.report.files = files(&self.paths.folder);
        self.report.files.push(report::REPORT.to_owned());
        self.report.files.sort();
        self.report.files.dedup();
        if self.report.write(&self.paths.folder).is_err() {
            self.report.exit_code = exit::INTERNAL;
            self.report.reason = "harness.json couldn't be written".to_owned();
        }
        say(&self.report.summary());
        if self.report.exit_code != exit::OK {
            let _ = writeln!(std::io::stderr(), "kairo-harness: {}", self.report.reason);
        }
        self.report.exit_code
    }
}

const NO_MONITOR: Outcome = Outcome::new(exit::INTERNAL, "no monitor");
const NO_TESTBED: Outcome = Outcome::new(exit::INTERNAL, "no testbed");

/// The seconds since `start`, to the millisecond.
fn seconds(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1_000.0).round() / 1_000.0
}

/// All that a program which has ended wrote into `pipe`.
fn printed(pipe: Option<impl Read>) -> String {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.take(PRINTED_MAX).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe_run::tests::{kill_the_testbed, monitor, once_there, outcomes};
    use serde_json::{Value, json};
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    /// The gate's limits, but no test waits for them.
    const QUICK: Limits = Limits {
        alone_s: 1,
        up: Duration::from_secs(3),
        fill: Duration::from_secs(3),
        save_s: 4,
        end: Duration::from_secs(3),
        clip: 1,
    };

    /// A run in a logs folder of its own, with stand-ins (`examples/stand_in.rs`) for all programs;
    /// all of it is removed with it.
    struct Run {
        request: EngineRequest,
        root: PathBuf,
    }

    impl Run {
        /// One save a second, as many as the script has after the engine's word.
        fn new(name: &str, monitor: &str, script: &[&str]) -> Run {
            let root = format!("kairo-harness-engine-{name}-{}", std::process::id());
            let root = std::env::temp_dir().join(root);
            fs::create_dir_all(root.join("logs")).unwrap();
            fs::create_dir(root.join("bin")).unwrap();
            for program in ["testbed.exe", ENGINE, "kairo-cli.exe", "kairo-verify.exe"] {
                stand_in(&root.join("bin").join(program));
            }
            let request = EngineRequest {
                run_id: "engine-20270105-201500".to_owned(),
                monitor: monitor.to_owned(),
                saves: script.len() as u32 - 1,
                every: 1,
                engine_args: Vec::new(),
            };
            let run = Run { request, root };
            run.says("script", &script.join("\n"));
            if let Ok(found) = Monitor::find(monitor, None, false) {
                run.says(
                    "monitor",
                    &format!("{} {}", found.luid(), found.refresh_mhz),
                );
            }
            run
        }

        /// Writes `text` where the stand-ins look for `file`.
        fn says(&self, file: &str, text: &str) {
            fs::write(self.root.join("bin").join(file), text).unwrap();
        }

        /// What kairo-cli has told the engine's stand-in, if anything.
        fn told(&self) -> Option<String> {
            fs::read_to_string(self.root.join("bin/end")).ok()
        }

        fn folder(&self) -> PathBuf {
            self.root.join("logs").join(&self.request.run_id)
        }

        /// Where the stand-in puts the clip of the save `n`.
        fn clip(&self, n: u32) -> PathBuf {
            let name = format!("2027-01-05_20-15-{n:02}_Test Pattern.mp4");
            self.folder().join(CLIPS).join(name)
        }

        fn paths(&self) -> Paths {
            let bin = self.root.join("bin");
            Paths {
                logs: self.root.join("logs"),
                folder: self.folder(),
                testbed: bin.join("testbed.exe"),
                engine: bin.join(ENGINE),
                cli: bin.join("kairo-cli.exe"),
                verify: bin.join("kairo-verify.exe"),
            }
        }

        /// The exit code, and the report it left. Whatever happened, no clip is left.
        fn go(&self, paths: Paths) -> (u8, Value) {
            let done = self.go_within(paths, QUICK);
            assert!(!self.folder().join(CLIPS).exists());
            done
        }

        fn go_within(&self, paths: Paths, limits: Limits) -> (u8, Value) {
            let code = run_in(&self.request, paths, limits);
            let report = fs::read_to_string(self.folder().join(report::REPORT)).unwrap();
            let report: Value = serde_json::from_str(&report).unwrap();
            eprintln!("{report:#}");
            assert_eq!(report["exit_code"], code);
            (code, report)
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            delete(&self.root);
        }
    }

    /// What cargo built: this test runs from target\debug\deps.
    fn built(file: &str) -> PathBuf {
        std::env::current_exe().unwrap().join("../..").join(file)
    }

    /// The program at `path` is a stand-in from now on.
    fn stand_in(path: &Path) {
        fs::copy(built("examples/stand_in.exe"), path).unwrap();
    }

    /// `key` of each save.
    fn each<'a>(report: &'a Value, key: &str) -> Vec<&'a Value> {
        let saves = report["saves"].as_array().unwrap();
        saves.iter().map(|save| &save[key]).collect()
    }

    fn line(report: &Value) -> &str {
        report["result"].as_str().unwrap()
    }

    #[test]
    fn a_run_from_start_to_verdict() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("whole", &monitor, &["records", "good", "good", "bad"]);
        let (code, report) = run.go(run.paths());
        assert_eq!(code, exit::OK);
        assert_eq!(outcomes(&report), ["ok"; 7]);
        assert_eq!(
            (&report["gate"], &report["verdict"], &report["spoiled"]),
            (&json!(false), &json!("fail"), &Value::Null)
        );
        assert_eq!(report["decided_by"], json!(["clips"]));
        let judged = each(&report, "judged");
        let verdicts: Vec<&Value> = judged.iter().map(|judged| &judged["verdict"]).collect();
        assert_eq!(verdicts, ["pass", "pass", "fail"]);
        assert_eq!(judged[2]["failing"][0]["id"], "cadence.drops_dups");
        for (n, pressed) in (0..).zip(each(&report, "pressed_s")) {
            assert!((pressed.as_f64().unwrap() - f64::from(n)).abs() < 0.9);
        }
        let covers = json!(each(&report, "covers_the_save_before"));
        assert_eq!(covers, json!([null, true, true]));
        assert_eq!(report["listed"][0]["fine"], 3);
        // No earlier clip was left beside the one that was judged, and the testbed was even.
        assert_eq!(report["other_warnings"], json!({}));
        for (part, seconds) in [("testbed_alone", 1), ("testbed_beside_the_engine", 2)] {
            let even = &report[part];
            assert!(even["seconds"].as_u64().unwrap() >= seconds, "{part}");
            assert_eq!(
                (&even["missed"], &even["uneven"]),
                (&json!(0), &Value::Null)
            );
        }
        // Both ended when they were told to, and not before.
        let (engine, testbed) = (&report["engine"], &report["testbed"]);
        assert_eq!(run.told().as_deref(), Some("shutdown"));
        assert_eq!(
            (&engine["exit_code"], &engine["killed"]),
            (&json!(0), &json!(false))
        );
        assert_eq!(
            (&engine["failed"], &engine["not_told"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(testbed["alive_through_capture"], true);
        assert_eq!(testbed["end"], "stdin");
        let files = [
            "engine.err",
            "harness.json",
            "ready.json",
            "testbed.err",
            "testbed.log",
            "verify-01.err",
            "verify-01.json",
            "verify-02.err",
            "verify-02.json",
            "verify-03.err",
            "verify-03.json",
        ];
        assert_eq!(report["files"], json!(files));
    }

    /// One bad save costs only itself. The engine's end is the end of the saves, not of the
    /// judging. The real kairo-verify takes the harness's arguments, and a clip it can't read is
    /// one that fails.
    #[test]
    fn what_goes_wrong_has_a_name() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let script = [
            "records",
            "full",
            "silent",
            "elsewhere",
            "hang",
            "no clip",
            "damaged",
            "crash",
            "good",
        ];
        let run = Run::new("names", &monitor, &script);
        let (code, report) = run.go(Paths {
            verify: built("kairo-verify.exe"),
            ..run.paths()
        });
        assert_eq!(code, exit::FAILED);
        assert_eq!(report["reason"], "the engine ended by itself");
        let [full, hangs] = ["the disk is full", "kairo-cli ran past its limit"];
        let expected = json!([
            full,
            "no clip after 25 s",
            "the clip isn't in this run's folder",
            hangs,
            null,
            "the engine's own check found the clip bad",
            "the engine closed the connection",
        ]);
        assert_eq!(json!(each(&report, "problem")), expected);
        let expected = json!([full, null, null, hangs, null, null, null]);
        assert_eq!(json!(each(&report, "not_counted")), expected);
        assert_eq!(each(&report, "message")[0], "no room");
        // No answer named this one, which went with the rest.
        assert_eq!(report["damaged_clips"], 1);
        let said = "the clip's file was bad twice (duration: 7 s); it is kept";
        assert_eq!(each(&report, "message")[5], said);
        assert_eq!(each(&report, "judged")[4]["verdict"], "error");
        assert_eq!(report["decided_by"], json!(["engine", "clips"]));
        let engine = &report["engine"];
        assert_eq!(
            (&engine["exit_code"], &engine["killed"]),
            (&json!(1), &json!(false))
        );
        assert_eq!(engine["failed"], "it ended by itself");
        assert_eq!(engine["message"], "the stand-in crashed");
        let expected = ["ok", "ok", "ok", "ok", "failed", "ok", "ok"];
        assert_eq!(outcomes(&report), expected);
        // It is gone. Whichever engine has the pipe now is not the harness's to end.
        assert_eq!(run.told().as_deref(), Some("crash"));
    }

    /// Nobody can say then whether the clips' faults are the recorder's.
    #[test]
    fn what_something_else_spoiled_is_not_judged() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let script = [
            "records",
            "bad, uneven",
            "good, uneven",
            "paused",
            "muted",
            "good",
        ];
        let run = Run::new("spoiled", &monitor, &script);
        run.says("testbed", "uneven later");
        let (code, report) = run.go(run.paths());
        assert_eq!(code, exit::OK);
        let not_counted = each(&report, "not_counted");
        let uneven = "the testbed missed frames";
        assert_eq!(not_counted[..2], [uneven, uneven]);
        assert!(not_counted[2].as_str().unwrap().contains("paused"));
        assert!(not_counted[3].as_str().unwrap().contains("microphone"));
        assert!(not_counted[4].is_null());
        assert_eq!(report["verdict"], "not_judged");
        let line = line(&report);
        let why = "the testbed ran evenly until the recorder started, then missed frames (2 of 5 ";
        assert!(
            line.starts_with("NOT JUDGED: ") && line.contains(why),
            "{line}"
        );
        let (alone, beside) = ("testbed_alone", "testbed_beside_the_engine");
        assert_eq!(report[alone]["missed"], 0);
        assert!(report[beside]["missed"].as_u64().unwrap() > 0);
        assert_eq!(report[beside]["uneven"], "the testbed misses frames");
    }

    /// The end is part of the recorder. What the PC was like beats it all the same. A kairo-verify
    /// that can't even start is no word on any clip.
    #[test]
    fn an_engine_that_stays_is_killed_and_a_locked_pc_is_no_verdict() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let script = ["stays", "good", "good, then the PC is locked"];
        let run = Run::new("stays", &monitor, &script);
        run.says("kairo-verify.exe", "no program");
        let (code, report) = run.go(run.paths());
        assert_eq!(run.told().as_deref(), Some("shutdown"));
        let engine = &report["engine"];
        assert_eq!(engine["failed"], "it didn't end when it was told to");
        assert_eq!(
            (&engine["killed"], &engine["not_told"]),
            (&json!(true), &Value::Null)
        );
        let expected = ["ok", "ok", "ok", "ok", "refused", "timeout", "failed"];
        assert_eq!(outcomes(&report), expected);
        for key in ["problem", "not_counted"] {
            assert_eq!(each(&report, key), ["kairo-verify didn't start"; 2]);
        }
        assert_eq!(
            (code, &report["reason"]),
            (exit::REFUSED, &json!("the PC is locked"))
        );
        assert!(line(&report).starts_with("NOT JUDGED: the PC is locked; 2 saves"));
    }

    /// A clip that a player holds open stays, and only that one, also of those that no answer named.
    /// It is said at the end of the run, and the next run doesn't start beside it. The engine that
    /// crashed at its end is no pass.
    #[test]
    fn clips_that_cannot_be_deleted_are_said() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let mut run = Run::new("held", &monitor, &["dirty", "good", "good", "good"]);
        let (held, watched) = (run.clip(2), run.clip(2));
        let unnamed = run.clip(4);
        let after = unnamed.clone();
        let holder = once_there(watched, move || {
            fs::write(after, "good")?;
            // Others may read and write it then, but not delete it.
            File::options().read(true).share_mode(3).open(held)
        });
        let (code, report) = run.go_within(run.paths(), QUICK);
        let open = holder.join().unwrap().unwrap();
        assert_eq!(code, exit::FAILED);
        let reason = "clips with the microphone in them can't be deleted: delete them by hand";
        assert_eq!(report["reason"], reason);
        assert_eq!(
            [1, 2, 3].map(|n| run.clip(n).exists()),
            [false, true, false]
        );
        assert!(!unnamed.exists());
        assert_eq!(report["other_warnings"], json!({"earlier.clips": 1}));
        assert_eq!(report["engine"]["exit_code"], 0xC000_0005_u32.cast_signed());
        assert_eq!(report["decided_by"], json!(["engine"]));
        let why = "FAILED by the engine (it ended with an error when it was told to end); ";
        assert!(line(&report).starts_with(why), "{}", line(&report));
        let clips = run.folder().join(CLIPS);
        run.request.run_id = "engine-20270105-201600".to_owned();
        let (code, report) = run.go(run.paths());
        assert_eq!(code, exit::REFUSED);
        let reason = "an earlier run's clips can't be deleted: delete them by hand";
        assert_eq!(report["reason"], reason);
        assert_eq!(outcomes(&report)[..2], ["refused", "skipped"]);
        drop(open);
        assert_eq!(prune::delete_clips(&run.paths().logs), 0);
        assert!(!clips.exists());
    }

    /// Whether it answers or not, it had its time and never recorded. One that never answered isn't
    /// told to end: kairo-cli would tell whichever engine has the pipe.
    #[test]
    fn an_engine_that_never_records_is_killed_and_fails() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        for (how, why, told, not_told) in [
            ("hangs", "its state is idle", Some("shutdown"), Value::Null),
            (
                "mute",
                "the engine isn't running",
                None,
                json!("it never answered"),
            ),
        ] {
            let run = Run::new(how, &monitor, &[how, "good"]);
            let (code, report) = run.go(run.paths());
            assert_eq!(code, exit::FAILED);
            let reason = format!("kairo-engine wasn't ready to save within its limit: {why}");
            assert_eq!(report["reason"], reason);
            let result = "FAILED by the engine (it was never ready to save); 1 save: ";
            assert!(line(&report).starts_with(result), "{}", line(&report));
            assert_eq!(run.told().as_deref(), told, "{how}");
            let engine = &report["engine"];
            assert_eq!(
                (&engine["killed"], &engine["not_told"]),
                (&json!(true), &not_told)
            );
            let expected = ["ok", "ok", "ok", "timeout", "skipped", "timeout", "skipped"];
            assert_eq!(outcomes(&report), expected);
            assert_eq!(platform::count_processes_named(ENGINE).unwrap(), 0);
        }
    }

    /// Its clip is there, and good, but it isn't there any more. Nor is kairo-verify's word on the
    /// save before, which is no fault of the recorder's.
    #[test]
    fn an_engine_that_ends_right_after_the_last_save_fails() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let script = ["records", "no report", "good, then the engine ends"];
        let run = Run::new("last", &monitor, &script);
        let (code, report) = run.go(run.paths());
        assert_eq!(code, exit::FAILED);
        assert_eq!(report["reason"], "the engine ended by itself");
        assert_eq!(report["decided_by"], json!(["engine"]));
        assert_eq!(report["engine"]["exit_code"], 0);
        assert_eq!(run.told().as_deref(), Some("quit"));
        let without = json!(["kairo-verify wrote no report", null]);
        assert_eq!(json!(each(&report, "problem")), without);
        assert_eq!(json!(each(&report, "not_counted")), without);
        assert_eq!(each(&report, "judged")[0]["exit_code"], 3);
        assert_eq!(each(&report, "judged")[1]["verdict"], "pass");
        assert_eq!(outcomes(&report)[4..], ["failed", "ok", "failed"]);
    }

    /// The real kairo-engine takes the harness's arguments. The testbed's stand-in has no window, so
    /// the engine doesn't find it, says so and ends, and the harness understands its exit code.
    #[test]
    fn an_engine_that_ends_before_it_records_says_why() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("early", &monitor, &["records", "good"]);
        let (code, report) = run.go(Paths {
            engine: built(ENGINE),
            ..run.paths()
        });
        assert_eq!(code, exit::FAILED);
        let reason = "kairo-engine didn't find the testbed's window";
        assert_eq!(report["reason"], reason);
        let engine = &report["engine"];
        let said = "kairo-engine: the window or monitor isn't there";
        assert_eq!(
            (&engine["exit_code"], &engine["message"]),
            (&json!(3), &json!(said))
        );
        assert_eq!(report["decided_by"], json!(["engine"]));
    }

    /// The engine doesn't start beside a testbed that would spoil its clips.
    #[test]
    fn the_testbed_has_to_be_even_on_its_own() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let before = "the testbed wasn't steady before the recorder started, so run it again: ";
        for (how, why) in [
            ("uneven", before),
            (
                "no times",
                "the testbed can't tell when its frames were shown",
            ),
        ] {
            let run = Run::new(how, &monitor, &["records", "good"]);
            run.says("testbed", how);
            let (code, report) = run.go(run.paths());
            assert_eq!(code, exit::REFUSED);
            let reason = report["reason"].as_str().unwrap();
            assert!(reason.starts_with(why), "{reason}");
            assert!(line(&report).starts_with(&format!("NOT JUDGED: {reason}; 1 save: ")));
            assert_eq!(outcomes(&report)[2..5], ["refused", "skipped", "skipped"]);
            assert!(report["engine"].is_null() && !run.folder().join("engine.err").exists());
            assert_eq!(report["testbed"]["end"], "stdin");
        }
    }

    /// The real testbed takes the harness's arguments, and what its log says decides whether the
    /// engine starts. GitHub's Windows machine loses frames, so there it doesn't.
    #[test]
    fn the_real_testbed_decides_whether_the_engine_starts() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("real", &monitor, &["records", "good"]);
        let (code, report) = run.go(Paths {
            testbed: built("testbed.exe"),
            ..run.paths()
        });
        assert_eq!(report["testbed"]["end"], "stdin");
        if code == exit::OK {
            assert_eq!(outcomes(&report), ["ok"; 7]);
        } else {
            assert_eq!(code, exit::REFUSED);
            let reason = report["reason"].as_str().unwrap();
            assert!(
                reason.starts_with("the testbed wasn't steady before"),
                "{reason}"
            );
            assert!(report["engine"].is_null());
        }
    }

    /// Without its window nothing can be said of the recorder.
    #[test]
    fn a_testbed_that_dies_ends_the_run() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let mut script = vec!["records"];
        script.resize(21, "good");
        let run = Run::new("dies", &monitor, &script);
        let killer = once_there(run.clip(2), kill_the_testbed);
        let (code, report) = run.go(run.paths());
        killer.join().unwrap().unwrap();
        assert_eq!(code, exit::FAILED);
        assert_eq!(report["reason"], "the testbed ended during the run");
        assert_eq!(report["spoiled"], report["reason"]);
        assert_eq!(report["verdict"], "not_judged");
        assert_eq!(report["testbed"]["alive_through_capture"], false);
        assert!(report["testbed_beside_the_engine"].is_null());
        assert_eq!(report["engine"]["killed"], false);
        let judged = each(&report, "judged");
        assert!((2..20).contains(&judged.len()));
        assert!(judged.iter().all(|judged| judged["verdict"] == "pass"));
    }

    /// Whether it is there before the harness's engine answers or comes later: nothing is judged,
    /// the harness's own is killed, and the other is never told to end.
    #[test]
    fn a_second_engine_spoils_the_run_and_is_left_alone() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        for (name, early) in [("second", true), ("later", false)] {
            let run = Run::new(name, &monitor, &["records", "good", "good", "good"]);
            let theirs = run.root.join("theirs");
            fs::create_dir(&theirs).unwrap();
            fs::write(theirs.join("script"), "records").unwrap();
            stand_in(&theirs.join(ENGINE));
            // The testbed settles for 3 s once its ready file is there.
            let ready = run.folder().join("ready.json");
            let when = if early { ready } else { run.clip(1) };
            let mut other = Command::new(theirs.join(ENGINE));
            other.args(["--window", "1", "--out", "."]);
            let other = once_there(when, move || other.spawn().map(Guarded::new));
            let (code, report) = run.go(run.paths());
            let mut other = other.join().unwrap().unwrap();
            assert!(other.ended().is_none(), "{name}");
            other.kill();
            assert_eq!(
                (run.told(), theirs.join("end").exists()),
                (None, false),
                "{name}"
            );
            let why = "another kairo-engine started meanwhile";
            assert_eq!(report["spoiled"], why, "{name}");
            let engine = &report["engine"];
            assert_eq!(
                (&engine["killed"], &engine["not_told"]),
                (&json!(true), &json!(why))
            );
            assert_eq!(engine["failed"], Value::Null, "{name}");
            assert!(line(&report).starts_with(&format!("NOT JUDGED: {why}; 3 saves")));
            // Its first answer comes too late for any save, or every save was judged.
            let expected = if early {
                (exit::REFUSED, 0)
            } else {
                (exit::OK, 3)
            };
            assert_eq!((code, each(&report, "n").len()), expected, "{name}");
        }
    }

    /// Nothing starts, the report says why, and other programs are left alone.
    #[test]
    fn a_refusal_leaves_a_report_and_the_pc_as_it_was() {
        let _alone = platform::desktop();
        let run = Run::new("refused", "\\\\?\\DISPLAY#NOWHERE", &["records", "good"]);
        let refused_within = |paths: Paths, limits: Limits| {
            let (code, report) = run.go_within(paths, limits);
            assert_eq!(code, exit::REFUSED);
            assert_eq!(outcomes(&report)[..2], ["refused", "skipped"]);
            assert_eq!(report["files"], json!(["harness.json"]));
            fs::remove_dir_all(run.folder()).unwrap();
            report["reason"].as_str().unwrap().to_owned()
        };
        let refused = |paths: Paths| refused_within(paths, QUICK);
        // A clip that an earlier run left, since the PC went down.
        let earlier = run.root.join("logs/engine-20270104-201500").join(CLIPS);
        fs::create_dir_all(&earlier).unwrap();
        fs::write(earlier.join("a.mp4"), "good").unwrap();
        // A disk never has room for clips of an exabyte.
        let huge = Limits {
            clip: 1 << 60,
            ..QUICK
        };
        let reason = refused_within(run.paths(), huge);
        assert_eq!(reason, "too little free space for the clips");
        assert!(!earlier.exists());
        let nowhere = || run.root.join("nowhere.exe");
        for (missing, paths) in [
            (
                "testbed.exe",
                Paths {
                    testbed: nowhere(),
                    ..run.paths()
                },
            ),
            (
                "kairo-engine.exe",
                Paths {
                    engine: nowhere(),
                    ..run.paths()
                },
            ),
            (
                "kairo-cli.exe",
                Paths {
                    cli: nowhere(),
                    ..run.paths()
                },
            ),
            (
                "kairo-verify.exe",
                Paths {
                    verify: nowhere(),
                    ..run.paths()
                },
            ),
        ] {
            let reason = refused(paths);
            assert_eq!(
                reason,
                format!("{missing} isn't deployed beside the harness")
            );
        }
        let ffmpeg = run.root.join("bin/ffmpeg.exe");
        stand_in(&ffmpeg);
        for (program, why) in [
            (run.paths().engine, "kairo-engine is running already"),
            (ffmpeg, "another FFmpeg is running"),
        ] {
            let mut other = Command::new(program);
            let other = other.args(["--window", "1", "--out", "."]).spawn();
            let mut other = Guarded::new(other.unwrap());
            let reason = refused(run.paths());
            assert!(reason.starts_with(why), "{reason}");
            assert!(other.ended().is_none(), "{why}");
            other.kill();
        }
        assert_eq!(
            refused(run.paths()),
            "the monitor isn't connected or active"
        );
        // An id that was used: the earlier run's folder stays as it is.
        fs::create_dir(run.folder()).unwrap();
        fs::write(run.folder().join(report::REPORT), "earlier").unwrap();
        assert_eq!(run_in(&run.request, run.paths(), QUICK), exit::USAGE);
        let kept = fs::read_to_string(run.folder().join(report::REPORT)).unwrap();
        assert_eq!(kept, "earlier");
    }
}
