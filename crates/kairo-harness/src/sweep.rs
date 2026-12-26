// SPDX-License-Identifier: GPL-3.0-or-later
//! `sweep`, SP2's traces (docs/PLAN.md §4, M2; docs/research/16-verify-testbed/README.md §8.7): one
//! hidden `\Kairo\Run` job that shows how often Windows.Graphics.Capture should deliver on a
//! monitor. The testbed shows its motion pattern as for `probe`, once, and `kairo-wgc-probe trace`
//! follows `kairo-wgc-probe trace` at 60 fps, each at another `MinUpdateInterval` ([`list`]), the
//! last on the testbed's window. Everything is in a new folder `C:\kairo\logs\sweep-<stamp>\` (the
//! newest 5 kept); its `harness.json` holds what each kairo-wgc-probe printed, too.
//!
//! [`CaptureFacts::judge`] holds each trace against PLAN's gate: at least 99.5% fresh ticks; a
//! cadence whose p99 is at most one refresh period off a tick; at most 0.5% repeated or skipped;
//! under 1% of a core in WGC's callback; no yellow border. It judges the live numbers: those of the
//! replay at the live ticks' phase, which `probe::check` has compared with the probe's own counts.
//! Where the ticks fall between two refreshes is chance, though, and a recorder will meet every
//! case. So the report adds what the trace gives at 8 phases, and the same at 120 fps. Neither
//! changes a verdict.
//!
//! **The p99's tolerance.** Timestamps are whole counts of 100 ns, so a step between two of them is
//! wrong by less than one, and a cadence exactly on the limit measures up to 100 ns above it.
//! [`ROUNDING_HNS`] allows for that and for nothing else. 90 frames a second at 180 Hz are such a
//! cadence: steps of 2 and 4 refreshes, each one refresh off a tick. They pass at exactly 180 Hz,
//! but not on a panel a hundredth of a Hz off, nor with timestamps that jitter by a microsecond.
//!
//! Everything here is pure and tested everywhere; `sweep_run` ties it together on Windows.

use kairo_capture::interval::rule_hns;
use kairo_core::cadence::cadence;
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND};
use kairo_core::trace::{Replay, Trace, replay};
use serde::Serialize;
use serde_json::Value;

use crate::outcome::Outcome;
use crate::probe::{self, ProbeFacts, Summary, TraceCheck};
use crate::warmup::Judgement;

/// The longest each trace may be. The testbed's 600 s leave the longest list, 360 Hz's ten, about
/// 58 s each.
pub const SECONDS_MAX: u32 = 60;

/// The job's `max_seconds` that `pc harness sweep` gives `kairo-devrun`: every limit, the kills'
/// waits and some slack. tools/mac/pc writes the same number.
pub const MAX_SECONDS: u32 = 700;

/// How far above its limit whole counts of 100 ns can put the p99: less than this.
const ROUNDING_HNS: f64 = 1.0;

/// The phases a trace is replayed at, evenly spread over one tick.
const PHASES: i64 = 8;

/// The intervals research 08 (§5) and 13 (§2.4) discuss, as parts of a second: 16.67, 13.89, 11.11,
/// 8.33, 6.94, 5.56 and 2.78 ms.
const PARTS_OF_A_SECOND: [i64; 7] = [60, 72, 90, 120, 144, 180, 360];

/// How near to a whole number of refreshes an interval counts as one, in refreshes.
const WHOLE: f64 = 0.02;

/// The shortest time between two deliveries that a capture asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interval {
    /// Kairo's rule for the monitor (`kairo_capture::interval`).
    Rule,
    /// Windows' own.
    Default,
    /// This many 100 ns.
    Hns(i64),
}

/// One capture of a sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    /// Of the testbed's window, not of the monitor.
    pub window: bool,
    /// Its interval.
    pub interval: Interval,
}

/// The captures for a monitor of `refresh_mhz`, in order: at the rule and at Windows' default, then
/// at the intervals of research 08 and 13 that ask for something else there, then of the testbed's
/// window at the rule.
///
/// WGC delivers at a refresh, so an interval between two of them only says how many to wait for: one
/// such interval for each number is enough, and the rule's is the first. An interval of a whole
/// number of refreshes always stays: jitter decides whether that many pass or one more, and that is
/// what research 08 and 13 disagree about.
pub fn list(refresh_mhz: u64) -> Vec<Capture> {
    let of = |hns: i64| hns as f64 * refresh_mhz as f64 / 1e10;
    let rule = of(rule_hns(Some(refresh_mhz), FrameRate::Fps60)).ceil();
    let mut waits = vec![rule];
    let mut intervals = vec![Interval::Rule, Interval::Default];
    for hns in PARTS_OF_A_SECOND.map(|part| HNS_PER_SECOND / part) {
        let refreshes = of(hns);
        if (refreshes - refreshes.round()).abs() >= WHOLE {
            if waits.contains(&refreshes.ceil()) {
                continue;
            }
            waits.push(refreshes.ceil());
        }
        intervals.push(Interval::Hns(hns));
    }
    let on_monitor = intervals.into_iter().map(|interval| Capture {
        window: false,
        interval,
    });
    let on_window = Capture {
        window: true,
        interval: Interval::Rule,
    };
    on_monitor.chain([on_window]).collect()
}

