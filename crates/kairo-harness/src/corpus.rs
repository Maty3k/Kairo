// SPDX-License-Identifier: GPL-3.0-or-later
//! `corpus`, gate 1's PC corpus (docs/research/16-verify-testbed/README.md §7.2–7.5, §10's PR
//! 9b): one hidden `\Kairo\Run` job, like `run`, everything in a new folder
//! `C:\kairo\logs\corpus-<stamp>\` (a run keeps the newest 2 before its own). `kairo-verify corpus
//! build` makes the clips of the presets asked for with `h264_amf` on the adapter that drives the
//! monitor, by its recipes and kairo-core's shared FFmpeg options: NV12 in, every option set,
//! peaks of 40 and 50 Mbps, one encoder session at a time with each released at least 1.5 s before
//! the next (the first at least that long after the job found no FFmpeg running, M1:94).
//! `kairo-verify corpus check` then judges them with the linked decoder, the good clips first so
//! the PC sets its line-error limit from them, 2 × their worst but at least 4 and at most 8 codes,
//! before the bad clips are judged under it (§7.4); ffprobe cross-checks the parser on every clip.
//! The job shows nothing on any screen and keeps no display on.
//!
//! The outputs: `corpus\` (the clips, their expect files and reports, `logs\`, `manifest.json`
//! and `corpus-report.json`, which holds the limit, the good clips' bars PSNR floor and line
//! errors and their SPS as fields, §7.4), kairo-verify's output as `build.*` and `check.*`, and
//! `harness.json`: the phases, the adapter check, the FFmpeg pin, the AMF sessions' read-back
//! and what the corpus report says. Only the reports leave the PC; the clips stay (§7.5).
//!
//! Everything here is pure and tested everywhere: the names, the phases' limits against the
//! job's `max_seconds`, kairo-verify's command lines word for word, what its exits mean, the
//! sessions' read-back and `harness.json`, whose summary on standard output names no path, LUID
//! or vendor:device. `corpus_run` ties them together on Windows.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use kairo_core::ffmpeg_cli::{FFMPEG_DIDNT_START, FFMPEG_FAILED};
use serde::Serialize;
use serde_json::Value;

use crate::cli::Output;
use crate::ffmpeg_log::{self, LogCheck};
use crate::outcome::{DLL_NOT_FOUND, Outcome};
use crate::phases::exit;
use crate::prune::Pruned;
use crate::readback::{self, Counts, Row};
use crate::report::{AdapterFacts, PhaseOutcome, PhaseRecord, Pin, REPORT};

/// The folder `kairo-verify corpus build` makes in the run folder: the clips, their expect
/// files and reports, `logs\`, `manifest.json` and [`CORPUS_REPORT`].
pub const CORPUS: &str = "corpus";

/// `kairo-verify corpus check`'s judgement, in [`CORPUS`].
pub const CORPUS_REPORT: &str = "corpus-report.json";

/// What kairo-verify writes last into [`CORPUS`]: a folder without it holds no whole corpus.
pub const MANIFEST: &str = "manifest.json";

/// The least free space for the logs folder: an AMF clip of 30 s is about 100 MB, the corpus
/// about 2.5 GB, and with its intermediates up to about 3.5 GB while it builds (an estimate); the
/// PC must not fill up.
pub const FREE_MIN: u64 = 6 << 30;

/// The least time from the setup's finding that no FFmpeg runs to the build's first encoder
/// session: whatever session ran before this job was then released at least this long before
/// the corpus's first (M1:94 asks for 1 s; kairo-verify spaces its own sessions 1.5 s apart).
pub const SPACING: Duration = Duration::from_millis(1_500);

/// How long kairo-verify may go without printing a line before it is taken to have hung: it
/// prints one per encoder session, mux, edit and checked clip, the longest of which, an encoder
/// session of 30 s at 1440p60, takes about a minute (an estimate).
pub const STALL_S: u32 = 300;

/// A phase of `corpus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Folder, disk, FFmpeg, the programs, the adapter, pruning.
    Setup,
    /// `kairo-verify corpus build`.
    Build,
    /// `kairo-verify corpus check`.
    Check,
}

impl Phase {
    /// Every phase, in order.
    pub const ALL: [Phase; 3] = [Phase::Setup, Phase::Build, Phase::Check];

    /// Its name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Build => "build",
            Self::Check => "check",
        }
    }

    /// Its limit in seconds for `presets`. Setup's is recorded, not enforced: nothing runs
    /// beside it.
    pub fn limit_s(self, presets: &[Output]) -> u32 {
        match self {
            Self::Setup => 5,
            Self::Build => build_limit_s(presets),
            Self::Check => check_limit_s(presets),
        }
    }
}

/// What one preset makes and checks, as kairo-verify's recipes have it (README §7.1–7.3; its test
/// `presets_choose_the_clips` counts them): 1080p60's twelve videos, one AMF session each, and its
/// 27 clips, all but `good-1440p60`, two of them good; and 1440p60's one session and good clip.
struct Budget {
    sessions: u32,
    session_s: u32,
    clips: u32,
    good: u32,
}

fn budget(preset: Output) -> Budget {
    match preset {
        Output::P1080 => Budget {
            sessions: 12,
            session_s: 60,
            clips: 27,
            good: 2,
        },
        Output::P1440 => Budget {
            sessions: 1,
            session_s: 120,
            clips: 1,
            good: 1,
        },
    }
}

