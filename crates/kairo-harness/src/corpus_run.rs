// SPDX-License-Identifier: GPL-3.0-or-later
//! `corpus`, gate 1's PC corpus (docs/research/16-verify-testbed/README.md §7.2–7.5; the pure
//! parts are `crate::corpus`): setup, kairo-verify's build, kairo-verify's check and the report,
//! each phase within its limit, in a new folder in the logs folder; every way out of a phase that
//! made the folder leaves `harness.json` in it. kairo-verify runs with no console window, its
//! output in files in the folder, and is killed at its phase's limit or after
//! [`crate::corpus::STALL_S`] without a line; its FFmpeg, one session at a time, reads its
//! frames from kairo-verify, so it ends when kairo-verify does unless AMF itself hangs. The
//! harness then ends all the same, and `kairo-devrun`, which gives what a job leaves behind 10 s,
//! ends that FFmpeg with the job. It shows nothing on any screen and holds no display on: a corpus
//! encodes `synth`'s frames, never the testbed's.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kairo_core::layout::{DEFAULT_ROOT, Layout};
use serde_json::Value;

use crate::cli::CorpusRequest;
use crate::corpus::{
    self, Asked, CORPUS, CORPUS_REPORT, CorpusReport, Ended, FREE_MIN, GOOD_SESSIONS, Phase,
    SPACING, STALL_S, StepFacts,
};
use crate::ffmpeg_log;
use crate::outcome::Outcome;
use crate::phases::exit;
use crate::platform::{self, CREATE_NO_WINDOW};
use crate::prune;
use crate::report::{self, AdapterFacts, PhaseOutcome, last_line};
use crate::run::{
    Guarded, LOG_MAX, REPORT_MAX, code, files, has_h264_metadata, output_file, read_capped,
};

/// How often a long phase looks at its child and its output again.
const PROGRESS_POLL: Duration = Duration::from_millis(250);

/// Where the programs and folders are.
struct Paths {
    logs: PathBuf,
    folder: PathBuf,
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    pin: PathBuf,
    verify: PathBuf,
}

impl Paths {
    fn new(run_id: &str) -> Result<Paths, Outcome> {
        let layout = Layout::new(DEFAULT_ROOT);
        let exe = std::env::current_exe()
            .map_err(|_| Outcome::new(exit::INTERNAL, "the harness can't find itself"))?;
        let bin = exe.parent().ok_or(Outcome::new(
            exit::INTERNAL,
            "the harness can't find its folder",
        ))?;
        let logs = PathBuf::from(layout.logs_dir());
        let tools = PathBuf::from(layout.tools_dir()).join("ffmpeg");
        Ok(Paths {
            folder: logs.join(run_id),
            logs,
            ffmpeg: tools.join("bin").join("ffmpeg.exe"),
            ffprobe: tools.join("bin").join("ffprobe.exe"),
            pin: tools.join("KAIRO-PIN.json"),
            verify: bin.join("kairo-verify.exe"),
        })
    }

    /// The corpus folder kairo-verify makes.
    fn corpus(&self) -> PathBuf {
        self.folder.join(CORPUS)
    }
}

/// What the run found and holds.
struct Ctx<'a> {
    request: &'a CorpusRequest,
    paths: Paths,
    report: CorpusReport,
    adapter_index: u32,
    device: String,
    /// When the setup found no FFmpeg running: the first encoder session waits [`SPACING`]
    /// from it.
    no_ffmpeg_since: Option<Instant>,
}

/// Runs `request`; returns the exit code.
pub fn run(request: &CorpusRequest) -> u8 {
    use std::io::Write;
    if request.oled {
        // Patterns and harness runs belong on the 180 Hz monitor (M1:43, README §4.11).
        let _ = writeln!(
            std::io::stderr(),
            "kairo-harness: the OLED is refused: a corpus is the 180 Hz monitor's adapter's"
        );
        return exit::REFUSED;
    }
    let paths = match Paths::new(&request.run_id) {
        Ok(paths) => paths,
        Err(o) => {
            let _ = writeln!(std::io::stderr(), "kairo-harness: {}", o.reason);
            return o.code;
        }
    };
    // The folder first, so every later way out leaves a report in it.
    if let Err(e) = fs::create_dir(&paths.folder) {
        let reason = if e.kind() == std::io::ErrorKind::AlreadyExists {
            "the run folder exists already: another run has this id"
        } else {
            "the run folder couldn't be made"
        };
        let _ = writeln!(std::io::stderr(), "kairo-harness: {reason}");
        return exit::USAGE;
    }
    let asked = Asked {
        presets: request.presets.iter().map(|p| p.preset()).collect(),
        finishing: request.finishing,
    };
    let mut ctx = Ctx {
        request,
        paths,
        report: CorpusReport::new(&request.run_id, kairo_core::time::now_utc(), asked),
        adapter_index: 0,
        device: String::new(),
        no_ffmpeg_since: None,
    };
    let outcome = ctx.phases();
    ctx.finish(outcome)
}

