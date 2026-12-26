// SPDX-License-Identifier: GPL-3.0-or-later
//! `probe`, gate 3's traces (docs/research/16-verify-testbed/README.md §8.7, §10's PR 9c): one
//! hidden `\Kairo\Run` job, like `run`, everything in a new folder `C:\kairo\logs\probe-<stamp>\`
//! (the newest 5 kept). The testbed shows its motion pattern on the monitor, without a sound; once
//! a second of its frames is steady, `kairo-wgc-probe trace` writes down when
//! Windows.Graphics.Capture delivers each frame; and with the testbed stopped, `kairo-wgc-probe
//! caps` says what the PC can do, also after a trace that failed. Then the harness replays the
//! trace through kairo-core's pacer and compares it with what the probe counted live.
//!
//! This is the only verb the OLED takes. The motion pattern is the one picture this verb ever asks
//! for, on any monitor, and on the OLED it is gone after 600 s, warm-up included
//! (`crate::testbed::args`).
//!
//! The outputs: `probe.trace`, its summary `probe.json`, the capability report `caps.json` and
//! `harness.json`. The last three name the PC's screens or graphics card, so they stay on the PC
//! and in `.dogfood/`; standard output gets counts and verdicts.
//!
//! Everything here is pure and tested everywhere; `probe_run` ties it together on Windows.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use kairo_core::cadence::cadence;
use kairo_core::timeline::FrameRate;
use kairo_core::trace::{Replay, Trace, replay};
use serde::{Deserialize, Serialize};

use crate::outcome::{DLL_NOT_FOUND, Outcome};
use crate::phases::{self, exit};
use crate::prune::Pruned;
use crate::report::{
    AdapterFacts, ChildFacts, DisplayFacts, PhaseOutcome, PhaseRecord, WarmupFacts, summary_head,
    write_report,
};
use crate::testbed::OLED_SECONDS_MAX;

/// The longest trace, on any monitor.
pub const SECONDS_MAX: u32 = OLED_SECONDS_MAX;

/// On the OLED, how long before the testbed's own end a trace is over: kairo-wgc-probe takes a
/// second or so to start.
const OLED_MARGIN_S: u32 = 5;

/// How long kairo-wgc-probe may take beyond the seconds it is asked for. It ends itself after 60,
/// 30 of them for Windows' answer about the border, so this limit is only for one that can't.
const PROBE_GRACE_S: u32 = 65;

/// The trace.
pub const TRACE: &str = "probe.trace";

/// A phase of `probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Folder, pruning, disk, the programs, the monitor.
    Setup,
    /// The testbed starts and writes its ready file.
    Testbed,
    /// The testbed settles until a second of its frames is steady (`crate::warmup`).
    Warmup,
    /// `kairo-wgc-probe trace`.
    Trace,
    /// The testbed ends.
    Stop,
    /// `kairo-wgc-probe caps`.
    Caps,
    /// The trace is replayed.
    Check,
}

impl Phase {
    /// Every phase, in order.
    pub const ALL: [Phase; 7] = [
        Phase::Setup,
        Phase::Testbed,
        Phase::Warmup,
        Phase::Trace,
        Phase::Stop,
        Phase::Caps,
        Phase::Check,
    ];

    /// Its name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Testbed => "testbed",
            Self::Warmup => "warmup",
            Self::Trace => "trace",
            Self::Stop => "stop",
            Self::Caps => "caps",
            Self::Check => "check",
        }
    }

    /// Its limit in seconds for a trace of `seconds`; the testbed's phases have `run`'s. The
    /// setup's and the check's are recorded, not enforced: nothing runs beside them.
    pub fn limit_s(self, seconds: u32) -> u32 {
        match self {
            Self::Setup => phases::Phase::Setup.limit_s(0),
            Self::Testbed => phases::Phase::Testbed.limit_s(0),
            Self::Warmup => phases::Phase::Warmup.limit_s(0),
            Self::Trace => seconds + PROBE_GRACE_S,
            Self::Stop => phases::Phase::Stop.limit_s(0),
            Self::Caps => PROBE_GRACE_S,
            Self::Check => 5,
        }
    }
}

/// The sum of every phase's limit.
pub fn total_limit_s(seconds: u32) -> u32 {
    Phase::ALL.iter().map(|p| p.limit_s(seconds)).sum()
}