/// The AMF sessions a build of `presets` runs.
pub fn session_count(presets: &[Output]) -> usize {
    presets.iter().map(|&p| budget(p).sessions as usize).sum()
}

/// The build's fixed share: FFmpeg's probes, the WAVs, the hashes and the manifest.
const BUILD_BASE_S: u32 = 60;
/// A clip muxed or edited, and hashed.
const CLIP_S: u32 = 10;
/// The check's fixed share: the hashes, the decoder's start and ffprobe's version.
const CHECK_BASE_S: u32 = 60;
/// One clip checked with the linked decoder (README §6.7: at most 15 s at 1440p60) and read
/// by ffprobe.
const CHECK_S: u32 = 30;

/// How long the build may take for `presets`, an estimate: a 30 s session takes about 20 s at
/// 1080p60 on the Mac's VideoToolbox (its corpus built in 4 minutes), so these are about 3 times
/// that, and [`STALL_S`] catches a hang well before.
pub fn build_limit_s(presets: &[Output]) -> u32 {
    BUILD_BASE_S
        + presets
            .iter()
            .map(|&p| {
                let b = budget(p);
                b.sessions * b.session_s + b.clips * CLIP_S
            })
            .sum::<u32>()
}

/// How long the check may take for `presets`: every clip once, and the good clips again when the
/// PC's calibration moves the limit (README §7.4).
pub fn check_limit_s(presets: &[Output]) -> u32 {
    CHECK_BASE_S
        + presets
            .iter()
            .map(|&p| {
                let b = budget(p);
                (b.clips + b.good) * CHECK_S
            })
            .sum::<u32>()
}

/// The sum of every phase's limit.
pub fn total_limit_s(presets: &[Output]) -> u32 {
    Phase::ALL.iter().map(|p| p.limit_s(presets)).sum()
}

/// The job's `max_seconds` that `pc harness corpus` gives `kairo-devrun`: every limit, two
/// kills' waits and a minute's slack. tools/mac/pc writes these numbers.
pub fn max_seconds(presets: &[Output]) -> u32 {
    total_limit_s(presets) + 65
}

/// The presets as `kairo-verify corpus build --presets` takes them.
pub fn presets_arg(presets: &[Output]) -> String {
    presets
        .iter()
        .map(|p| p.preset())
        .collect::<Vec<_>>()
        .join(",")
}

/// kairo-verify's arguments for the build: AMF on the adapter at DXGI index `adapter_index`,
/// whose vendor:device `device` FFmpeg's log must name, the presets, README §7.2's colour fix
/// when asked, and the clips into [`CORPUS`] in the run folder. One word per argument: no shell
/// ever reads them.
pub fn build_args(
    ffmpeg: &str,
    adapter_index: u32,
    device: &str,
    presets: &[Output],
    finishing: bool,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "corpus",
        "build",
        "--encoder",
        "h264_amf",
        "--ffmpeg",
        ffmpeg,
        "--hw-index",
        &adapter_index.to_string(),
        "--hw-device",
        device,
        "--presets",
        &presets_arg(presets),
    ]
    .map(String::from)
    .to_vec();
    if finishing {
        args.extend(["--finishing", "h264_metadata"].map(String::from));
    }
    args.extend(["--out", CORPUS].map(String::from));
    args
}

/// kairo-verify's arguments for the check: the linked decoder (no `--ffmpeg`) and ffprobe's
/// cross-check of the parser.
pub fn check_args(ffprobe: &str) -> Vec<String> {
    ["corpus", "check", CORPUS, "--ffprobe", ffprobe]
        .map(String::from)
        .to_vec()
}

/// How a kairo-verify step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ended {
    /// Its exit code, if it had one.
    pub code: Option<i32>,
    /// Killed at the phase's limit.
    pub timed_out: bool,
    /// Killed after [`STALL_S`] without a line.
    pub stalled: bool,
}

/// What the build's end means: a hang, a read-back that failed (`readback_failed`: an AMF
/// session's log is missing, can't be read or lacks a line, [`sessions`], while FFmpeg itself
/// didn't fail: kairo-verify's last message, `message`, says which), or kairo-verify's own exit. A
/// failed read-back stops the run before the corpus is judged (README §8.5), as the capture's
/// does, even after a build that ended 0: kairo-verify checks the same lines, so the two
/// disagreeing is itself a reason to trust nothing.
pub fn build_outcome(
    ended: Ended,
    message: Option<&str>,
    readback_failed: bool,
) -> Result<(), Outcome> {
    let fail = |reason| Err(Outcome::new(exit::FAILED, reason));
    if ended.stalled {
        return fail("the corpus build made no progress for 5 minutes (an AMF hang?)");
    }
    if ended.timed_out {
        return fail("the corpus build ran past its limit (an AMF hang?)");
    }
    let ffmpeg_failed =
        message.is_some_and(|m| m.contains(FFMPEG_FAILED) || m.contains(FFMPEG_DIDNT_START));
    match ended.code {
        Some(0 | 3) if readback_failed && !ffmpeg_failed => Err(Outcome::new(
            exit::READBACK,
            "an AMF session's log is missing, unreadable or lacks a line: nothing is verified",
        )),
        Some(0) => Ok(()),
        Some(3) if ffmpeg_failed => fail("FFmpeg failed in the corpus build: did AMF open?"),
        Some(3) => fail("the corpus build failed: build.err names the step"),
        Some(2) => Err(Outcome::new(
            exit::INTERNAL,
            "kairo-verify refused the build's command line: older than research 16's PR 9b?",
        )),
        Some(4) => fail("the corpus build couldn't write a file"),
        Some(DLL_NOT_FOUND) => {
            fail("kairo-verify couldn't load FFmpeg's DLLs: were they deployed (PR 6b)?")
        }
        _ => fail("the corpus build failed"),
    }
}

