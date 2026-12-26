// SPDX-License-Identifier: GPL-3.0-or-later
//! `probe`, gate 3's traces (docs/research/16-verify-testbed/README.md §8.7; the pure parts are
//! `crate::probe`): setup, the testbed and its warm-up as `run` has them, kairo-wgc-probe's trace,
//! the testbed's stop, kairo-wgc-probe's capability report and the check of the trace, each phase
//! within its limit, in a new folder in the logs folder; every way out of a phase that made the
//! folder leaves `harness.json` in it. Each child runs with no console window, its output in files
//! in the folder, and is killed and reaped before the harness exits.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kairo_core::layout::{DEFAULT_ROOT, Layout};
use kairo_window::platform::KeepDisplayOn;

use crate::cli::ProbeRequest;
use crate::outcome::{self, Outcome};
use crate::phases::{self, exit};
use crate::platform::{self, CREATE_NO_WINDOW};
use crate::probe::{self, Asked, Phase, ProbeFacts, ProbeReport, Summary, TRACE};
use crate::prune;
use crate::report::{self, PhaseOutcome, last_line};
use crate::run::{Guarded, POLL, code, files, output_file, read_capped, room_for_logs};
use crate::testbed::{Picture, Start};
use crate::testbed_run::{Monitor, Testbed, WarmedUp, run_tag};

/// The most of a trace the harness reads: the longest is about 9 MB.
const TRACE_MAX: u64 = 64 << 20;
/// The most of what kairo-wgc-probe prints that the harness reads.
const PRINTED_MAX: u64 = 1 << 20;

/// Where the programs and folders are.
struct Paths {
    logs: PathBuf,
    folder: PathBuf,
    testbed: PathBuf,
    probe: PathBuf,
}

impl Paths {
    fn new(run_id: &str) -> Result<Paths, Outcome> {
        let logs = PathBuf::from(Layout::new(DEFAULT_ROOT).logs_dir());
        let exe = std::env::current_exe()
            .map_err(|_| Outcome::new(exit::INTERNAL, "the harness can't find itself"))?;
        Ok(Paths {
            folder: logs.join(run_id),
            logs,
            testbed: exe.with_file_name("testbed.exe"),
            probe: exe.with_file_name("kairo-wgc-probe.exe"),
        })
    }

    /// kairo-wgc-probe with `args`, its output in `<name>.json` and `<name>.err`, until it ends. It
    /// is killed once `limit_s` has passed, or when `needed` says that its work is for nothing.
    fn wgc_probe(
        &self,
        name: &str,
        args: &[String],
        limit_s: u32,
        mut needed: impl FnMut() -> bool,
    ) -> Result<ProbeFacts, Outcome> {
        let out = output_file(&self.folder, &format!("{name}.json"))?;
        let err_name = format!("{name}.err");
        let err = output_file(&self.folder, &err_name)?;
        let start = Instant::now();
        let mut child = Command::new(&self.probe)
            .args(args)
            .current_dir(&self.folder)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "kairo-wgc-probe didn't start"))?;
        let limit = start + Duration::from_secs(limit_s.into());
        let mut status = None;
        while status.is_none() && Instant::now() < limit && needed() {
            status = child.wait_until(limit.min(Instant::now() + POLL));
        }
        if status.is_none() {
            child.kill();
        }
        Ok(ProbeFacts {
            exit_code: code(status),
            killed: child.killed,
            seconds: (start.elapsed().as_secs_f64() * 1_000.0).round() / 1_000.0,
            message: read_capped(&self.folder.join(err_name), PRINTED_MAX)
                .and_then(|e| last_line(&e)),
        })
    }

    /// What kairo-wgc-probe printed into `<name>.json`.
    fn printed(&self, name: &str) -> Option<String> {
        read_capped(&self.folder.join(format!("{name}.json")), PRINTED_MAX)
    }
}

/// What the run found and holds.
struct Ctx<'a> {
    request: &'a ProbeRequest,
    paths: Paths,
    report: ProbeReport,
    monitor: Option<Monitor>,
    testbed: Option<Testbed>,
    /// When the testbed started.
    since: Instant,
    /// What `kairo-wgc-probe trace` printed.
    summary: Option<Summary>,
}

/// Runs `request`; returns the exit code.
pub fn run(request: &ProbeRequest) -> u8 {
    match Paths::new(&request.run_id) {
        Ok(paths) => run_in(request, paths),
        Err(o) => {
            complain(o.reason);
            o.code
        }
    }
}