impl Capture {
    fn target(self) -> &'static str {
        if self.window { "window" } else { "monitor" }
    }

    /// Its interval for the table; `read_back` is what Windows gave back, in ms.
    fn label(self, read_back: Option<f64>) -> String {
        let named = |name: &str| match read_back {
            Some(ms) => format!("{name}, {ms:.1} ms"),
            None => name.to_owned(),
        };
        match self.interval {
            Interval::Rule => named("rule"),
            Interval::Default => named("default"),
            Interval::Hns(hns) => format!("{:.2} ms", hns as f64 / 10_000.0),
        }
    }

    /// kairo-wgc-probe's arguments for `seconds` of it into the file `trace`: `hwnd` is the
    /// testbed's window, `extra` the caller's own (`cli::ProbeRequest::probe_args`).
    pub fn args(
        self,
        monitor: &str,
        hwnd: isize,
        seconds: u32,
        trace: &str,
        extra: &[String],
    ) -> Vec<String> {
        let hwnd = hwnd.to_string();
        let target = if self.window {
            ["--window", &hwnd]
        } else {
            ["--monitor", monitor]
        };
        let interval = match self.interval {
            Interval::Rule => "rule".to_owned(),
            Interval::Default => "default".to_owned(),
            Interval::Hns(hns) => format!("{}.{:04}", hns / 10_000, hns % 10_000),
        };
        let own = ["--fps", "60", "--interval", &interval].map(str::to_owned);
        probe::trace_args(target, seconds, trace, &[own.as_slice(), extra].concat())
    }
}

/// What a replay gives, as PLAN's gate counts it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pace {
    /// Ticks that showed a frame, and those of them that showed a new one.
    ticks: u64,
    fresh: u64,
    /// Steps from tick to tick, and the frames repeated or skipped in them.
    steps: u64,
    off: u64,
    p99_hns: f64,
}

impl Pace {
    /// `None`: the trace has no end, or less than two ticks showed a frame.
    fn of(trace: &Trace, rate: FrameRate, phase_hns: i64) -> Option<Pace> {
        let Replay::Whole(numbers) = replay(trace, rate, phase_hns) else {
            return None;
        };
        let cadence = cadence(&numbers.shown_hns, rate).ok()?;
        Some(Pace {
            ticks: numbers.stats.fresh + numbers.stats.repeated(),
            fresh: numbers.stats.fresh,
            steps: cadence.steps as u64,
            off: cadence.repeats as u64 + cadence.skipped,
            p99_hns: cadence.p99_deviation_hns,
        })
    }

    /// The rules it breaks on a monitor of `refresh_mhz`.
    fn broken(&self, refresh_mhz: u64) -> Vec<&'static str> {
        let refresh_hns = 1e10 / refresh_mhz.max(1) as f64;
        let rules = [
            ("fresh", 1_000 * self.fresh < 995 * self.ticks),
            ("p99", self.p99_hns >= refresh_hns + ROUNDING_HNS),
            ("repeated or skipped", 1_000 * self.off > 5 * self.steps),
        ];
        let broken = rules.into_iter().filter(|(_, broken)| *broken);
        broken.map(|(name, _)| name).collect()
    }

    fn cadence(&self) -> Cadence {
        let percent = |part: u64, of: u64| rounded(100.0 * part as f64 / of.max(1) as f64, 3);
        Cadence {
            fresh_percent: percent(self.fresh, self.ticks),
            p99_ms: rounded(self.p99_hns / 10_000.0, 4),
            repeated_or_skipped_percent: percent(self.off, self.steps),
        }
    }
}

fn rounded(value: f64, places: i32) -> f64 {
    let unit = 10_f64.powi(places);
    (value * unit).round() / unit
}

/// A cadence, for the report.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Cadence {
    /// Ticks that showed a new frame, of those that showed any.
    pub fresh_percent: f64,
    /// The 99th percentile of how far a step is from one tick.
    pub p99_ms: f64,
    /// Frames repeated or skipped, per step.
    pub repeated_or_skipped_percent: f64,
}

/// What a trace gives at each of [`PHASES`] phases of the ticks, the first of them the live one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Phases {
    /// At how many of them the cadence passes.
    pub pass: usize,
    /// The worst of each measure.
    pub worst: Cadence,
}

impl Phases {
    fn of(trace: &Trace, rate: FrameRate, live_hns: i64, refresh_mhz: u64) -> Option<Phases> {
        let at = |n| live_hns + n * HNS_PER_SECOND / (PHASES * rate.hz());
        let paces = (0..PHASES).map(|n| Pace::of(trace, rate, at(n)));
        let paces = paces.collect::<Option<Vec<_>>>()?;
        let worst = |a: Cadence, b: Cadence| Cadence {
            fresh_percent: a.fresh_percent.min(b.fresh_percent),
            p99_ms: a.p99_ms.max(b.p99_ms),
            repeated_or_skipped_percent: a
                .repeated_or_skipped_percent
                .max(b.repeated_or_skipped_percent),
        };
        Some(Phases {
            pass: paces
                .iter()
                .filter(|p| p.broken(refresh_mhz).is_empty())
                .count(),
            worst: paces.iter().map(Pace::cadence).reduce(worst)?,
        })
    }
}

/// What a whole trace measured.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Measured {
    /// Frames WGC delivered per second.
    pub delivered_per_s: f64,
    /// How long WGC's callback ran, as a share of the time: of one core, it used at most that.
    pub callback_percent: f64,
    /// The cadence that is judged: at 60 fps, with the ticks where they were.
    pub live: Cadence,
    /// The cadence at 60 fps with the ticks at other phases.
    pub at_60_fps: Phases,
    /// The same at 120 fps.
    pub at_120_fps: Phases,
}