/// What the check's end means: a hang, or kairo-verify's exit, where 0 and 1 with a corpus
/// report are the judgement (whatever it says) and anything else is a step that failed.
pub fn check_outcome(ended: Ended, report: Option<&Value>) -> Result<(), Outcome> {
    let fail = |reason| Err(Outcome::new(exit::FAILED, reason));
    if ended.stalled {
        return fail("the corpus check made no progress for 5 minutes");
    }
    if ended.timed_out {
        return fail("the corpus check ran past its limit");
    }
    let judged =
        report.is_some_and(|r| r.get("kairo_corpus_report").and_then(Value::as_u64) == Some(1));
    match ended.code {
        Some(0 | 1) if judged => Ok(()),
        Some(0 | 1) => fail("kairo-verify wrote no corpus report"),
        Some(2) => Err(Outcome::new(
            exit::INTERNAL,
            "kairo-verify refused the check's command line: older than research 16's PR 9b?",
        )),
        Some(3) => fail("kairo-verify couldn't judge the corpus: check.err says why"),
        Some(4) => fail("kairo-verify couldn't write a report"),
        Some(DLL_NOT_FOUND) => {
            fail("kairo-verify couldn't load FFmpeg's DLLs: were they deployed (PR 6b)?")
        }
        _ => fail("the corpus check failed"),
    }
}

/// The AMF sessions' logs to read back, among the names in the corpus's `logs\`:
/// `<video>-h264_amf.log`.
pub fn amf_session_logs(names: &[String]) -> Vec<String> {
    let mut logs: Vec<String> = names
        .iter()
        .filter(|n| n.ends_with("-h264_amf.log"))
        .cloned()
        .collect();
    logs.sort();
    logs
}

/// What the AMF sessions' logs say, each checked as the capture's is (README §8.5 step 2) on the
/// adapter that drives the monitor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Sessions {
    /// The AMF sessions the presets take, after a build that ended well. One that stopped ran
    /// fewer, and its own exit says so.
    pub expected: Option<usize>,
    /// The AMF sessions whose logs were read.
    pub logs: usize,
    /// Those whose log can't be read, lacks a line, or says something it mustn't.
    pub failed: usize,
    /// The problems found, by id, each once: `ffmpeg_log`'s, `log_unreadable`, and
    /// `session_count` when the logs aren't as many as the sessions expected.
    pub problems: Vec<&'static str>,
    /// AMF's lines about B-frames: recorded, never fatal at `bf=0` (README §7.2).
    pub bframe_warnings: usize,
}

/// Checks the AMF sessions' `logs` (`None`: one that can't be read) against the adapter at
/// `adapter_index`, which must be `device`, and their number against `expected`; also returns the
/// vendor:device they name (a PC detail, for `harness.json`) and whether every one read names
/// `device`. The read-back failed if any problem is listed.
pub fn sessions(
    logs: &[Option<String>],
    expected: Option<usize>,
    adapter_index: u32,
    device: &str,
) -> (Sessions, Option<String>, Option<bool>) {
    let mut out = Sessions {
        expected,
        ..Sessions::default()
    };
    let mut note = |id| {
        if !out.problems.contains(&id) {
            out.problems.push(id);
        }
    };
    if expected.is_some_and(|n| n != logs.len()) {
        note("session_count");
    }
    let (mut named, mut all_match) = (None, true);
    for log in logs {
        let Some(log) = log else {
            out.failed += 1;
            note("log_unreadable");
            continue;
        };
        let check = ffmpeg_log::check(log, adapter_index, device, false);
        out.logs += 1;
        if !check.ok() {
            out.failed += 1;
        }
        check.problems.iter().for_each(|p| note(p.id()));
        out.bframe_warnings += check.bframe_warnings;
        all_match &= check
            .log_device
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case(device));
        named = named.or(check.log_device);
    }
    let matches = (out.logs > 0).then_some(all_match);
    (out, named, matches)
}

/// The good clips whose AMF session gets a read-back table, the session's log in [`CORPUS`]
/// (kairo-verify's `encode_log_name`), and the preset each belongs to.
pub const GOOD_SESSIONS: [(&str, &str, Output); 3] = [
    ("good-1080p60.mp4", "logs/good-h264_amf.log", Output::P1080),
    (
        "good-hdr-1080p60.mp4",
        "logs/hdr-natural-h264_amf.log",
        Output::P1080,
    ),
    ("good-1440p60.mp4", "logs/high-h264_amf.log", Output::P1440),
];

/// A clip's report in [`CORPUS`]: `<clip>.report.json`.
pub fn clip_report(clip: &str) -> String {
    format!("{}.report.json", clip.trim_end_matches(".mp4"))
}

/// One good clip's AMF session read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClipReadback {
    /// The clip's file name.
    pub clip: String,
    /// The table.
    pub rows: Vec<Row>,
}

/// The read-back of the good clip `clip`'s AMF session, from its `log` and the clip's report
/// `report` (kairo-verify's JSON, if there is one).
pub fn clip_readback(
    clip: &str,
    log: &LogCheck,
    report: Option<&Value>,
    finishing: bool,
) -> ClipReadback {
    ClipReadback {
        clip: clip.to_owned(),
        rows: readback::corpus_table(report, log, finishing),
    }
}