/// Waits for `child` until it ends, `limit` passes, or `progress`, the file it writes its
/// lines to, hasn't grown for `stall`; it is killed then.
fn wait_with_progress(
    child: &mut Guarded,
    progress: &Path,
    limit: Duration,
    stall: Duration,
) -> Ended {
    let start = Instant::now();
    let (mut seen, mut grew) = (0_u64, start);
    loop {
        if let Some(status) = child.ended() {
            return Ended {
                code: code(Some(status)),
                ..Ended::default()
            };
        }
        let now = Instant::now();
        let length = fs::metadata(progress).map_or(0, |m| m.len());
        if length != seen {
            (seen, grew) = (length, now);
        }
        let stalled = now.duration_since(grew) >= stall;
        let timed_out = now.duration_since(start) >= limit;
        if stalled || timed_out {
            child.kill();
            return Ended {
                code: None,
                timed_out,
                stalled,
            };
        }
        std::thread::sleep(PROGRESS_POLL);
    }
}

impl Ctx<'_> {
    /// Runs the phases in order; the first that stops the run says why.
    fn phases(&mut self) -> Outcome {
        let done = self
            .step(Phase::Setup, Self::setup)
            .and_then(|()| self.step(Phase::Build, Self::build))
            .and_then(|()| self.step(Phase::Check, Self::check));
        match done {
            Ok(()) => Outcome::new(exit::OK, "the corpus was judged"),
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
        let seconds = start.elapsed().as_secs_f64();
        let how = match &result {
            Ok(()) => PhaseOutcome::Ok,
            Err(o) if o.code == exit::REFUSED => PhaseOutcome::Refused,
            Err(o) if o.reason.contains("limit") || o.reason.contains("no progress") => {
                PhaseOutcome::Timeout
            }
            Err(_) => PhaseOutcome::Failed,
        };
        self.report
            .phase(phase, &self.request.presets, seconds, how);
        result
    }

    /// Phase 0: the disk, no other FFmpeg, the programs, the pin, the adapter, then pruning.
    fn setup(&mut self) -> Result<(), Outcome> {
        platform::no_error_dialogs();
        let refuse = |reason| Err(Outcome::new(exit::REFUSED, reason));
        match platform::free_bytes(&self.paths.logs) {
            Ok(free) if free >= FREE_MIN => {}
            Ok(_) => return refuse("less than 6 GB free for the logs: a corpus takes about 3.5"),
            Err(_) => return refuse("the free space for the logs can't be read"),
        }
        match platform::count_processes_named("ffmpeg.exe") {
            Ok(0) => self.no_ffmpeg_since = Some(Instant::now()),
            Ok(_) => return refuse("another FFmpeg is running: one encoder session at a time"),
            Err(_) => return refuse("the running programs can't be listed"),
        }
        for (path, reason) in [
            (
                &self.paths.ffmpeg,
                "FFmpeg isn't installed in the tools folder",
            ),
            (
                &self.paths.ffprobe,
                "ffprobe isn't installed in the tools folder",
            ),
            (&self.paths.pin, "FFmpeg's pin file is missing"),
            (
                &self.paths.verify,
                "kairo-verify.exe isn't deployed beside the harness",
            ),
        ] {
            if !path.is_file() {
                return refuse(reason);
            }
        }
        self.report.ffmpeg = report::pin(read_capped(&self.paths.pin, 1 << 20).as_deref());
        let targets = kairo_display::targets()
            .map_err(|_| Outcome::new(exit::FAILED, "the displays can't be listed"))?;
        let Some(target) = kairo_display::find_by_path(&targets, &self.request.monitor) else {
            return refuse("the monitor isn't connected or active");
        };
        let adapter = kairo_display::adapter_for_luid(target.adapter_luid)
            .map_err(|_| Outcome::new(exit::REFUSED, "the monitor's adapter can't be found"))?;
        self.adapter_index = adapter.dxgi_index;
        self.device = format!("{:04x}:{:04x}", adapter.vendor_id, adapter.device_id);
        self.report.adapter = Some(AdapterFacts {
            luid: target.adapter_luid.to_string(),
            dxgi_index: self.adapter_index,
            device: self.device.clone(),
            log_device: None,
            matches: None,
        });
        if self.request.finishing && !has_h264_metadata(&self.paths.ffmpeg) {
            return refuse("this FFmpeg has no h264_metadata filter for --finishing");
        }
        // Last: a run that is refused makes no corpus, so it removes none.
        self.report.prune = prune::prune(&self.paths.logs, prune::KEEP_CORPUS, prune::Kind::Corpus);
        Ok(())
    }

    /// kairo-verify with `args`, its output in `<name>.out` and `<name>.err`, waited for within
    /// `limit` and [`STALL_S`] without a line.
    fn kairo_verify(
        &self,
        name: &str,
        args: Vec<String>,
        limit: u32,
    ) -> Result<(Ended, StepFacts), Outcome> {
        let out_name = format!("{name}.out");
        let out = output_file(&self.paths.folder, &out_name)?;
        let err = output_file(&self.paths.folder, &format!("{name}.err"))?;
        let start = Instant::now();
        let mut child = Command::new(&self.paths.verify)
            .args(args)
            .current_dir(&self.paths.folder)
            // FFREPORT would have FFmpeg write a report naming its folders.
            .env_remove("FFREPORT")
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "kairo-verify didn't start"))?;
        let ended = wait_with_progress(
            &mut child,
            &self.paths.folder.join(&out_name),
            Duration::from_secs(limit.into()),
            Duration::from_secs(STALL_S.into()),
        );
        let killed = child.killed;
        drop(child);
        let facts = StepFacts {
            exit_code: ended.code,
            killed,
            stalled: ended.stalled,
            seconds: Some((start.elapsed().as_secs_f64() * 1_000.0).round() / 1_000.0),
            message: read_capped(&self.paths.folder.join(format!("{name}.err")), 1 << 20)
                .and_then(|e| last_line(&e)),
        };
        Ok((ended, facts))
    }

    /// Phase 1: kairo-verify builds the corpus with AMF on the monitor's adapter, and every AMF
    /// session's log is read back, whatever the build's end.
    fn build(&mut self) -> Result<(), Outcome> {
        // One encoder session at a time, each released at least 1 s before the next (M1:94):
        // none ran at the setup's check, so a session that ended before this job ended
        // [`SPACING`] before the corpus's first at least.
        if let Some(since) = self.no_ffmpeg_since {
            let waited = since.elapsed();
            if waited < SPACING {
                std::thread::sleep(SPACING - waited);
            }
        }
        let args = corpus::build_args(
            &self.paths.ffmpeg.to_string_lossy(),
            self.adapter_index,
            &self.device,
            &self.request.presets,
            self.request.finishing,
        );
        let limit = Phase::Build.limit_s(&self.request.presets);
        let (ended, facts) = self.kairo_verify("build", args, limit)?;
        let message = facts.message.clone();
        self.report.build = Some(facts);
        let failed = self.read_sessions(ended.code == Some(0));
        corpus::build_outcome(ended, message.as_deref(), failed)
    }

    /// The AMF sessions' logs, checked against the monitor's adapter and, if the build ended
    /// `well`, their number against the presets'; whether the read-back failed.
    fn read_sessions(&mut self, well: bool) -> bool {
        let folder = self.paths.corpus().join("logs");
        let names: Vec<String> = fs::read_dir(&folder)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        let logs: Vec<Option<String>> = corpus::amf_session_logs(&names)
            .iter()
            .map(|name| read_capped(&folder.join(name), LOG_MAX))
            .collect();
        let expected = well.then(|| corpus::session_count(&self.request.presets));
        let (sessions, named, matches) =
            corpus::sessions(&logs, expected, self.adapter_index, &self.device);
        let failed = !sessions.problems.is_empty();
        if let Some(adapter) = self.report.adapter.as_mut() {
            adapter.log_device = named;
            adapter.matches = matches;
        }
        self.report.sessions = Some(sessions);
        failed
    }

    /// Phase 2: kairo-verify judges the corpus, ffprobe cross-checking its parser.
    fn check(&mut self) -> Result<(), Outcome> {
        let args = corpus::check_args(&self.paths.ffprobe.to_string_lossy());
        let limit = Phase::Check.limit_s(&self.request.presets);
        let (ended, facts) = self.kairo_verify("check", args, limit)?;
        self.report.check = Some(facts);
        let report = read_capped(&self.paths.corpus().join(CORPUS_REPORT), REPORT_MAX)
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        self.report.corpus = report.as_ref().and_then(corpus::corpus_facts);
        corpus::check_outcome(ended, report.as_ref())
    }

    /// Phase 3: the good clips' read-back tables, `harness.json` and the summary.
    fn finish(mut self, outcome: Outcome) -> u8 {
        use std::io::Write;
        if self.report.phases.len() < Phase::ALL.len() {
            self.report.skip_rest(&self.request.presets);
        }
        let mut tables = Vec::new();
        let dir = self.paths.corpus();
        for (clip, log, preset) in GOOD_SESSIONS {
            if !self.request.presets.contains(&preset) {
                continue;
            }
            // A session that never ran has nothing to read back.
            let Some(log) = read_capped(&dir.join(log), LOG_MAX) else {
                continue;
            };
            let check = ffmpeg_log::check(&log, self.adapter_index, &self.device, false);
            let clip_report = read_capped(&dir.join(corpus::clip_report(clip)), REPORT_MAX)
                .and_then(|t| serde_json::from_str::<Value>(&t).ok());
            tables.push(corpus::clip_readback(
                clip,
                &check,
                clip_report.as_ref(),
                self.request.finishing,
            ));
        }
        self.report.set_readback(tables);
        self.report.exit_code = outcome.code;
        self.report.reason = outcome.reason.to_owned();
        self.report.ended_utc = kairo_core::time::now_utc();
        self.report.files = files(&self.paths.folder);
        if !self.report.files.iter().any(|f| f == report::REPORT) {
            self.report.files.push(report::REPORT.to_owned());
            self.report.files.sort();
        }
        let mut code = outcome.code;
        if self.report.write(&self.paths.folder).is_err() {
            self.report.exit_code = exit::INTERNAL;
            self.report.reason = "harness.json couldn't be written".to_owned();
            code = exit::INTERNAL;
        }
        let _ = write!(std::io::stdout(), "{}", self.report.summary());
        if code != exit::OK {
            let _ = writeln!(std::io::stderr(), "kairo-harness: {}", self.report.reason);
        }
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PowerShell writing `lines` lines to stdout, one a second, then sleeping `rest` seconds.
    fn child(dir: &Path, lines: u32, rest: u32) -> Guarded {
        let out = fs::File::create(dir.join("child.out")).unwrap();
        let script = format!(
            "1..{lines} | ForEach-Object {{ Write-Output \"line $_\"; Start-Sleep -Seconds 1 }}; Start-Sleep -Seconds {rest}"
        );
        Guarded::new(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", &script])
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap(),
        )
    }

    #[test]
    fn a_child_that_stops_printing_is_stopped_and_one_that_ends_is_not() {
        let dir =
            std::env::temp_dir().join(format!("kairo-harness-corpus-run-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let progress = dir.join("child.out");
        // Lines for 2 s, then silence: stalled after 3 s of it, long before the limit.
        let mut stalls = child(&dir, 2, 60);
        let start = Instant::now();
        let ended = wait_with_progress(
            &mut stalls,
            &progress,
            Duration::from_secs(60),
            Duration::from_secs(3),
        );
        assert!(
            ended.stalled && !ended.timed_out && ended.code.is_none(),
            "{ended:?}"
        );
        assert!(stalls.killed);
        assert!(start.elapsed() < Duration::from_secs(20));
        drop(stalls);
        // Lines all along, past the limit: timed out (the stall wait is longer than the limit,
        // so a slow start can't read as a stall).
        let mut busy = child(&dir, 30, 0);
        let ended = wait_with_progress(
            &mut busy,
            &progress,
            Duration::from_secs(4),
            Duration::from_secs(10),
        );
        assert!(ended.timed_out && !ended.stalled, "{ended:?}");
        drop(busy);
        // One that ends by itself keeps its exit code.
        let mut quick = child(&dir, 1, 0);
        let ended = wait_with_progress(
            &mut quick,
            &progress,
            Duration::from_secs(60),
            Duration::from_secs(30),
        );
        assert_eq!(
            ended,
            Ended {
                code: Some(0),
                ..Ended::default()
            }
        );
        assert!(!quick.killed);
        drop(quick);
        // Lines all along, for longer than the stall wait: each starts its clock again, so the
        // child ends by itself. PowerShell may take seconds to start, so the wait begins once its
        // first line is there.
        let mut healthy = child(&dir, 9, 0);
        let start = Instant::now();
        while fs::metadata(&progress).map_or(0, |m| m.len()) == 0 {
            assert!(start.elapsed() < Duration::from_secs(60), "no first line");
            std::thread::sleep(PROGRESS_POLL);
        }
        let stall = Duration::from_secs(6);
        let start = Instant::now();
        let ended = wait_with_progress(&mut healthy, &progress, Duration::from_secs(60), stall);
        assert_eq!(
            ended,
            Ended {
                code: Some(0),
                ..Ended::default()
            }
        );
        assert!(!healthy.killed);
        assert!(start.elapsed() > stall, "{:?}", start.elapsed());
        drop(healthy);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A run for 1440p60's one session, in its new folder in a new `logs` folder; none of the
    /// programs is where it looks.
    fn run_in<'a>(logs: &Path, request: &'a CorpusRequest) -> Ctx<'a> {
        let _ = fs::remove_dir_all(logs);
        let folder = logs.join(&request.run_id);
        fs::create_dir_all(&folder).unwrap();
        let nothing = logs.join("nothing.exe");
        Ctx {
            request,
            paths: Paths {
                logs: logs.to_owned(),
                folder,
                ffmpeg: nothing.clone(),
                ffprobe: nothing.clone(),
                pin: nothing.clone(),
                verify: nothing,
            },
            report: CorpusReport::new(
                &request.run_id,
                String::new(),
                Asked {
                    presets: Vec::new(),
                    finishing: false,
                },
            ),
            adapter_index: 0,
            device: String::new(),
            no_ffmpeg_since: None,
        }
    }

    fn request() -> CorpusRequest {
        CorpusRequest {
            run_id: "corpus-20261123-120000".to_owned(),
            monitor: String::new(),
            presets: vec![crate::cli::Output::P1440],
            finishing: false,
            oled: false,
        }
    }

    #[test]
    fn a_refused_run_removes_no_corpus() {
        let logs = std::env::temp_dir().join(format!(
            "kairo-harness-corpus-refused-{}",
            std::process::id()
        ));
        let request = request();
        let mut run = run_in(&logs, &request);
        // One whole corpus more than a run keeps, so pruning before the refusal removes one.
        let old = [20, 21, 22].map(|day| logs.join(format!("corpus-202611{day}-120000")));
        for folder in &old {
            fs::create_dir_all(folder.join(CORPUS)).unwrap();
            fs::write(folder.join(CORPUS).join(corpus::MANIFEST), "{}").unwrap();
        }
        assert_eq!(run.setup().map_err(|o| o.code), Err(exit::REFUSED));
        assert_eq!(run.report.prune, prune::Pruned::default());
        assert!(old.iter().all(|folder| folder.is_dir()));
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn a_session_log_missing_or_unreadable_fails_the_read_back() {
        let logs =
            std::env::temp_dir().join(format!("kairo-harness-sessions-{}", std::process::id()));
        let request = request();
        let mut run = run_in(&logs, &request);
        let folder = run.paths.corpus().join("logs");
        fs::create_dir_all(&folder).unwrap();
        let mut problems = |well| {
            let failed = run.read_sessions(well);
            (failed, run.report.sessions.clone().unwrap().problems)
        };
        // No log: a build that ended well had a session, one that stopped may not have got there.
        assert_eq!(problems(true), (true, vec!["session_count"]));
        assert_eq!(problems(false), (false, vec![]));
        // One that is there but isn't a file that reads.
        fs::create_dir(folder.join("high-h264_amf.log")).unwrap();
        assert_eq!(problems(true), (true, vec!["log_unreadable"]));
        assert_eq!(problems(false), (true, vec!["log_unreadable"]));
        fs::remove_dir_all(&logs).unwrap();
    }
}