/// What PLAN's gate says of a capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", content = "why", rename_all = "snake_case")]
pub enum Verdict {
    /// It meets every rule.
    Pass,
    /// The rules it breaks.
    Fail(Vec<&'static str>),
    /// It can't be judged: why.
    Unjudged(String),
}

/// What `trace` measures, and the rules it breaks.
fn measure(
    trace: &Trace,
    summary: &Summary,
    refresh_mhz: u64,
) -> Option<(Measured, Vec<&'static str>)> {
    let live_hns = summary.phase_hns;
    let live = Pace::of(trace, FrameRate::Fps60, live_hns)?;
    let frames = trace.frames().len() as i64;
    let span_hns = trace.end_hns()?.max(1);
    let callback_hns = frames * (summary.callback.mean_ms * 10_000.0).round() as i64;
    let mut broken = live.broken(refresh_mhz);
    if 100 * callback_hns >= span_hns {
        broken.push("callback");
    }
    if summary.setup.borderless != "allowed" {
        broken.push("border");
    }
    let per_span = |part: i64| part as f64 / span_hns as f64;
    let phases = |rate| Phases::of(trace, rate, live_hns, refresh_mhz);
    let measured = Measured {
        delivered_per_s: rounded(per_span(frames * HNS_PER_SECOND), 2),
        callback_percent: rounded(100.0 * per_span(callback_hns), 4),
        live: live.cadence(),
        at_60_fps: phases(FrameRate::Fps60)?,
        at_120_fps: phases(FrameRate::Fps120)?,
    };
    Some((measured, broken))
}

/// What a capture left to judge it by.
#[derive(Debug, Clone, PartialEq)]
pub struct Taken {
    /// What kairo-wgc-probe printed, and what the harness reads of it.
    pub printed: Option<Value>,
    /// See `printed`.
    pub summary: Summary,
    /// The trace's text.
    pub trace: String,
    /// Whether it captured on the adapter that drives the monitor.
    pub adapter: Result<(), Outcome>,
    /// How steady the testbed was meanwhile; `None` if its log didn't read.
    pub testbed: Option<Judgement>,
}

/// One capture, for the report and the table.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptureFacts {
    #[serde(skip)]
    capture: Capture,
    /// Its place in the list, `01` on, and the name of its files.
    pub name: String,
    /// `monitor`, or `window` for the testbed's.
    pub target: &'static str,
    /// Its interval, as the table gives it.
    pub interval: String,
    /// How long it was to be.
    pub seconds: u32,
    /// kairo-wgc-probe's run.
    pub probe: Option<ProbeFacts>,
    /// What it printed.
    pub summary: Option<Value>,
    /// The trace, parsed and replayed.
    pub check: Option<TraceCheck>,
    /// What it measured, if it is whole.
    #[serde(flatten)]
    pub measured: Option<Measured>,
    /// The verdict.
    #[serde(flatten)]
    pub verdict: Verdict,
}

impl CaptureFacts {
    /// The `n`th of a list, of `seconds`, before anything is known of it.
    pub fn new(capture: Capture, n: usize, seconds: u32) -> CaptureFacts {
        CaptureFacts {
            capture,
            name: format!("{n:02}"),
            target: capture.target(),
            interval: capture.label(None),
            seconds,
            probe: None,
            summary: None,
            check: None,
            measured: None,
            verdict: Verdict::Unjudged("it didn't run".to_owned()),
        }
    }

    /// The file name of its trace.
    pub fn trace(&self) -> String {
        format!("{}.trace", self.name)
    }

    /// Judges it on a monitor of `refresh_mhz` by what it left, or says why it left nothing.
    pub fn judge(&mut self, taken: &Result<Taken, Outcome>, refresh_mhz: u64) {
        let taken = match taken {
            Ok(taken) => taken,
            Err(failed) => {
                self.verdict = Verdict::Unjudged(failed.text());
                return;
            }
        };
        let summary = &taken.summary;
        self.summary = taken.printed.clone();
        self.interval = self.capture.label(summary.setup.interval_ms);
        let check = probe::check(&taken.trace, summary);
        let trace = Trace::parse(&taken.trace).ok().filter(|_| check.replays);
        let measured = trace.and_then(|trace| measure(&trace, summary, refresh_mhz));
        let unsteady = match &taken.testbed {
            Some(Judgement::Steady(_)) => None,
            Some(Judgement::Unsteady(u)) => Some(format!("{}: {}", u.reason, u.figures())),
            Some(Judgement::NoClock) => Some("display off: no vblank timing".to_owned()),
            Some(Judgement::Ended(_)) => Some("the testbed ended".to_owned()),
            None => Some("the testbed's log doesn't read".to_owned()),
        };
        let frozen = summary
            .possibly_frozen
            .then(|| "no new frame for 3 s or more".to_owned());
        let why = check
            .problem
            .clone()
            .or(frozen)
            .or(taken.adapter.as_ref().err().map(Outcome::text))
            .or(unsteady);
        self.check = Some(check);
        self.measured = measured.as_ref().map(|(measured, _)| *measured);
        self.verdict = match (why, measured) {
            (Some(why), _) => Verdict::Unjudged(why),
            (None, None) => Verdict::Unjudged("too few frames".to_owned()),
            (None, Some((_, broken))) if broken.is_empty() => Verdict::Pass,
            (None, Some((_, broken))) => Verdict::Fail(broken),
        };
    }