/// The job's `max_seconds` that `pc harness probe` gives `kairo-devrun`: every limit, the kills'
/// waits and some slack. tools/mac/pc writes the same number.
pub fn max_seconds(seconds: u32) -> u32 {
    seconds + 200
}

/// How long the trace is, `since_start` after the testbed started: what was asked, and on the OLED
/// no more than the testbed's own limit there leaves.
pub fn trace_seconds(asked: u32, oled: bool, since_start: Duration) -> u32 {
    if !oled {
        return asked;
    }
    let gone = u32::try_from(since_start.as_secs()).unwrap_or(OLED_SECONDS_MAX) + 1;
    asked.min(OLED_SECONDS_MAX.saturating_sub(gone + OLED_MARGIN_S).max(1))
}

/// kairo-wgc-probe's arguments for the trace; `extra` are the caller's own
/// (`cli::parse_probe_args`).
pub fn trace_args(monitor: &str, seconds: u32, extra: &[String]) -> Vec<String> {
    let seconds = seconds.to_string();
    let mut args = ["trace", "--monitor", monitor, "--seconds", &seconds].to_vec();
    args.extend(["--trace", TRACE]);
    let args = args.into_iter().map(str::to_owned);
    args.chain(extra.iter().cloned()).collect()
}

/// What `kairo-wgc-probe trace`'s end means; `code` is `None` if it was killed at its limit. Its 1
/// is a verdict on a whole trace: no new frame for 3 s or more.
pub fn trace_outcome(code: Option<i32>) -> Result<(), Outcome> {
    let fail = |reason| Err(Outcome::new(exit::FAILED, reason));
    match code {
        Some(0 | 1) => Ok(()),
        Some(2) => fail("kairo-wgc-probe refused its command line, or couldn't write its trace"),
        Some(3) => Err(Outcome::new(exit::REFUSED, "the monitor went away")),
        Some(4) => fail("the capture failed: probe.err says why"),
        Some(DLL_NOT_FOUND) => fail("kairo-wgc-probe couldn't load a DLL"),
        Some(_) => fail("kairo-wgc-probe failed"),
        None => fail("the trace ran past its limit"),
    }
}

/// What `kairo-wgc-probe caps`'s end means: `report` is what it printed.
pub fn caps_outcome(code: Option<i32>, report: Option<&str>) -> Result<(), Outcome> {
    let fail = |reason| Err(Outcome::new(exit::FAILED, reason));
    #[derive(Deserialize)]
    struct Caps {
        kairo_wgc_caps: u32,
    }
    let caps = report.and_then(|text| serde_json::from_str::<Caps>(text).ok());
    match code {
        Some(0) if caps.is_some_and(|c| c.kairo_wgc_caps == 1) => Ok(()),
        Some(0) => fail("kairo-wgc-probe printed no capability report"),
        Some(_) => fail("the capability report failed: caps.err says why"),
        None => fail("the capability report ran past its limit"),
    }
}

/// What the harness reads of kairo-wgc-probe's summary.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Summary {
    kairo_wgc_trace: u32,
    /// No usable frame for 3 s or more, or none at all.
    pub possibly_frozen: bool,
    fps: u32,
    phase_hns: i64,
    delivered: u64,
    ticks: Ticks,
    /// What was captured, and how.
    pub setup: Setup,
}

/// The pacer's counts, live in the probe.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Ticks {
    fresh: u64,
    repeated: u64,
    empty: u64,
    skipped: u64,
    longest_hold: u64,
    max_staleness_ms: f64,
}

/// What the harness reads of the summary's `setup`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Setup {
    /// The adapter it captured on.
    pub adapter_luid: String,
    /// Windows' answer about capture without the yellow border.
    pub borderless: String,
}

impl Summary {
    /// Reads a summary.
    pub fn parse(text: &str) -> Option<Summary> {
        let summary: Summary = serde_json::from_str(text).ok()?;
        (summary.kairo_wgc_trace == 1).then_some(summary)
    }
}

/// What checking a trace found.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct TraceCheck {
    /// The frames in it.
    pub frames: usize,
    /// Whether it has its end line: without one nothing can judge it (M1, Formats).
    pub whole: bool,
    /// Whether its replay gives the summary's `ticks`.
    pub replays: bool,
    /// What is wrong with it, if anything.
    pub problem: Option<String>,
}