fn run_in(request: &ProbeRequest, paths: Paths) -> u8 {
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
    let asked = Asked {
        seconds: request.seconds,
        oled: request.oled,
        probe_args: request.probe_args.clone(),
    };
    let mut ctx = Ctx {
        request,
        paths,
        report: ProbeReport::new(&request.run_id, kairo_core::time::now_utc(), asked),
        monitor: None,
        testbed: None,
        since: Instant::now(),
        summary: None,
    };
    let outcome = ctx.phases();
    ctx.finish(&outcome)
}

fn complain(reason: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "kairo-harness: {reason}");
}

impl Ctx<'_> {
    /// Runs the phases in order; the first that went wrong says why.
    fn phases(&mut self) -> Outcome {
        if let Err(o) = self.step(Phase::Setup, Self::setup) {
            return o;
        }
        let traced = self
            .step(Phase::Testbed, Self::start_testbed)
            .and_then(|()| self.step(Phase::Warmup, Self::warm_up))
            .and_then(|()| self.step(Phase::Trace, Self::trace));
        self.stop();
        // What the PC can do is worth knowing after a trace that failed, too.
        let caps = self.step(Phase::Caps, Self::caps);
        let checked = traced.and_then(|()| self.step(Phase::Check, Self::check));
        match checked.and(caps) {
            Ok(()) => Outcome::new(exit::OK, "the trace was checked"),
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

    /// Phase 0: pruning, the disk, the programs and the monitor.
    fn setup(&mut self) -> Result<(), Outcome> {
        platform::no_error_dialogs();
        kairo_display::make_dpi_aware();
        self.report.prune = prune::prune(&self.paths.logs, prune::KEEP_PROBE, prune::Kind::Probe);
        room_for_logs(&self.paths.logs)?;
        for (path, reason) in [
            (
                &self.paths.testbed,
                "testbed.exe isn't deployed beside the harness",
            ),
            (
                &self.paths.probe,
                "kairo-wgc-probe.exe isn't deployed beside the harness",
            ),
        ] {
            if !path.is_file() {
                return Err(Outcome::new(exit::REFUSED, reason));
            }
        }
        // In HDR too: only a clip's expected colours need SDR.
        let monitor = Monitor::find(&self.request.monitor, None, true)?;
        self.report.display = Some(monitor.display_facts());
        self.report.adapter = Some(monitor.adapter_facts());
        self.report.run_tag = Some(run_tag());
        self.monitor = Some(monitor);
        Ok(())
    }

    /// Phase 1: the testbed starts, with the motion pattern only, and writes its ready file.
    fn start_testbed(&mut self) -> Result<(), Outcome> {
        let monitor = self.monitor.as_ref().ok_or(NO_MONITOR)?;
        self.since = Instant::now();
        let testbed = self.testbed.insert(Testbed::start(
            &self.paths.testbed,
            &self.paths.folder,
            &Start {
                monitor: &self.request.monitor,
                oled: self.request.oled,
                picture: Picture::Motion,
                fps: monitor.fps,
                seconds: phases::testbed_seconds(self.request.seconds),
                run_tag: self.report.run_tag.unwrap_or_default(),
            },
        )?);
        let ready = testbed.wait_ready(&monitor.luid(), monitor.refresh_mhz, true)?;
        testbed.check_log(&ready)
    }

    /// Phase 2: the testbed settles until a second of its frames is steady. If none is, the trace
    /// is taken all the same, and the report says so: it shows what capture makes of a picture that
    /// skips, and time at the owner's PC is too rare to come back without one.
    fn warm_up(&mut self) -> Result<(), Outcome> {
        let monitor = self.monitor.as_ref().ok_or(NO_MONITOR)?;
        let testbed = self.testbed.as_mut().ok_or(NO_TESTBED)?;
        match testbed.warm_up(monitor.k)? {
            WarmedUp::Steady(facts) => self.report.warmup = Some(facts),
            WarmedUp::Unsteady(why) => self.report.unsteady = Some(why.text()),
        }
        Ok(())
    }

    /// Phase 3: kairo-wgc-probe traces the monitor while the testbed moves.
    fn trace(&mut self) -> Result<(), Outcome> {
        let request = self.request;
        let seconds = probe::trace_seconds(request.seconds, request.oled, self.since.elapsed());
        self.report.trace_seconds = Some(seconds);
        let args = probe::trace_args(&request.monitor, seconds, &request.probe_args);
        let testbed = self.testbed.as_mut().ok_or(NO_TESTBED)?;
        let limit = Phase::Trace.limit_s(seconds);
        let probe = self
            .paths
            .wgc_probe("probe", &args, limit, || testbed.alive())?;
        let ended = probe.exit_code;
        self.report.trace = Some(probe);
        // Once the testbed is gone, the trace is of a desktop that may not move.
        let moving = testbed.alive();
        testbed.facts.alive_through_capture = moving;
        if !moving {
            let its_own = testbed.reason_of_end();
            return Err(its_own.unwrap_or_else(|| outcome::testbed_ended("")));
        }
        probe::trace_outcome(ended)?;
        let summary = self
            .paths
            .printed("probe")
            .and_then(|text| Summary::parse(&text))
            .ok_or(Outcome::new(
                exit::FAILED,
                "kairo-wgc-probe printed no summary",
            ))?;
        self.report.possibly_frozen = Some(summary.possibly_frozen);
        self.report.borderless = Some(summary.setup.borderless.clone());
        let used = summary.setup.adapter_luid.clone();
        self.summary = Some(summary);
        self.report.captured_on(&used, request.software())
    }

    /// Phase 4: the testbed's standard input closes, and it ends its log; killed at the limit.
    fn stop(&mut self) {
        let start = Instant::now();
        let Some(testbed) = self.testbed.as_mut() else {
            return;
        };
        testbed.end_by(start + Duration::from_secs(Phase::Stop.limit_s(0).into()));
        let how = if testbed.facts.killed {
            PhaseOutcome::Timeout
        } else {
            PhaseOutcome::Ok
        };
        self.report
            .phase(Phase::Stop, start.elapsed().as_secs_f64(), how);
    }

    /// Phase 5: what the PC can do.
    fn caps(&mut self) -> Result<(), Outcome> {
        let limit = Phase::Caps.limit_s(0);
        let caps = self
            .paths
            .wgc_probe("caps", &["caps".to_owned()], limit, || true)?;
        let ended = caps.exit_code;
        self.report.caps = Some(caps);
        probe::caps_outcome(ended, self.paths.printed("caps").as_deref())
    }

    /// Phase 6: the trace, parsed and replayed. What it finds is a verdict, not a failure.
    fn check(&mut self) -> Result<(), Outcome> {
        let trace = read_capped(&self.paths.folder.join(TRACE), TRACE_MAX);
        let (Some(trace), Some(summary)) = (trace, &self.summary) else {
            return Err(Outcome::new(
                exit::FAILED,
                "kairo-wgc-probe's trace is missing",
            ));
        };
        self.report.judge(probe::check(&trace, summary));
        Ok(())
    }

    /// The end: leftovers killed, `harness.json` and the summary.
    fn finish(mut self, outcome: &Outcome) -> u8 {
        use std::io::Write;
        if let Some(mut testbed) = self.testbed.take() {
            testbed.end_by(Instant::now());
            self.report.testbed = Some(testbed.facts);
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

const NO_MONITOR: Outcome = Outcome::new(exit::INTERNAL, "no monitor");
const NO_TESTBED: Outcome = Outcome::new(exit::INTERNAL, "no testbed");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const RUN: &str = "probe-20261226-201500";

    /// A run in a logs folder of its own, removed with it, with the programs cargo built.
    struct Run {
        request: ProbeRequest,
        logs: PathBuf,
        bin: PathBuf,
    }

    impl Run {
        fn new(name: &str, monitor: &str, seconds: u32) -> Run {
            let logs = format!("kairo-harness-{name}-{}", std::process::id());
            let logs = std::env::temp_dir().join(logs);
            fs::create_dir_all(&logs).unwrap();
            Run {
                request: ProbeRequest {
                    run_id: RUN.to_owned(),
                    monitor: monitor.to_owned(),
                    seconds,
                    oled: true,
                    probe_args: ["--device", "software"].map(str::to_owned).to_vec(),
                },
                logs,
                // This test runs from target\debug\deps.
                bin: std::env::current_exe().unwrap().join("../.."),
            }
        }

        fn folder(&self) -> PathBuf {
            self.logs.join(RUN)
        }

        /// The exit code, and the report it left.
        fn go(&self) -> (u8, Value) {
            let paths = Paths {
                logs: self.logs.clone(),
                folder: self.folder(),
                testbed: self.bin.join("testbed.exe"),
                probe: self.bin.join("kairo-wgc-probe.exe"),
            };
            let code = run_in(&self.request, paths);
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

    /// How each phase went, in order.
    fn outcomes(report: &Value) -> Vec<&str> {
        let phases = report["phases"].as_array().unwrap();
        let outcomes = phases.iter().map(|p| p["outcome"].as_str().unwrap());
        outcomes.collect()
    }

    /// CI's monitor. Only there (`KAIRO_CI_DESKTOP`): the testbed covers the whole screen.
    fn monitor() -> Option<String> {
        if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
            eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
            return None;
        }
        kairo_display::make_dpi_aware();
        let targets = kairo_display::targets().unwrap();
        let primary = targets.into_iter().find(|t| t.primary).unwrap();
        Some(primary.device_path)
    }

    /// Every phase, with the real testbed and kairo-wgc-probe. That machine loses frames, so a
    /// steady second is not a must here, but the report has to say which it was.
    #[test]
    fn a_trace_from_start_to_report() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("trace", &monitor, 4);
        let (code, report) = run.go();
        eprintln!("{report:#}");
        assert_eq!(code, exit::OK);
        assert_eq!(outcomes(&report), ["ok"; 7]);
        let check = &report["check"];
        assert!(check["whole"] == true && check["replays"] == true);
        assert!(check["frames"].as_u64().unwrap() > 0);
        assert_eq!(report["trace_seconds"], 4);
        assert_ne!(report["warmup"].is_null(), report["unsteady"].is_null());
        // It outlived the trace, and ended because the harness said so.
        assert_eq!(report["testbed"]["alive_through_capture"], true);
        assert_eq!(report["testbed"]["end"], "stdin");
        let files = [
            "caps.err",
            "caps.json",
            "harness.json",
            "probe.err",
            "probe.json",
            "probe.trace",
            "ready.json",
            "testbed.err",
            "testbed.log",
        ];
        assert_eq!(report["files"], serde_json::json!(files));
    }

    /// The testbed dies while it is traced: the probe is stopped, the rest still happens.
    #[test]
    fn a_testbed_that_dies_ends_the_trace_and_the_report_says_so() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("dies", &monitor, 60);
        let trace = run.folder().join(TRACE);
        let killer = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(60);
            while !trace.exists() && Instant::now() < until {
                std::thread::sleep(POLL);
            }
            let mut taskkill = Command::new("taskkill.exe");
            taskkill.args(["/F", "/IM", "testbed.exe"]).output()
        });
        let start = Instant::now();
        let (code, report) = run.go();
        killer.join().unwrap().unwrap();
        assert_eq!(code, exit::FAILED, "{report:#}");
        assert_eq!(report["reason"], "the testbed ended during the run");
        assert!(start.elapsed() < Duration::from_secs(60), "{report:#}");
        assert!(report["trace"]["killed"] == true && report["check"].is_null());
        let expected = ["ok", "ok", "ok", "failed", "ok", "ok", "skipped"];
        assert_eq!(outcomes(&report), expected);
    }

    /// Whatever the PC refuses, the report says it. Nothing starts.
    #[test]
    fn a_refusal_leaves_a_report() {
        let nowhere = "\\\\?\\DISPLAY#NOWHERE";
        let mut run = Run::new("refused", nowhere, 4);
        run.bin = run.logs.clone();
        for missing in ["testbed.exe", "kairo-wgc-probe.exe", ""] {
            let (code, report) = run.go();
            assert_eq!(code, exit::REFUSED);
            let reason = report["reason"].as_str().unwrap();
            if missing.is_empty() {
                assert_eq!(reason, "the monitor isn't connected or active");
            } else {
                assert!(reason.starts_with(missing), "{reason}");
                fs::write(run.logs.join(missing), "").unwrap();
            }
            let mut expected = ["skipped"; 7];
            expected[0] = "refused";
            assert_eq!(outcomes(&report), expected);
            assert_eq!(report["files"], serde_json::json!(["harness.json"]));
            assert!(!run.folder().join("testbed.log").exists());
            fs::remove_dir_all(run.folder()).unwrap();
        }
        // An id that was used: the earlier run's folder stays as it is.
        fs::create_dir(run.folder()).unwrap();
        fs::write(run.folder().join(report::REPORT), "earlier").unwrap();
        let paths = Paths {
            logs: run.logs.clone(),
            folder: run.folder(),
            testbed: run.bin.clone(),
            probe: run.bin.clone(),
        };
        assert_eq!(run_in(&run.request, paths), exit::USAGE);
        let kept = fs::read_to_string(run.folder().join(report::REPORT)).unwrap();
        assert_eq!(kept, "earlier");
    }
}