/// What `corpus-report.json` says, for `harness.json` and the summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CorpusFacts {
    /// Every clip there and behaving.
    pub pass: bool,
    /// Every clip there: false while `bframes` waits for the Mac's.
    pub complete: bool,
    /// The clips judged.
    pub clips: usize,
    /// Those that don't behave, by file name.
    pub misbehaving: Vec<String>,
    /// The clips the encoder couldn't make, by file name.
    pub missing: Vec<String>,
    /// The line-error limit it judged with, in codes.
    pub lines_limit_codes: Option<f64>,
    /// The good clips' worst line error, which set it.
    pub worst_good_codes: Option<f64>,
    /// The good clips' bars PSNR floor, in dB.
    pub psnr_floor_db: Option<f64>,
    /// How many clips ffprobe read as the parser does, and of how many.
    pub ffprobe_agree: Option<[usize; 2]>,
}

/// The facts of `report`, `corpus-report.json`; `None` if it isn't one.
pub fn corpus_facts(report: &Value) -> Option<CorpusFacts> {
    if report.get("kairo_corpus_report")?.as_u64()? != 1 {
        return None;
    }
    let clips = report.get("clips")?.as_array()?;
    let names = |list: &[Value], keep: &dyn Fn(&Value) -> bool| -> Vec<String> {
        list.iter()
            .filter(|c| keep(c))
            .filter_map(|c| Some(c.get("file")?.as_str()?.to_owned()))
            .collect()
    };
    let misbehaving = names(clips.as_slice(), &|c: &Value| {
        c.get("problems")
            .and_then(Value::as_array)
            .is_some_and(|p| !p.is_empty())
    });
    let missing = report
        .get("missing")
        .and_then(Value::as_array)
        .map(|m| names(m.as_slice(), &|_: &Value| true))
        .unwrap_or_default();
    let number = |path: &[&str]| {
        path.iter()
            .try_fold(report, |v, key| v.get(key))
            .and_then(Value::as_f64)
    };
    let ffprobe_agree = report.get("ffprobe").and_then(|f| {
        Some([
            usize::try_from(f.get("agree")?.as_u64()?).ok()?,
            f.get("clips")?.as_array()?.len(),
        ])
    });
    Some(CorpusFacts {
        pass: report.get("pass")?.as_bool()?,
        complete: report.get("complete")?.as_bool()?,
        clips: clips.len(),
        misbehaving,
        missing,
        lines_limit_codes: number(&["lines", "limit_codes"]),
        worst_good_codes: number(&["lines", "worst_good_codes"]),
        psnr_floor_db: number(&["evidence", "psnr_floor_db"]),
        ffprobe_agree,
    })
}

/// What was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asked {
    /// The presets, in order.
    pub presets: Vec<&'static str>,
    /// Whether `h264_metadata` was applied.
    pub finishing: bool,
}

/// A kairo-verify step's run.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct StepFacts {
    /// Its exit code.
    pub exit_code: Option<i32>,
    /// Whether it was killed at its limit.
    pub killed: bool,
    /// Whether it was killed for going [`STALL_S`] without a line.
    pub stalled: bool,
    /// How long it ran.
    pub seconds: Option<f64>,
    /// The last line of its standard error (`report::last_line`): it names files in the corpus
    /// folder only.
    pub message: Option<String>,
}

/// `harness.json` of a corpus run. It names the adapter, its LUID and the FFmpeg build, so it
/// stays on the PC and in `.dogfood/`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CorpusReport {
    /// The format's version: 1.
    pub kairo_harness: u32,
    /// The verb that wrote it: `corpus`.
    pub verb: &'static str,
    /// This program's version.
    pub tool: &'static str,
    /// The run's id.
    pub run_id: String,
    /// When it started, UTC.
    pub started_utc: String,
    /// When it ended, UTC.
    pub ended_utc: String,
    /// The exit code.
    pub exit_code: u8,
    /// Why, with no PC detail.
    pub reason: String,
    /// What was asked.
    pub request: Asked,
    /// The adapter AMF encoded on, and what the sessions' logs named.
    pub adapter: Option<AdapterFacts>,
    /// The pinned FFmpeg.
    pub ffmpeg: Pin,
    /// Each phase.
    pub phases: Vec<PhaseRecord>,
    /// `kairo-verify corpus build`.
    pub build: Option<StepFacts>,
    /// `kairo-verify corpus check`.
    pub check: Option<StepFacts>,
    /// The AMF sessions' logs.
    pub sessions: Option<Sessions>,
    /// What `corpus-report.json` says.
    pub corpus: Option<CorpusFacts>,
    /// Each good clip's AMF session read back.
    pub readback: Vec<ClipReadback>,
    /// The rows' counts over every table.
    pub readback_counts: Counts,
    /// What pruning did.
    pub prune: Pruned,
    /// The files in the run folder.
    pub files: Vec<String>,
}

impl CorpusReport {
    /// A report of a run that has just started.
    pub fn new(run_id: &str, started_utc: String, request: Asked) -> CorpusReport {
        CorpusReport {
            kairo_harness: 1,
            verb: "corpus",
            tool: env!("CARGO_PKG_VERSION"),
            run_id: run_id.to_owned(),
            started_utc,
            ended_utc: String::new(),
            exit_code: exit::INTERNAL,
            reason: String::new(),
            request,
            adapter: None,
            ffmpeg: Pin::default(),
            phases: Vec::new(),
            build: None,
            check: None,
            sessions: None,
            corpus: None,
            readback: Vec::new(),
            readback_counts: Counts::default(),
            prune: Pruned::default(),
            files: Vec::new(),
        }
    }