/// Parses `trace` and replays it at the summary's phase and rate.
pub fn check(trace: &str, summary: &Summary) -> TraceCheck {
    let mut found = TraceCheck::default();
    let trace = match Trace::parse(trace) {
        Ok(trace) => trace,
        Err(e) => {
            found.problem = Some(format!("the trace doesn't read: {e}"));
            return found;
        }
    };
    found.frames = trace.frames().len();
    let Ok(rate) = FrameRate::try_from(summary.fps) else {
        found.problem = Some("the summary has no frame rate Kairo knows".to_owned());
        return found;
    };
    let Replay::Whole(numbers) = replay(&trace, rate, summary.phase_hns) else {
        found.problem = Some("the trace is cut short: it has no end line".to_owned());
        return found;
    };
    found.whole = true;
    let (stats, shown) = (&numbers.stats, &numbers.shown_hns);
    let cadence = cadence(shown, rate).ok();
    let hold = cadence.map_or(shown.len(), |c| c.longest_hold);
    let ticks = &summary.ticks;
    let same = [
        ("delivered", summary.delivered == found.frames as u64),
        ("fresh", ticks.fresh == stats.fresh),
        ("repeated", ticks.repeated == stats.repeated()),
        ("empty", ticks.empty == stats.empty),
        ("skipped", ticks.skipped == cadence.map_or(0, |c| c.skipped)),
        ("longest_hold", ticks.longest_hold == hold as u64),
        (
            // In ms with 4 decimals: back to the pacer's 100 ns.
            "max_staleness_ms",
            (ticks.max_staleness_ms * 10_000.0).round() as i64 == stats.max_staleness_hns,
        ),
    ];
    let differ = same.iter().filter(|(_, same)| !same).map(|(name, _)| *name);
    let differ = differ.collect::<Vec<_>>().join(", ");
    found.replays = differ.is_empty();
    if !found.replays {
        found.problem = Some(format!("its replay and its summary differ in {differ}"));
    }
    found
}

/// What was asked, without the monitor's path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asked {
    /// The trace's length.
    pub seconds: u32,
    /// Whether the monitor is the OLED.
    pub oled: bool,
    /// What kairo-wgc-probe was given besides.
    pub probe_args: Vec<String>,
}

/// One run of kairo-wgc-probe.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct ProbeFacts {
    /// Its exit code; none if it was killed.
    pub exit_code: Option<i32>,
    /// Whether the harness killed it.
    pub killed: bool,
    /// How long it ran.
    pub seconds: f64,
    /// The last line of its standard error (`report::last_line`).
    pub message: Option<String>,
}

/// `harness.json` of a `probe` run. It names the adapter and its LUID, so it stays on the PC and in
/// `.dogfood/`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProbeReport {
    /// The format's version: 1.
    pub kairo_harness: u32,
    /// The verb that wrote it: `probe`.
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
    /// The testbed's run tag.
    pub run_tag: Option<u8>,
    /// The display.
    pub display: Option<DisplayFacts>,
    /// The adapter that drives it, and whether the probe captured on it (`None`: it wasn't asked
    /// to, or didn't get that far).
    pub adapter: Option<AdapterFacts>,
    /// Each phase.
    pub phases: Vec<PhaseRecord>,
    /// The testbed.
    pub testbed: Option<ChildFacts>,
    /// The warm-up's steady second.
    pub warmup: Option<WarmupFacts>,
    /// Why no second was steady, if the trace was taken without one: the testbed's own frames were
    /// late then, not only the capture's.
    pub unsteady: Option<String>,
    /// `kairo-wgc-probe trace`.
    pub trace: Option<ProbeFacts>,
    /// How long that trace was to be: less than asked where the OLED's limit cuts it.
    pub trace_seconds: Option<u32>,
    /// Whether the probe went 3 s or more without a new frame.
    pub possibly_frozen: Option<bool>,
    /// Windows' answer about capture without the yellow border.
    pub borderless: Option<String>,
    /// `kairo-wgc-probe caps`.
    pub caps: Option<ProbeFacts>,
    /// The trace, parsed and replayed.
    pub check: Option<TraceCheck>,
    /// Whether the trace is one gate 3 can use: whole, replaying to its summary, and not possibly
    /// frozen. `unsteady` doesn't change it, but nothing can be said of the capture's own cadence
    /// then.
    pub pass: bool,
    /// What pruning did.
    pub prune: Pruned,
    /// The files in the run folder.
    pub files: Vec<String>,
}