    /// Its row under [`HEAD`]: no path, device, LUID, size or refresh rate.
    pub fn row(&self) -> String {
        let verdict = match &self.verdict {
            Verdict::Pass => "PASS".to_owned(),
            Verdict::Fail(broken) => format!("FAIL: {}", broken.join(", ")),
            Verdict::Unjudged(why) => format!("can't be judged: {why}"),
        };
        let numbers = match &self.measured {
            Some(m) => [
                format!("{:.1}", m.delivered_per_s),
                format!("{:.2}", m.live.fresh_percent),
                format!("{:.3}", m.live.p99_ms),
                format!("{:.2}", m.live.repeated_or_skipped_percent),
                format!("{:.3}", m.callback_percent),
            ],
            None => ["-"; 5].map(str::to_owned),
        };
        let [per_s, fresh, p99, off, callback] = numbers;
        let (target, interval) = (self.target, &self.interval);
        format!(
            "{target:<8}{interval:<17}{per_s:>6}{fresh:>9}{p99:>9}{off:>12}{callback:>12}  {verdict}"
        )
    }
}

/// The table's head.
pub const HEAD: &str =
    "target  interval          per s  fresh %   p99 ms  rep+skip %  callback %  verdict";

/// `sweep`'s own part of `harness.json`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct SweepReport {
    /// How many captures the monitor's list has.
    pub planned: usize,
    /// Those that were tried, in order.
    pub captures: Vec<CaptureFacts>,
    /// The line under the table, once the sweep is over.
    pub result: Option<String>,
}

impl SweepReport {
    /// The sweep is over: writes the line under its table, if it has a row.
    pub fn conclude(&mut self) {
        self.result = (!self.captures.is_empty()).then(|| self.cheapest());
    }