    /// Records `phase` for `presets`: how long it took and how it went.
    pub fn phase(&mut self, phase: Phase, presets: &[Output], seconds: f64, outcome: PhaseOutcome) {
        self.phases.push(PhaseRecord {
            name: phase.name(),
            limit_s: phase.limit_s(presets),
            seconds: (seconds * 1_000.0).round() / 1_000.0,
            outcome,
        });
    }

    /// The phases that never ran, after the last one recorded.
    pub fn skip_rest(&mut self, presets: &[Output]) {
        for phase in Phase::ALL.iter().skip(self.phases.len()) {
            self.phases.push(PhaseRecord {
                name: phase.name(),
                limit_s: phase.limit_s(presets),
                seconds: 0.0,
                outcome: PhaseOutcome::Skipped,
            });
        }
    }

    /// Sets the read-back tables and their counts.
    pub fn set_readback(&mut self, tables: Vec<ClipReadback>) {
        let rows: Vec<Row> = tables.iter().flat_map(|t| t.rows.clone()).collect();
        self.readback_counts = readback::counts(&rows);
        self.readback = tables;
    }

    /// The JSON text.
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// Writes the report into `folder` through a temporary file and a rename, so a reader never
    /// sees half a file.
    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        let temporary = folder.join(format!("{REPORT}.tmp"));
        fs::write(&temporary, self.json())?;
        fs::rename(&temporary, folder.join(REPORT)).inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
    }

    /// The summary for standard output: phases, counts, the verdict and file names; no path,
    /// device, LUID, index or log line.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{}: exit {} ({})\n",
            self.run_id, self.exit_code, self.reason
        );
        for p in &self.phases {
            let outcome = match p.outcome {
                PhaseOutcome::Ok => "ok",
                PhaseOutcome::Refused => "refused",
                PhaseOutcome::Failed => "failed",
                PhaseOutcome::Timeout => "timed out",
                PhaseOutcome::Skipped => "skipped",
            };
            let _ = writeln!(text, "  {:<8} {:>7.1} s  {outcome}", p.name, p.seconds);
        }
        if let (Some(a), Some(s)) = (&self.adapter, &self.sessions)
            && let Some(matches) = a.matches
        {
            let said = if matches {
                "name the monitor's adapter"
            } else {
                "name another adapter"
            };
            let _ = writeln!(text, "adapter: {} AMF sessions' logs {said}", s.logs);
        }
        let c = self.readback_counts;
        let _ = writeln!(
            text,
            "read-back: {} verified, {} failed, {} unknown, {} set but not read back",
            c.verified, c.failed, c.unknown, c.not_read_back
        );
        if let Some(f) = &self.corpus {
            let presets = self.request.presets.join(", ");
            let verdict = if f.pass {
                format!("PASS, {} clips", f.clips)
            } else if !f.misbehaving.is_empty() {
                format!(
                    "FAIL, {} of {} clips misbehave: {}",
                    f.misbehaving.len(),
                    f.clips,
                    f.misbehaving.join(", ")
                )
            } else {
                format!(
                    "INCOMPLETE, {} clips behave; missing {}",
                    f.clips,
                    f.missing.join(", ")
                )
            };
            let _ = writeln!(text, "corpus: {verdict} (presets {presets})");
            if let Some(limit) = f.lines_limit_codes {
                let worst = f
                    .worst_good_codes
                    .map_or(String::new(), |w| format!(" (worst good clip {w:.2})"));
                let _ = writeln!(text, "line errors: limit {limit:.2} codes{worst}");
            }
            if let Some(floor) = f.psnr_floor_db {
                let _ = writeln!(text, "bars: the good clips' floor {floor:.2} dB");
            }
            if let Some([agree, of]) = f.ffprobe_agree {
                let _ = writeln!(
                    text,
                    "ffprobe: {agree} of {of} clips read as the parser reads them"
                );
            }
        }
        let _ = writeln!(text, "files: {}", self.files.join(", "));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOTH: [Output; 2] = [Output::P1080, Output::P1440];

    #[test]
    fn the_limits_fit_the_job() {
        // tools/mac/pc writes these max_seconds; change both together.
        assert_eq!(max_seconds(&BOTH), 2_240);
        assert_eq!(max_seconds(&[Output::P1080]), 2_050);
        assert_eq!(max_seconds(&[Output::P1440]), 380);
        // pc's own table holds the same numbers, so a limit changed here alone fails this test
        // instead of a job that kairo-devrun stops before the harness's own limits.
        let pc = include_str!("../../../tools/mac/pc");
        for presets in [&BOTH[..], &[Output::P1080], &[Output::P1440]] {
            // Two kills, the build's and the check's, each wait up to 2 s more.
            assert!(total_limit_s(presets) + 2 * 2 < max_seconds(presets));
            let line = format!(
                "    {}) printf '{}\\n' ;;",
                presets_arg(presets),
                max_seconds(presets)
            );
            assert!(pc.contains(&line), "tools/mac/pc lacks {line:?}");
        }
        // Where the limits are long, a hang is caught well before them.
        for presets in [&BOTH[..], &[Output::P1080]] {
            assert!(STALL_S < build_limit_s(presets) / 3);
            assert!(STALL_S < check_limit_s(presets) / 2);
        }
        assert_eq!((build_limit_s(&BOTH), check_limit_s(&BOTH)), (1_180, 990));
        assert_eq!(Phase::Setup.limit_s(&BOTH), 5);
        assert_eq!(Phase::ALL.map(Phase::name), ["setup", "build", "check"]);
    }

    #[test]
    fn kairo_verifys_commands_word_for_word() {
        let ffmpeg = r"C:\kairo\tools\ffmpeg\bin\ffmpeg.exe";
        assert_eq!(
            build_args(ffmpeg, 1, "abcd:1234", &BOTH, false).join(" "),
            r"corpus build --encoder h264_amf --ffmpeg C:\kairo\tools\ffmpeg\bin\ffmpeg.exe --hw-index 1 --hw-device abcd:1234 --presets 1080p60,1440p60 --out corpus"
        );
        assert_eq!(
            build_args(ffmpeg, 0, "abcd:1234", &[Output::P1440], true).join(" "),
            r"corpus build --encoder h264_amf --ffmpeg C:\kairo\tools\ffmpeg\bin\ffmpeg.exe --hw-index 0 --hw-device abcd:1234 --presets 1440p60 --finishing h264_metadata --out corpus"
        );
        // A path with a space stays one word.
        assert_eq!(
            build_args(r"C:\a b\ffmpeg.exe", 0, "x", &BOTH, false)[5],
            r"C:\a b\ffmpeg.exe"
        );
        assert_eq!(
            check_args(r"C:\kairo\tools\ffmpeg\bin\ffprobe.exe").join(" "),
            r"corpus check corpus --ffprobe C:\kairo\tools\ffmpeg\bin\ffprobe.exe"
        );
    }

    #[test]
    fn what_the_builds_end_means() {
        let ended = |code| Ended {
            code: Some(code),
            ..Ended::default()
        };
        assert_eq!(build_outcome(ended(0), None, false), Ok(()));
        let code = |e: Ended, message: Option<&str>, readback: bool| {
            build_outcome(e, message, readback).map_err(|o| o.code)
        };
        // A build kairo-verify passed whose sessions the harness can't read back: nothing is
        // judged, as after a capture whose log lacks a line.
        assert_eq!(code(ended(0), None, true), Err(exit::READBACK));
        // A log without a line, FFmpeg having run: the read-back failed.
        assert_eq!(
            code(
                ended(3),
                Some(
                    "kairo-verify: corpus build: v-good.mp4: the adapter is abcd:1234, not abcd:9999; see logs/good-h264_amf.log"
                ),
                true
            ),
            Err(exit::READBACK)
        );
        // FFmpeg itself failing (AMF wouldn't open) is a failed step, whatever its log lacks.
        assert_eq!(
            code(
                ended(3),
                Some(
                    "kairo-verify: corpus build: v-good.mp4: FFmpeg ended with exit code: 1; see logs/good-h264_amf.log"
                ),
                true
            ),
            Err(exit::FAILED)
        );
        assert_eq!(
            code(
                ended(3),
                Some("kairo-verify: corpus build: FFmpeg didn't start: not found"),
                false
            ),
            Err(exit::FAILED)
        );
        assert_eq!(code(ended(3), None, false), Err(exit::FAILED));
        assert_eq!(code(ended(2), None, false), Err(exit::INTERNAL));
        assert_eq!(code(ended(4), None, false), Err(exit::FAILED));
        assert_eq!(code(ended(DLL_NOT_FOUND), None, false), Err(exit::FAILED));
        assert_eq!(code(Ended::default(), None, false), Err(exit::FAILED));
        // Hangs come first, whatever else is true.
        let stalled = Ended {
            stalled: true,
            timed_out: true,
            code: None,
        };
        let o = build_outcome(stalled, None, true).unwrap_err();
        assert!(o.reason.contains("no progress"), "{}", o.reason);
        let o = build_outcome(
            Ended {
                timed_out: true,
                ..Ended::default()
            },
            None,
            true,
        )
        .unwrap_err();
        assert!(o.reason.contains("limit"), "{}", o.reason);
        assert_eq!(o.code, exit::FAILED);
    }

    #[test]
    fn what_the_checks_end_means() {
        let ended = |code| Ended {
            code: Some(code),
            ..Ended::default()
        };
        let report = json!({"kairo_corpus_report": 1, "pass": false});
        // A judgement is a report, whatever it says.
        assert_eq!(check_outcome(ended(0), Some(&report)), Ok(()));
        assert_eq!(check_outcome(ended(1), Some(&report)), Ok(()));
        let code = |e: Ended, r: Option<&Value>| check_outcome(e, r).map_err(|o| o.code);
        assert_eq!(code(ended(1), None), Err(exit::FAILED));
        assert_eq!(
            code(ended(1), Some(&json!({"kairo_verify": 1}))),
            Err(exit::FAILED)
        );
        assert_eq!(code(ended(3), Some(&report)), Err(exit::FAILED));
        assert_eq!(code(ended(2), Some(&report)), Err(exit::INTERNAL));
        assert_eq!(code(ended(4), None), Err(exit::FAILED));
        assert_eq!(code(ended(DLL_NOT_FOUND), None), Err(exit::FAILED));
        let stalled = Ended {
            stalled: true,
            ..Ended::default()
        };
        assert_eq!(code(stalled, Some(&report)), Err(exit::FAILED));
    }

    /// An AMF session's log with every line, made-up ids throughout.
    const SESSION: &str = "\
[AVHWDeviceContext @ 0x10] Selecting d3d11va adapter 1
[AVHWDeviceContext @ 0x10] Using device abcd:1234 (Test GPU).
Stream mapping:
  Stream #0:0 -> #0:0 (rawvideo (native) -> h264 (h264_amf))