impl ProbeReport {
    /// A report of a run that has just started.
    pub fn new(run_id: &str, started_utc: String, request: Asked) -> ProbeReport {
        ProbeReport {
            kairo_harness: 1,
            verb: "probe",
            tool: env!("CARGO_PKG_VERSION"),
            run_id: run_id.to_owned(),
            started_utc,
            ended_utc: String::new(),
            exit_code: exit::INTERNAL,
            reason: String::new(),
            request,
            run_tag: None,
            display: None,
            adapter: None,
            phases: Vec::new(),
            testbed: None,
            warmup: None,
            unsteady: None,
            trace: None,
            trace_seconds: None,
            possibly_frozen: None,
            borderless: None,
            caps: None,
            check: None,
            pass: false,
            prune: Pruned::default(),
            files: Vec::new(),
        }
    }

    /// Records `phase`: how long it took and how it went.
    pub fn phase(&mut self, phase: Phase, seconds: f64, outcome: PhaseOutcome) {
        self.phases.push(PhaseRecord {
            name: phase.name(),
            limit_s: phase.limit_s(self.request.seconds),
            seconds: (seconds * 1_000.0).round() / 1_000.0,
            outcome,
        });
    }

    /// Adds the phases that never ran, each in its place: `caps` runs after a trace that didn't.
    pub fn skip_the_rest(&mut self) {
        let ran = std::mem::take(&mut self.phases);
        for phase in Phase::ALL {
            match ran.iter().find(|p| p.name == phase.name()) {
                Some(record) => self.phases.push(record.clone()),
                None => self.phase(phase, 0.0, PhaseOutcome::Skipped),
            }
        }
    }

    /// Keeps whether the probe captured on the monitor's adapter, by the LUID of the one it `used`:
    /// a trace on another says nothing about the engine's. `--device software` never is.
    pub fn captured_on(&mut self, used: &str, software: bool) -> Result<(), Outcome> {
        let Some(adapter) = self.adapter.as_mut().filter(|_| !software) else {
            return Ok(());
        };
        let same = used.eq_ignore_ascii_case(&adapter.luid);
        adapter.matches = Some(same);
        if same {
            return Ok(());
        }
        Err(Outcome::new(
            exit::READBACK,
            "kairo-wgc-probe captured on another adapter than the one that drives the monitor",
        ))
    }

    /// Keeps what checking the trace found, and judges it.
    pub fn judge(&mut self, check: TraceCheck) {
        self.pass = check.whole && check.replays && self.possibly_frozen == Some(false);
        self.check = Some(check);
    }