    /// The line under the table: the interval that passes on this monitor with the fewest frames
    /// delivered, the first in the list on a tie, and whether it does so at every phase.
    fn cheapest(&self) -> String {
        let named = |c: &CaptureFacts, m: &Measured| {
            format!("{} ({:.0} frames a second)", c.interval, m.delivered_per_s)
        };
        let fewest = |fits: &dyn Fn(&Verdict, &Measured) -> bool| {
            let monitor = self.captures.iter().filter(|c| c.target == "monitor");
            monitor
                .filter_map(|c| c.measured.as_ref().map(|m| (c, m)))
                .filter(|(c, m)| fits(&c.verdict, m))
                .min_by_key(|(_, m)| m.delivered_per_s.round() as i64)
        };
        let everywhere = |m: &Measured| m.at_60_fps.pass == PHASES as usize;
        let mut line = match fewest(&|v, _| *v == Verdict::Pass) {
            Some((c, m)) => {
                let mut line = format!("cheapest interval that passes: {}", named(c, m));
                if everywhere(m) {
                    line += ", at every phase of the ticks";
                } else {
                    line += &format!(", but at only {} of {PHASES} phases", m.at_60_fps.pass);
                    line += &match fewest(&|v, m| *v == Verdict::Pass && everywhere(m)) {
                        Some((c, m)) => format!("; at every phase: {}", named(c, m)),
                        None => "; none does at every phase".to_owned(),
                    };
                }
                line
            }
            None => {
                let border = Verdict::Fail(vec!["border"]);
                let but = fewest(&|v, _| *v == border)
                    .map(|(c, m)| format!("; but for the yellow border, {} would", named(c, m)));
                format!("no interval passes{}", but.unwrap_or_default())
            }
        };
        let judged = |c: &&CaptureFacts| !matches!(c.verdict, Verdict::Unjudged(_));
        let missing = self.planned - self.captures.iter().filter(judged).count();
        if missing > 0 {
            line += &format!(" ({missing} of {} captures not judged)", self.planned);
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use kairo_capture::mailbox::Stamp;
    use kairo_capture::report::CallbackTime;

    use crate::probe::tests::{START, read, stage, written};
    use crate::probe::{Phase, share_of_seconds, total_limit_s};
    use crate::testbed::OLED_SECONDS_MAX;
    use crate::warmup::{Basis, Steady, Unsteady};

    /// The PC's monitors, the slow and fast ends of their nominal rates, and GitHub's.
    const MONITORS: [u64; 5] = [360_000, 359_979, 180_000, 179_960, 64_000];

    /// One tick at 60 fps, rounded down.
    const TICK: i64 = 166_666;

    fn labels(refresh_mhz: u64) -> Vec<String> {
        let label = |c: Capture| c.label(None) + if c.window { " of the window" } else { "" };
        list(refresh_mhz).into_iter().map(label).collect()
    }

    #[test]
    fn each_monitor_gets_the_intervals_that_differ_there() {
        let fast = [
            "rule",
            "default",
            "16.67 ms",
            "13.89 ms",
            "11.11 ms",
            "8.33 ms",
            "6.94 ms",
            "5.56 ms",
            "2.78 ms",
            "rule of the window",
        ];
        assert_eq!(labels(360_000), fast);
        assert_eq!(labels(359_979), fast);
        // The rule is 8.33 ms there, and 6.94 ms waits for the same refresh.
        let slower = [
            "rule",
            "default",
            "16.67 ms",
            "13.89 ms",
            "11.11 ms",
            "5.56 ms",
            "2.78 ms",
            "rule of the window",
        ];
        assert_eq!(labels(180_000), slower);
        assert_eq!(labels(179_960), slower);
        let slowest = ["rule", "default", "16.67 ms", "rule of the window"];
        assert_eq!(labels(64_000), slowest);
        assert_eq!(labels(60_000), slowest);
    }

    #[test]
    fn every_capture_of_the_longest_list_ends_before_the_testbed_does() {
        // pc gives kairo-devrun this number; change both together.
        let pc = include_str!("../../../tools/mac/pc");
        assert!(
            pc.contains(&format!("max={MAX_SECONDS}")),
            "tools/mac/pc: {MAX_SECONDS}"
        );
        // Three kills (the testbed's and kairo-wgc-probe's two) wait up to 2 s more each.
        let limits = total_limit_s(&Phase::SWEEP, SECONDS_MAX);
        assert!(limits + 3 * 2 < MAX_SECONDS, "{limits}");
        for refresh_mhz in MONITORS {
            let count = list(refresh_mhz).len() as u32;
            for asked in 1..=SECONDS_MAX {
                // From the first capture's start on, each takes up to 2 s more than its trace.
                for (mut ms, more) in [(4_000, 0), (4_000, 150), (25_000, 2_000)] {
                    for left in (1..=count).rev() {
                        let since = Duration::from_millis(ms);
                        let seconds = share_of_seconds(asked, since, left);
                        assert!((1..=asked).contains(&seconds));
                        assert!(
                            seconds == asked || seconds >= 50,
                            "{refresh_mhz}: {seconds}"
                        );
                        ms += u64::from(seconds) * 1_000 + more;
                    }
                    assert!(ms < u64::from(OLED_SECONDS_MAX) * 1_000, "{ms}");
                }
            }
        }
    }

    /// Every command line of every list is one kairo-wgc-probe accepts, read by its own parser.
    #[test]
    fn kairo_wgc_probe_takes_every_capture() {
        use kairo_capture::cli::{Command, Device, Pick, parse};
        use kairo_capture::interval::Interval as Wgc;
        let software = ["--device", "software"].map(str::to_owned);
        for refresh_mhz in MONITORS {
            for (n, capture) in list(refresh_mhz).into_iter().enumerate() {
                let facts = CaptureFacts::new(capture, n + 1, 58);
                let args = capture.args("\\\\?\\X", 263_330, 58, &facts.trace(), &software);
                let Ok(Command::Trace(config)) = parse(&args) else {
                    panic!("kairo-wgc-probe refuses {args:?}");
                };
                let pick = if capture.window {
                    Pick::Window(263_330)
                } else {
                    Pick::Monitor("\\\\?\\X".to_owned())
                };
                assert_eq!(config.pick, pick);
                let interval = match capture.interval {
                    Interval::Rule => Wgc::Rule,
                    Interval::Default => Wgc::OsDefault,
                    // Not one unit longer: a whole number of refreshes would always wait one more.
                    Interval::Hns(hns) => Wgc::Hns(hns),
                };
                assert_eq!(config.interval, interval);
                assert_eq!((config.rate, config.seconds), (FrameRate::Fps60, 58));
                assert_eq!(config.device, Device::Software);
                let trace = config.trace.unwrap();
                assert_eq!(trace.to_str(), Some(format!("{:02}.trace", n + 1).as_str()));
            }
        }
    }

    /// A capture that left `written`, on the right adapter, beside a steady testbed.
    fn taken((trace, printed): (String, Value)) -> Taken {
        Taken {
            summary: read(&printed),
            printed: Some(printed),
            trace,
            adapter: Ok(()),
            testbed: Some(Judgement::Steady(Steady {
                basis: Basis::Display,
                frames: 10_800,
                display_share: 1.0,
                median_step_hns: 55_555.0,
                step_hns: 55_555.6,
                misses: 0,
            })),
        }
    }

    fn judged(taken: Taken, refresh_mhz: u64) -> CaptureFacts {
        let mut facts = CaptureFacts::new(list(refresh_mhz)[0], 1, 60);
        facts.judge(&Ok(taken), refresh_mhz);
        facts
    }

    /// 30 s of frames every `every` refreshes of `hz`, each timestamp off by up to `jitter_hns`.
    fn every(every: u32, hz: f64, jitter_hns: i64) -> Taken {
        let at = |n: i64| (n as f64 * f64::from(every) * 1e7 / hz) as i64;
        let count = (30.0 * hz / f64::from(every)) as i64;
        let frame = |n: i64| {
            let off = n * n * 7_919 % (2 * jitter_hns + 1) - jitter_hns;
            let ts_hns = START + 50_000 + at(n) + off;
            let arr_hns = START + 65_000 + at(n);
            (Stamp { ts_hns, arr_hns }, false)
        };
        let end = START + 50_000 + at(count);
        let callback = CallbackTime::default();
        taken(written(
            FrameRate::Fps60,
            (0..count).map(frame),
            end,
            callback,
        ))
    }

    /// How old the content at tick 0 is in [`stepping`], so that skipping some never makes it newer
    /// than its tick.
    const BEHIND: i64 = 2_000_000;

    /// One tick after the other whose content moves on by each of `steps`; 0 brings no new frame.
    /// The capture ends `after_hns` after the last tick.
    fn stepping(steps: &[i64], after_hns: i64, callback: CallbackTime) -> Taken {
        let tick = |n: usize| START + n as i64 * HNS_PER_SECOND / 60;
        let mut ts_hns = START - BEHIND;
        let mut frames = vec![(ts_hns, tick(0))];
        for (n, step) in steps.iter().enumerate() {
            ts_hns += step;
            if *step != 0 {
                frames.push((ts_hns, tick(n + 1)));
            }
        }
        let stamp = |(ts_hns, tick)| Stamp {
            ts_hns,
            arr_hns: tick - 10_000,
        };
        let frames = frames.into_iter().map(|frame| (stamp(frame), false));
        let end = tick(steps.len()) + after_hns;
        taken(written(FrameRate::Fps60, frames, end, callback))
    }

    /// `count` steps of one tick, with others spread among them.
    fn steps(count: usize, others: &[i64]) -> Vec<i64> {
        let mut steps = vec![TICK; count];
        for (n, other) in others.iter().enumerate() {
            steps[50 + 70 * n] = *other;
        }
        steps
    }

    #[test]
    fn an_even_capture_passes_at_every_phase() {
        // 60 a second from 180 Hz, with 20 µs of jitter.
        let facts = judged(every(3, 180.0, 200), 180_000);
        assert_eq!(facts.verdict, Verdict::Pass);
        let m = facts.measured.unwrap();
        assert_eq!((m.delivered_per_s, m.live.fresh_percent), (60.0, 100.0));
        assert_eq!(m.live.repeated_or_skipped_percent, 0.0);
        assert_eq!(m.at_60_fps.pass, 8);
        // Every other tick has nothing new at 120 fps.
        assert_eq!(m.at_120_fps.pass, 0);
        assert!((49.0..51.0).contains(&m.at_120_fps.worst.fresh_percent));
        // 120 a second from 360 Hz are enough for both.
        let facts = judged(every(3, 360.0, 200), 360_000);
        assert_eq!(facts.verdict, Verdict::Pass);
        let m = facts.measured.unwrap();
        assert_eq!((m.at_60_fps.pass, m.at_120_fps.pass), (8, 8));
    }

    fn broken(names: &[&'static str]) -> Verdict {
        Verdict::Fail(names.to_vec())
    }

    #[test]
    fn repeated_and_skipped_ticks_pass_up_to_half_a_percent_together() {
        let verdict = |others: &[i64]| {
            let taken = stepping(&steps(1_000, others), 1_000, CallbackTime::default());
            judged(taken, 180_000).verdict
        };
        const SKIP: i64 = 2 * TICK;
        assert_eq!(verdict(&[SKIP; 5]), Verdict::Pass);
        assert_eq!(verdict(&[SKIP; 6]), broken(&["repeated or skipped"]));
        assert_eq!(verdict(&[SKIP, 0, SKIP, 0, SKIP]), Verdict::Pass);
        assert_eq!(
            verdict(&[SKIP, 0, SKIP, 0, SKIP, SKIP]),
            broken(&["repeated or skipped"])
        );
    }

    #[test]
    fn fresh_ticks_pass_from_99_5_percent() {
        // 995 of 1,000 ticks, then 994. Every tick that isn't fresh is a repeat, too.
        let verdict = |repeats: usize| {
            let steps = steps(999, &vec![0; repeats]);
            judged(stepping(&steps, 1_000, CallbackTime::default()), 180_000).verdict
        };
        assert_eq!(verdict(5), broken(&["repeated or skipped"]));
        assert_eq!(verdict(6), broken(&["fresh", "repeated or skipped"]));
    }

    #[test]
    fn the_p99_may_be_one_refresh_and_what_rounding_adds() {
        // Every other frame is shown `late_hns` further on, at 160 Hz: a refresh of 62,500.0.
        let facts = |late_hns: i64| {
            let ts = |n: i64| n * HNS_PER_SECOND / 60 + n % 2 * late_hns;
            let steps: Vec<i64> = (0..1_000).map(|n| ts(n + 1) - ts(n)).collect();
            judged(stepping(&steps, 1_000, CallbackTime::default()), 160_000)
        };
        let on_the_limit = facts(62_500);
        assert_eq!(on_the_limit.verdict, Verdict::Pass);
        assert_eq!(on_the_limit.measured.unwrap().live.p99_ms, 6.2501);
        assert_eq!(facts(62_501).verdict, broken(&["p99"]));
    }

    /// 90 frames a second at 180 Hz are on the limit: steps of 2 and 4 refreshes.
    #[test]
    fn judder_of_one_refresh_passes_only_at_exactly_180_hz() {
        let facts = judged(every(2, 180.0, 0), 180_000);
        assert_eq!(facts.verdict, Verdict::Pass);
        let m = facts.measured.unwrap();
        assert_eq!((m.delivered_per_s, m.live.p99_ms), (90.0, 5.5556));
        for (taken, refresh_mhz) in [
            (every(2, 179.96, 0), 179_960),
            (every(2, 179.99, 0), 179_990),
            (every(2, 180.0, 10), 180_000),
        ] {
            let facts = judged(taken, refresh_mhz);
            assert_eq!(facts.verdict, broken(&["p99"]), "{refresh_mhz}");
            assert_eq!(facts.measured.unwrap().at_60_fps.pass, 0);
        }
    }

    #[test]
    fn the_callback_passes_below_one_percent_of_a_core() {
        // 1,001 calls of 168.5 µs in 100 times as long, and in 100 ns more.
        let calls = CallbackTime {
            calls: 1_001,
            total_hns: 1_001 * 1_685,
            max_hns: 5_000,
        };
        let after = 100 * calls.total_hns - BEHIND - 1_000 * HNS_PER_SECOND / 60;
        let facts = |after_hns| judged(stepping(&steps(1_000, &[]), after_hns, calls), 180_000);
        let at_the_limit = facts(after);
        assert_eq!(at_the_limit.verdict, broken(&["callback"]));
        assert_eq!(at_the_limit.measured.unwrap().callback_percent, 1.0);
        assert_eq!(facts(after + 1).verdict, Verdict::Pass);
    }

    #[test]
    fn the_yellow_border_must_be_gone() {
        for answer in ["denied_by_user", "denied_by_system", "no_answer"] {
            let mut border = every(3, 180.0, 0);
            border.summary.setup.borderless = answer.to_owned();
            assert_eq!(judged(border, 180_000).verdict, broken(&["border"]));
        }
    }

    #[test]
    fn what_cant_be_judged_neither_passes_nor_fails() {
        let why = |taken: Result<Taken, Outcome>| {
            let mut facts = CaptureFacts::new(list(180_000)[0], 1, 60);
            facts.judge(&taken, 180_000);
            let Verdict::Unjudged(why) = facts.verdict else {
                panic!("{:?}", facts.verdict);
            };
            (why, facts.measured.is_some())
        };
        let good = || every(3, 180.0, 0);
        let with = |change: &dyn Fn(&mut Taken)| {
            let mut taken = good();
            change(&mut taken);
            why(Ok(taken))
        };

        // Nothing for 3 s: it fails every rule of the cadence, but who knows why.
        let frame = |n: i64| {
            let ts_hns = START + n * TICK;
            let arr_hns = ts_hns + 9_000;
            (Stamp { ts_hns, arr_hns }, false)
        };
        let end = START + 300 * TICK + 30_100_000;
        let callback = CallbackTime::default();
        let frozen = written(FrameRate::Fps60, (0..300).map(frame), end, callback);
        let frozen = why(Ok(taken(frozen)));
        assert_eq!(frozen, ("no new frame for 3 s or more".to_owned(), true));

        let cut = with(&|t| t.trace.truncate(t.trace.rfind("end ").unwrap()));
        assert_eq!(cut.0, "the trace is cut short: it has no end line");
        let lost = with(&|t| {
            let lines: Vec<&str> = t.trace.lines().collect();
            t.trace = [&lines[..700], &lines[760..]].concat().join("\n") + "\n";
        });
        assert!(
            lost.0
                .starts_with("its replay and its summary differ in delivered")
        );
        assert!(!cut.1 && !lost.1, "no numbers without the whole trace");

        let elsewhere = Outcome::new(4, "another adapter");
        let adapter = with(&|t| t.adapter = Err(elsewhere.clone()));
        assert_eq!(adapter, ("another adapter".to_owned(), true));

        let unsteady = Judgement::Unsteady(Unsteady {
            reason: "the testbed misses frames",
            due: 10_800,
            missed: 11,
            shown: 10_789,
        });
        let testbed = |judgement: Option<Judgement>| with(&|t| t.testbed = judgement.clone());
        assert_eq!(
            testbed(Some(unsteady)).0,
            "the testbed misses frames: 10800 frames due, 11 missed, 10789 displayed"
        );
        testbed(Some(Judgement::NoClock));
        testbed(Some(Judgement::Ended("stdin".to_owned())));
        assert_eq!(testbed(None).0, "the testbed's log doesn't read");

        let failed = Outcome::new(1, "the capture failed").with("why".to_owned());
        assert_eq!(
            why(Err(failed)),
            ("the capture failed: why".to_owned(), false)
        );
        let one = written(FrameRate::Fps60, [frame(1)], START + 3 * TICK, callback);
        assert_eq!(why(Ok(taken(one))), ("too few frames".to_owned(), false));
    }

    /// A capture that passes with the ticks where they were can still fail elsewhere.
    #[test]
    fn a_pass_says_at_how_many_phases_it_holds() {
        // Frames come within 5 µs of the ticks' third phase, on either side.
        let frame = |n: i64| {
            let ts_hns = START + 2 * HNS_PER_SECOND / 480 + n * HNS_PER_SECOND / 60;
            let arr_hns = ts_hns - 3_000 + if n % 3 == 0 { 50 } else { -50 };
            (Stamp { ts_hns, arr_hns }, false)
        };
        let end = START + 1_800 * TICK;
        let callback = CallbackTime::default();
        let lucky = written(FrameRate::Fps60, (0..1_800).map(frame), end, callback);
        let facts = judged(taken(lucky), 180_000);
        assert_eq!(facts.verdict, Verdict::Pass);
        let phases = facts.measured.unwrap().at_60_fps;
        assert_eq!(phases.pass, 7);
        assert!(phases.worst.fresh_percent < 70.0, "{phases:?}");
        assert!(phases.worst.repeated_or_skipped_percent > 60.0);
    }

    /// The report of the 180 Hz monitor whose captures ended with `verdicts`: at each, how many
    /// frames a second it delivered and at how many phases it passed.
    fn sweep(verdicts: &[(Verdict, f64, usize)]) -> SweepReport {
        let list = list(180_000);
        let captures = list.iter().zip(verdicts).enumerate();
        let captures = captures.map(|(n, (&capture, (verdict, per_s, pass)))| {
            let mut facts = judged(every(3, 180.0, 0), 180_000);
            facts.name = format!("{:02}", n + 1);
            facts.target = capture.target();
            facts.interval = capture.label(Some(8.3333));
            facts.verdict = verdict.clone();
            let measured = facts.measured.as_mut().unwrap();
            measured.delivered_per_s = *per_s;
            measured.at_60_fps.pass = *pass;
            facts
        });
        let mut report = SweepReport {
            planned: list.len(),
            captures: captures.collect(),
            result: None,
        };
        report.conclude();
        report
    }

    #[test]
    fn the_last_line_names_the_cheapest_interval_that_passes() {
        let pass = |per_s, phases| (Verdict::Pass, per_s, phases);
        let fail = |per_s| (broken(&["p99"]), per_s, 0);
        // rule, default, 16.67, 13.89, 11.11, 5.56 and 2.78 ms, and the window at the rule.
        let line = |verdicts: &[(Verdict, f64, usize)]| sweep(verdicts).result.unwrap();
        assert_eq!(
            line(&[
                pass(90.0, 8),
                fail(62.1),
                fail(48.2),
                pass(60.01, 8),
                pass(59.98, 8),
                pass(180.0, 8),
                pass(180.0, 8),
                pass(30.0, 8),
            ]),
            "cheapest interval that passes: 13.89 ms (60 frames a second), at every phase of the \
             ticks"
        );
        let lucky = [
            pass(90.0, 8),
            pass(60.0, 5),
            fail(48.2),
            pass(60.0, 8),
            fail(90.0),
            fail(180.0),
            pass(180.0, 8),
            pass(90.0, 8),
        ];
        assert_eq!(
            line(&lucky),
            "cheapest interval that passes: default, 8.3 ms (60 frames a second), but at only 5 of \
             8 phases; at every phase: 13.89 ms (60 frames a second)"
        );
        assert!(
            line(&lucky[..2]).contains("; at every phase: rule, 8.3 ms (90 frames a second) (")
        );
        assert!(
            line(&lucky[1..2]).ends_with(
                "but at only 5 of 8 phases; none does at every phase (7 of 8 captures not judged)"
            ),
            "{}",
            line(&lucky[1..2])
        );
        // Only the window passes: that is no interval for the monitor.
        let mut none = vec![fail(90.0); 7];
        none.push(pass(90.0, 8));
        assert_eq!(line(&none), "no interval passes");
        none[3] = (broken(&["border"]), 60.0, 8);
        none[4] = (broken(&["p99", "border"]), 30.0, 0);
        none[6] = (Verdict::Unjudged("why".to_owned()), 20.0, 8);
        assert_eq!(
            line(&none),
            "no interval passes; but for the yellow border, 13.89 ms (60 frames a second) would (1 \
             of 8 captures not judged)"
        );
        assert_eq!(sweep(&[]).result, None, "nothing ran");
    }

    #[test]
    fn a_row_has_every_number_and_nothing_of_the_pc() {
        let mut facts = judged(every(2, 179.96, 0), 179_960);
        assert_eq!(
            [HEAD, &facts.row()],
            [
                "target  interval          per s  fresh %   p99 ms  rep+skip %  callback %  verdict",
                "monitor rule, 8.3 ms       90.0   100.00    5.561        0.00       0.000  FAIL: p99",
            ]
        );
        let failed = Outcome::new(1, "the capture failed");
        facts = CaptureFacts::new(list(180_000)[7], 8, 60);
        facts.judge(&Err(failed), 180_000);
        assert_eq!(
            facts.row(),
            "window  rule                  -        -        -           -           -  can't be \
             judged: the capture failed"
        );
        let mut all = sweep(&vec![(Verdict::Pass, 90.0, 8); 8]);
        all.captures.push(facts);
        for capture in &all.captures {
            for detail in ["0x0000", "2560", "179", "180", "hdr", "luid", "trace"] {
                assert!(
                    !capture.row().contains(detail),
                    "{detail}: {}",
                    capture.row()
                );
            }
        }
    }

    /// What a stopped sweep leaves, and a whole one's report.
    #[test]
    fn the_report_holds_every_capture_and_says_if_it_was_stopped() {
        let report = sweep(&[(Verdict::Pass, 90.0, 8), (broken(&["p99"]), 60.0, 0)]);
        let facts = stage("sweep", "sweep-20261226-201500", &Phase::SWEEP);
        let value: Value = serde_json::from_str(&facts.json(&report)).unwrap();
        assert_eq!(
            (&value["verb"], &value["exit_code"]),
            (&"sweep".into(), &0.into())
        );
        assert_eq!(value["planned"], 8);
        assert_eq!(value["result"], report.result.as_deref().unwrap());
        let phases = value["phases"].as_array().unwrap();
        let names: Vec<&Value> = phases.iter().map(|p| &p["name"]).collect();
        assert_eq!(names, ["setup", "testbed", "warmup", "captures", "stop"]);
        let [first, second] = &value["captures"].as_array().unwrap()[..] else {
            panic!("{value:#}");
        };
        assert_eq!(
            (&first["name"], &first["target"]),
            (&"01".into(), &"monitor".into())
        );
        assert_eq!(
            (&first["verdict"], &first["why"]),
            (&"pass".into(), &Value::Null)
        );
        assert_eq!(first["summary"]["kairo_wgc_trace"], 1);
        assert_eq!(first["check"]["replays"], true);
        assert_eq!(first["live"]["fresh_percent"], 100.0);
        assert_eq!(first["at_60_fps"]["pass"], 8);
        assert!(first["at_120_fps"]["worst"]["p99_ms"].is_number());
        assert_eq!(second["verdict"], "fail");
        assert_eq!(second["why"], serde_json::json!(["p99"]));

        let asked = facts.request.clone();
        let stopped =
            probe::StageFacts::new("sweep", "sweep-20261226-201500", String::new(), asked);
        let value: Value = serde_json::from_str(&stopped.json(&report)).unwrap();
        assert_eq!(value["reason"], "stopped before its end");
        assert_eq!(value["exit_code"], crate::phases::exit::INTERNAL);
    }
}