[h264_amf @ 0x30] Using device kd (type d3d11va) with h264_amf encoder.
[h264_amf @ 0x30] AMF via D3D11.
Output #0, mp4, to 'v-good.mp4':
  Stream #0:0: Video: h264 (High) (avc1 / 0x31637661), nv12(tv, bt709, progressive), 1920x1080, q=2-31, 25000 kb/s, 60 fps
";

    #[test]
    fn the_amf_sessions_read_back() {
        let names: Vec<String> = [
            "mux-good-1080p60.log",
            "high-h264_amf.log",
            "good-h264_amf.log",
            "bframes-h264_amf.log",
            "bframes-h264_mf.log",
            "judder-h264_amf.log",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            amf_session_logs(&names),
            [
                "bframes-h264_amf.log",
                "good-h264_amf.log",
                "high-h264_amf.log",
                "judder-h264_amf.log"
            ]
        );
        let good = Some(SESSION.to_owned());
        let (s, named, matches) = sessions(&[good.clone(), good.clone()], Some(2), 1, "ABCD:1234");
        assert_eq!((s.logs, s.failed, s.problems.len()), (2, 0, 0));
        assert_eq!((named.as_deref(), matches), (Some("abcd:1234"), Some(true)));
        // One session on another adapter, one with an option unused: each problem once.
        let other = Some(SESSION.replace("abcd:1234", "abcd:9999"));
        let unused = Some(format!(
            "{SESSION}Codec AVOption x (y) has not been used for any stream.\n"
        ));
        let (s, _, matches) = sessions(
            &[good.clone(), other, unused.clone(), unused],
            None,
            1,
            "abcd:1234",
        );
        assert_eq!((s.logs, s.failed), (4, 3));
        assert_eq!(s.problems, ["adapter_mismatch", "unused_option"]);
        assert_eq!(matches, Some(false));
        // No log, no verdict on the adapter.
        assert_eq!(sessions(&[], None, 1, "abcd:1234").2, None);
        // The good clips' sessions are the ones kairo-verify names.
        assert_eq!(
            GOOD_SESSIONS.map(|(clip, log, _)| (clip, log)),
            [
                ("good-1080p60.mp4", "logs/good-h264_amf.log"),
                ("good-hdr-1080p60.mp4", "logs/hdr-natural-h264_amf.log"),
                ("good-1440p60.mp4", "logs/high-h264_amf.log"),
            ]
        );
        assert_eq!(clip_report("good-1440p60.mp4"), "good-1440p60.report.json");
    }

    #[test]
    fn every_amf_session_must_leave_a_log_that_reads() {
        assert_eq!(session_count(&BOTH), 13);
        assert_eq!(session_count(&[Output::P1080]), 12);
        assert_eq!(session_count(&[Output::P1440]), 1);
        let good = [Some(SESSION.to_owned())];
        // A build that ended well ran every session: a log too few is a problem, whatever the
        // others say.
        let (s, _, matches) = sessions(&good, Some(2), 1, "abcd:1234");
        assert_eq!((s.expected, s.logs, s.failed), (Some(2), 1, 0));
        assert_eq!(s.problems, ["session_count"]);
        assert_eq!(matches, Some(true));
        // So is one that can't be read, which says nothing of the adapter.
        let one_unread = [good[0].clone(), None];
        let (s, _, matches) = sessions(&one_unread, Some(2), 1, "abcd:1234");
        assert_eq!((s.logs, s.failed), (1, 1));
        assert_eq!(s.problems, ["log_unreadable"]);
        assert_eq!(matches, Some(true));
        // A build that stopped ran fewer: its own exit says why.
        let (s, ..) = sessions(&good, None, 1, "abcd:1234");
        assert!(s.problems.is_empty());
    }

    fn corpus_report() -> Value {
        json!({"kairo_corpus_report": 1, "tool": "kairo-verify 0.1.0", "encoder": "h264_amf",
               "ffmpeg": "n9.0.2-17-g2a571b6068", "presets": ["1080p60", "1440p60"],
               "decoder": "linked",
               "lines": {"limit_codes": 6.0, "source": "2 × the worst good clip",
                         "worst_good_codes": 3.0},
               "complete": true, "pass": false,
               "clips": [{"file": "good-1080p60.mp4", "verdict": "pass", "failed": [], "problems": []},
                         {"file": "bars.mp4", "verdict": "fail", "failed": ["av.offset"],
                          "problems": ["content.bars didn't fail"]}],
               "missing": [],
               "evidence": {"psnr_floor_db": 46.25, "good": []},
               "ffprobe": {"version": "n9.0.2-17-g2a571b6068", "agree": 1,
                           "clips": [{"file": "good-1080p60.mp4"}, {"file": "bars.mp4"}]}})
    }

    #[test]
    fn the_corpus_reports_facts() {
        let f = corpus_facts(&corpus_report()).unwrap();
        assert!(!f.pass && f.complete);
        assert_eq!(
            (f.clips, f.misbehaving.as_slice()),
            (2, &["bars.mp4".to_owned()][..])
        );
        assert_eq!(
            (f.lines_limit_codes, f.worst_good_codes, f.psnr_floor_db),
            (Some(6.0), Some(3.0), Some(46.25))
        );
        assert_eq!(f.ffprobe_agree, Some([1, 2]));
        assert_eq!(corpus_facts(&json!({"kairo_verify": 1})), None);
        let mut incomplete = corpus_report();
        incomplete["missing"] = json!([{"file": "bframes.mp4", "why": "no B-frames"}]);
        incomplete["ffprobe"] = Value::Null;
        let f = corpus_facts(&incomplete).unwrap();
        assert_eq!(
            (f.missing.as_slice(), f.ffprobe_agree),
            (&["bframes.mp4".to_owned()][..], None)
        );
    }

    /// A report of a corpus run whose every field holds a PC detail somewhere.
    fn full() -> CorpusReport {
        let mut r = CorpusReport::new(
            "corpus-20261124-101500",
            "2026-11-24T10:15:00.000Z".to_owned(),
            Asked {
                presets: vec!["1080p60", "1440p60"],
                finishing: false,
            },
        );
        r.exit_code = exit::OK;
        r.reason = "the corpus was judged".to_owned();
        r.adapter = Some(AdapterFacts {
            luid: "0x00000000000abcde".to_owned(),
            dxgi_index: 1,
            device: "abcd:1234".to_owned(),
            log_device: Some("abcd:1234".to_owned()),
            matches: Some(true),
        });
        r.ffmpeg = crate::report::pin(Some(
            "{\"asset\":\"ffmpeg-n9.0.2-17-g2a571b6068-win64-lgpl-shared-9.0.zip\",\"sha256\":\"ab\"}",
        ));
        for phase in Phase::ALL {
            r.phase(phase, &BOTH, 1.25, PhaseOutcome::Ok);
        }
        r.build = Some(StepFacts {
            exit_code: Some(0),
            message: Some(r"kairo-verify: C:\Users\someone\x".to_owned()),
            ..StepFacts::default()
        });
        r.sessions = Some(sessions(&[Some(SESSION.to_owned())], None, 1, "abcd:1234").0);
        r.corpus = corpus_facts(&corpus_report());
        let r2 = json!({"kairo_verify": 1, "checks": []});
        r.set_readback(vec![clip_readback(
            "good-1080p60.mp4",
            &LogCheck::default(),
            Some(&r2),
            false,
        )]);
        r.files = vec![
            "build.err".to_owned(),
            "corpus".to_owned(),
            "harness.json".to_owned(),
        ];
        r
    }

    #[test]
    fn the_summary_names_nothing_of_the_pc() {
        let text = full().summary();
        assert!(text.starts_with("corpus-20261124-101500: exit 0 (the corpus was judged)\n"));
        for want in [
            "  build        1.2 s  ok\n",
            "adapter: 1 AMF sessions' logs name the monitor's adapter\n",
            "corpus: FAIL, 1 of 2 clips misbehave: bars.mp4 (presets 1080p60, 1440p60)\n",
            "line errors: limit 6.00 codes (worst good clip 3.00)\n",
            "bars: the good clips' floor 46.25 dB\n",
            "ffprobe: 1 of 2 clips read as the parser reads them\n",
            "files: build.err, corpus, harness.json\n",
        ] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        for detail in [
            "abcd",
            "1234",
            "0x0000",
            "abcde",
            "lgpl-shared",
            "Users",
            r"C:\",
        ] {
            assert!(!text.contains(detail), "{detail}: {text}");
        }
        let hex_pair = text
            .as_bytes()
            .windows(9)
            .any(|w| w[4] == b':' && w[..4].iter().chain(&w[5..]).all(u8::is_ascii_hexdigit));
        assert!(!hex_pair, "{text}");
        let mut pass = full();
        if let Some(f) = pass.corpus.as_mut() {
            (f.pass, f.misbehaving) = (true, Vec::new());
        }
        assert!(
            pass.summary()
                .contains("corpus: PASS, 2 clips (presets 1080p60, 1440p60)\n")
        );
        let mut incomplete = full();
        if let Some(f) = incomplete.corpus.as_mut() {
            (f.misbehaving, f.missing) = (Vec::new(), vec!["bframes.mp4".to_owned()]);
        }
        assert!(
            incomplete
                .summary()
                .contains("corpus: INCOMPLETE, 2 clips behave; missing bframes.mp4")
        );
    }

    #[test]
    fn the_report_round_trips_and_writes_whole() {
        let mut r = full();
        r.phases.truncate(1);
        r.skip_rest(&BOTH);
        assert_eq!(r.phases.len(), 3);
        assert_eq!(r.phases[2].outcome, PhaseOutcome::Skipped);
        let value: Value = serde_json::from_str(&r.json()).unwrap();
        assert_eq!(
            (value["kairo_harness"].clone(), value["verb"].clone()),
            (json!(1), json!("corpus"))
        );
        assert_eq!(value["phases"][1]["limit_s"], 1_180);
        assert_eq!(value["request"]["presets"], json!(["1080p60", "1440p60"]));
        assert_eq!(value["ffmpeg"]["licence"], "LGPL");
        assert_eq!(value["corpus"]["misbehaving"], json!(["bars.mp4"]));
        assert_eq!(value["readback"][0]["clip"], "good-1080p60.mp4");
        assert!(value["readback_counts"]["not_read_back"].as_u64().unwrap() > 0);
        let dir = std::env::temp_dir().join(format!("kairo-harness-corpus-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        r.write(&dir).unwrap();
        assert!(dir.join(REPORT).is_file() && !dir.join("harness.json.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