    /// The JSON text.
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// Writes the report into `folder`, whole or not at all.
    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        write_report(folder, &self.json())
    }

    /// The summary for standard output: no path, device, LUID, size, refresh rate or message.
    pub fn summary(&self) -> String {
        let mut text = summary_head(&self.run_id, self.exit_code, &self.reason, &self.phases);
        if let Some(check) = &self.check {
            let frames = check.frames;
            let seconds = self.trace_seconds.unwrap_or_default();
            let verdict = match (&check.problem, self.pass) {
                (Some(problem), _) => format!("FAIL: {problem}"),
                (None, true) => "PASS: whole, and it replays to its summary".to_owned(),
                (None, false) => "FAIL: no new frame for 3 s or more".to_owned(),
            };
            let _ = writeln!(text, "trace: {frames} frames in {seconds} s, {verdict}");
        }
        if let Some(why) = &self.unsteady {
            let _ = writeln!(text, "the testbed's own frames were not steady: {why}");
        }
        if let Some(answer) = &self.borderless {
            let _ = writeln!(
                text,
                "yellow border: Windows' answer to hiding it: {answer}"
            );
        }
        let _ = writeln!(text, "files: {}", self.files.join(", "));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{self, Command};
    use crate::report::REPORT;
    use kairo_capture::live::Live;
    use kairo_capture::mailbox::Stamp;
    use kairo_capture::report as wgc;
    use kairo_core::trace::TRACE_HEADER;
    use serde_json::{Value, json};

    #[test]
    fn the_limits_fit_the_job() {
        // pc gives kairo-devrun this number; change both together.
        let pc = include_str!("../../../tools/mac/pc");
        assert!(pc.contains("max=$((seconds + 200))"), "tools/mac/pc");
        for seconds in [1, 60, SECONDS_MAX] {
            assert_eq!(max_seconds(seconds), seconds + 200);
            // Three kills (the testbed's and kairo-wgc-probe's two) wait up to 2 s more each.
            assert!(total_limit_s(seconds) + 3 * 2 < max_seconds(seconds));
            // The testbed outlives every phase up to its stop.
            let through_the_stop = [Phase::Testbed, Phase::Warmup, Phase::Trace, Phase::Stop];
            let through_the_stop: u32 = through_the_stop.iter().map(|p| p.limit_s(seconds)).sum();
            assert!(phases::testbed_seconds(seconds) > through_the_stop);
        }
        let names = [
            "setup", "testbed", "warmup", "trace", "stop", "caps", "check",
        ];
        assert_eq!(Phase::ALL.map(Phase::name), names);
    }

    #[test]
    fn a_trace_of_the_oled_ends_while_the_testbed_moves() {
        for seconds in 1..=SECONDS_MAX {
            for ms in [0, 700, 4_000, 26_000] {
                let since = Duration::from_millis(ms);
                let trace = trace_seconds(seconds, true, since);
                // The testbed ends after 600 s there; the trace is only cut where it has to be.
                let end = since + Duration::from_secs((trace + OLED_MARGIN_S).into());
                assert!(end <= Duration::from_secs(600), "{seconds} s after {ms} ms");
                assert!((1..=seconds).contains(&trace));
                assert!(trace == seconds || trace >= 600 - 26 - 1 - OLED_MARGIN_S);
                assert_eq!(trace_seconds(seconds, false, since), seconds);
            }
        }
        assert_eq!(trace_seconds(600, true, Duration::from_secs(4)), 590);
        let late = Duration::from_secs(5_000);
        assert_eq!(trace_seconds(600, true, late), 1, "never none");
    }

    /// Every command line `probe` accepts is one kairo-wgc-probe accepts, read by its own parser.
    #[test]
    fn kairo_wgc_probe_takes_the_command_line() {
        use kairo_capture::cli::{self as wgc_cli, Device, Pick};
        for extra in [
            "",
            "--fps 120 --interval 2.7 --device software",
            "--device monitor --interval rule --fps 30",
            "--interval default",
            "--interval 0",
        ] {
            let line = format!(
                "probe --run-id probe-20261226-201500 --monitor \\\\?\\X --seconds 60 -- {extra}"
            );
            let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            let Ok(Command::Probe(request)) = cli::parse(&words) else {
                panic!("{line}");
            };
            let args = trace_args(&request.monitor, request.seconds, &request.probe_args);
            let Ok(wgc_cli::Command::Trace(config)) = wgc_cli::parse(&args) else {
                panic!("kairo-wgc-probe refuses {args:?}");
            };
            assert_eq!(config.pick, Pick::Monitor("\\\\?\\X".to_owned()));
            assert_eq!(config.seconds, 60);
            assert_eq!(config.trace.as_deref(), Some(Path::new(TRACE)));
            assert_eq!(config.device == Device::Software, request.software());
            assert_eq!(config.rate.hz() == 120, extra.contains("--fps 120"));
        }
    }

    /// What kairo-wgc-probe writes and prints for a run, by its own code: the trace and its summary.
    /// Frames come `every_hns`, some late, some replaced before they were taken; none come after
    /// `quiet_after`.
    fn recorded(rate: FrameRate, every_hns: i64, frames: i64, quiet_after: i64) -> (String, Value) {
        const START: i64 = 77_000_000_000;
        let mut live = Live::new(rate, START);
        let mut trace = format!("{TRACE_HEADER}\n");
        let mut counts = wgc::Counts::default();
        for n in 0..frames {
            let ts_hns = START + 123_456 + n * every_hns;
            let arr_hns = ts_hns + 9_000 + (n * n * 7_919) % every_hns;
            let stamp = Stamp { ts_hns, arr_hns };
            live.run_until(arr_hns);
            let line = if n % 41 == 40 {
                counts.replaced += 1;
                live.unused(stamp)
            } else {
                counts.copied += 1;
                live.ready(stamp, 0, arr_hns + 3_000)
            };
            trace.push_str(&format!("{line}\n"));
        }
        let end = START + frames * every_hns + 400_000 + quiet_after;
        trace.push_str(&format!("{}\n", live.finish(end)));
        let setup = wgc::Setup {
            target: "monitor",
            device: "monitor",
            adapter_luid: "0x00000000000abcde".to_owned(),
            size: (2_560, 1_440),
            hdr: false,
            refresh_mhz: Some(179_960),
            default_interval_ms: Some(16.0),
            interval_ms: Some(8.335),
            borderless: "allowed",
        };
        let callback = wgc::CallbackTime::default();
        let summary = wgc::Summary::new(&wgc::End::Seconds, rate, &live, counts, callback, setup);
        (trace, serde_json::to_value(&summary).unwrap())
    }

    fn read(summary: &Value) -> Summary {
        // As the harness does: from the text the probe prints.
        Summary::parse(&serde_json::to_string_pretty(summary).unwrap()).unwrap()
    }

    #[test]
    fn a_trace_replays_to_the_summary_the_probe_prints() {
        for rate in [FrameRate::Fps30, FrameRate::Fps60, FrameRate::Fps120] {
            for (every_hns, frames) in [(55_568, 2_000), (27_778, 3_000), (156_250, 500), (1, 1)] {
                let (trace, printed) = recorded(rate, every_hns, frames, 0);
                let summary = read(&printed);
                assert_eq!(summary.setup.adapter_luid, "0x00000000000abcde");
                assert_eq!(summary.setup.borderless, "allowed");
                assert!(!summary.possibly_frozen);
                let found = check(&trace, &summary);
                assert_eq!(found.problem, None, "{rate:?}, {frames} of {every_hns}");
                assert!(found.whole && found.replays);
                assert_eq!(found.frames, frames as usize);
            }
        }
    }

    #[test]
    fn a_trace_that_isnt_the_summarys_is_named() {
        let (trace, printed) = recorded(FrameRate::Fps60, 55_568, 2_000, 0);
        let problem = |trace: &str, printed: &Value| {
            let found = check(trace, &read(printed));
            assert!(!found.replays, "{found:?}");
            (found.whole, found.problem.unwrap())
        };
        let lines: Vec<&str> = trace.lines().collect();
        let without = |cut: std::ops::Range<usize>| {
            let mut kept = lines.clone();
            kept.drain(cut);
            kept.join("\n") + "\n"
        };
        // Stopped midway: whole lines, no end. Torn: the end's line itself is cut.
        let n = lines.len();
        for cut in [
            without(1_000..n),
            without(n - 1..n),
            trace.replace("\nend", "\nen"),
        ] {
            let (whole, why) = problem(&cut, &printed);
            assert!(!whole && !why.contains("differ"), "{why}");
        }
        assert!(
            problem(&without(n - 1..n), &printed)
                .1
                .contains("cut short")
        );
        assert!(problem("", &printed).1.contains("doesn't read"));
        // Lines lost on the way, but the end is there.
        let (whole, why) = problem(&without(700..760), &printed);
        assert!(
            whole && why.contains("delivered") && why.contains("fresh"),
            "{why}"
        );
        // One frame that no tick showed: only the count of frames tells.
        let unused = lines.iter().position(|l| l.ends_with(" -")).unwrap();
        let (_, why) = problem(&without(unused..unused + 1), &printed);
        assert_eq!(why, "its replay and its summary differ in delivered");
        // Each of the summary's numbers counts.
        for name in ["fresh", "repeated", "empty", "skipped", "longest_hold"] {
            let mut other = printed.clone();
            other["ticks"][name] = json!(printed["ticks"][name].as_u64().unwrap() + 1);
            let (_, why) = problem(&trace, &other);
            assert_eq!(why, format!("its replay and its summary differ in {name}"));
        }
        let mut other = printed.clone();
        let staleness = printed["ticks"]["max_staleness_ms"].as_f64().unwrap();
        other["ticks"]["max_staleness_ms"] = json!(staleness + 0.0001);
        assert!(problem(&trace, &other).1.ends_with("in max_staleness_ms"));
        // Another tick grid, or a rate that isn't Kairo's.
        other = printed.clone();
        other["phase_hns"] = json!(printed["phase_hns"].as_i64().unwrap() + 80_000);
        problem(&trace, &other);
        other = printed.clone();
        other["fps"] = json!(50);
        problem(&trace, &other);
    }

    #[test]
    fn a_summary_of_another_kind_isnt_one() {
        let (_, printed) = recorded(FrameRate::Fps60, 55_568, 10, 0);
        for (key, value) in [("kairo_wgc_trace", json!(2)), ("ticks", json!(null))] {
            let mut other = printed.clone();
            other[key] = value;
            assert_eq!(Summary::parse(&other.to_string()), None, "{key}");
        }
        assert_eq!(Summary::parse(""), None);
        assert_eq!(Summary::parse("kairo-wgc-probe: the time limit"), None);
    }

    #[test]
    fn what_kairo_wgc_probes_ends_mean() {
        let trace = |code| trace_outcome(code).map_err(|o| o.code);
        assert_eq!((trace(Some(0)), trace(Some(1))), (Ok(()), Ok(())));
        assert_eq!(trace(Some(3)), Err(exit::REFUSED));
        for code in [Some(2), Some(4), Some(DLL_NOT_FOUND), Some(-1), None] {
            assert_eq!(trace(code), Err(exit::FAILED), "{code:?}");
        }
        assert!(trace_outcome(None).unwrap_err().reason.contains("limit"));
        let report = r#"{"kairo_wgc_caps":1,"borderless":"allowed"}"#;
        assert_eq!(caps_outcome(Some(0), Some(report)), Ok(()));
        for (code, report) in [
            (Some(0), None),
            (Some(0), Some("")),
            (Some(0), Some(r#"{"kairo_wgc_caps":2}"#)),
            (Some(0), Some(r#"{"kairo_wgc_trace":1}"#)),
            (Some(4), Some(report)),
            (None, Some(report)),
        ] {
            let o = caps_outcome(code, report).unwrap_err();
            assert_eq!(o.code, exit::FAILED, "{code:?} {report:?}");
        }
        assert!(
            caps_outcome(None, None)
                .unwrap_err()
                .reason
                .contains("limit")
        );
    }

    /// A report whose every field holds a PC detail somewhere.
    fn full() -> ProbeReport {
        let asked = Asked {
            seconds: 60,
            oled: true,
            probe_args: Vec::new(),
        };
        let started = "2026-12-26T20:15:00.000Z".to_owned();
        let mut r = ProbeReport::new("probe-20261226-201500", started, asked);
        r.exit_code = exit::OK;
        r.reason = "the trace was checked".to_owned();
        r.display = Some(DisplayFacts {
            refresh_mhz: 359_979,
            source_hz: 360,
            vsync_k: 1,
            color_mode: Some("hdr".to_owned()),
        });
        r.adapter = Some(AdapterFacts {
            luid: "0x00000000000abcde".to_owned(),
            dxgi_index: 1,
            device: "abcd:1234".to_owned(),
            log_device: None,
            matches: Some(true),
        });
        let message = Some("monitor \\\\?\\DISPLAY#ABC1234#5&1 refused".to_owned());
        r.testbed = Some(ChildFacts {
            message: message.clone(),
            ..ChildFacts::default()
        });
        r.trace = Some(ProbeFacts {
            message,
            ..ProbeFacts::default()
        });
        r.trace_seconds = Some(60);
        r.possibly_frozen = Some(false);
        r.borderless = Some("allowed".to_owned());
        for phase in Phase::ALL {
            r.phase(phase, 1.25, PhaseOutcome::Ok);
        }
        r.files = vec!["caps.json".to_owned(), REPORT.to_owned()];
        r.judge(good());
        r
    }

    fn good() -> TraceCheck {
        TraceCheck {
            frames: 10_795,
            whole: true,
            replays: true,
            problem: None,
        }
    }

    #[test]
    fn an_unsteady_testbed_is_said_and_the_trace_still_counts() {
        let mut report = full();
        assert!(!report.summary().contains("steady"));
        report.warmup = None;
        report.unsteady = Some("the testbed misses frames: 368 frames due, 8 missed".to_owned());
        assert!(report.pass);
        let text = report.summary();
        assert!(text.contains(
            "PASS: whole, and it replays to its summary\n\
             the testbed's own frames were not steady: the testbed misses frames: 368 frames due, \
             8 missed\n"
        ));
        assert!(
            report
                .json()
                .contains("\"unsteady\": \"the testbed misses frames: 368")
        );
    }

    #[test]
    fn the_summary_names_nothing_of_the_pc() {
        let text = full().summary();
        assert!(text.starts_with("probe-20261226-201500: exit 0 (the trace was checked)\n"));
        assert!(text.contains("  trace        1.2 s  ok\n"), "{text}");
        assert!(
            text.contains(
                "trace: 10795 frames in 60 s, PASS: whole, and it replays to its summary\n"
            ),
            "{text}"
        );
        assert!(text.contains("yellow border: Windows' answer to hiding it: allowed\n"));
        assert!(text.contains("files: caps.json, harness.json\n"));
        for detail in [
            "DISPLAY#", "abcd", "1234", "0x0000", "359", "360", "hdr", "refused",
        ] {
            assert!(!text.contains(detail), "{detail}: {text}");
        }
    }

    #[test]
    fn a_trace_from_another_adapter_ends_the_run() {
        let on = |used: &str, software| {
            let mut r = full();
            r.adapter.as_mut().unwrap().matches = None;
            let how = r.captured_on(used, software).map_err(|o| o.code);
            (how, r.adapter.unwrap().matches)
        };
        assert_eq!(on("0x00000000000ABCDE", false), (Ok(()), Some(true)));
        let other = "0x00000000000abcdf";
        assert_eq!(on(other, false), (Err(exit::READBACK), Some(false)));
        // Windows' software renderer is an adapter of its own.
        assert_eq!(on(other, true), (Ok(()), None));
    }

    #[test]
    fn a_verdict_needs_a_whole_trace_that_replays_and_never_froze() {
        assert!(full().pass);
        let judged = |change: &dyn Fn(&mut ProbeReport, &mut TraceCheck)| {
            let (mut r, mut c) = (full(), good());
            change(&mut r, &mut c);
            r.judge(c);
            (r.pass, r.summary())
        };
        let why = || Some("why".to_owned());
        for (pass, text) in [
            judged(&|_, c| (c.whole, c.replays, c.problem) = (false, false, why())),
            judged(&|_, c| (c.replays, c.problem) = (false, why())),
        ] {
            assert!(!pass && text.contains("FAIL: why"), "{text}");
        }
        let (pass, text) = judged(&|r, _| r.possibly_frozen = Some(true));
        assert!(
            !pass && text.contains("FAIL: no new frame for 3 s"),
            "{text}"
        );
        assert!(!judged(&|r, _| r.possibly_frozen = None).0);
        // Before anything was checked.
        let mut early = full();
        (early.check, early.pass, early.borderless) = (None, false, None);
        let text = early.summary();
        assert!(
            !text.contains("frames") && !text.contains("border"),
            "{text}"
        );
    }

    #[test]
    fn the_report_round_trips_and_lists_every_phase_in_order() {
        let mut r = full();
        // The testbed was never steady: no trace, but still a stop and the capability report.
        r.phases.retain(|p| !["trace", "check"].contains(&p.name));
        r.skip_the_rest();
        let names: Vec<&str> = r.phases.iter().map(|p| p.name).collect();
        assert_eq!(names, Phase::ALL.map(Phase::name));
        let skipped = |r: &ProbeReport| -> Vec<&str> {
            let skipped = |p: &&PhaseRecord| p.outcome == PhaseOutcome::Skipped;
            r.phases.iter().filter(skipped).map(|p| p.name).collect()
        };
        assert_eq!(skipped(&r), ["trace", "check"]);
        let value: Value = serde_json::from_str(&r.json()).unwrap();
        assert_eq!(
            (&value["kairo_harness"], &value["verb"]),
            (&json!(1), &json!("probe"))
        );
        assert_eq!(value["adapter"]["match"], true);
        assert_eq!(value["phases"][3]["limit_s"], 125);
        assert_eq!(
            (&value["check"]["replays"], &value["pass"]),
            (&json!(true), &json!(true))
        );
        let dir = std::env::temp_dir().join(format!("kairo-harness-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        r.write(&dir).unwrap();
        assert!(dir.join(REPORT).is_file() && !dir.join("harness.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
