// SPDX-License-Identifier: GPL-3.0-or-later
//! `sweep`, SP2's traces (docs/research/16-verify-testbed/README.md §8.7; the pure parts are
//! `crate::sweep`): what `probe` does before and after its trace (`crate::probe_run`), and in
//! between one kairo-wgc-probe after the other beside the same testbed. A capture that fails costs
//! its own row, the testbed's end all that would follow. Each row goes to standard output at once
//! and `harness.json` is written after every capture, so a sweep that `kairo-devrun` stops keeps
//! what it has.

use std::io::Write;

use crate::cli::ProbeRequest;
use crate::outcome::Outcome;
use crate::phases::exit;
use crate::probe::{self, Phase};
use crate::probe_run::{Paths, Stage, refuse};
use crate::prune;
use crate::ready::Ready;
use crate::sweep::{self, Capture, CaptureFacts, SweepReport, Taken};
use crate::testbed::OLED_SECONDS_MAX;

/// Runs `request`; returns the exit code.
pub fn run(request: &ProbeRequest) -> u8 {
    Paths::new(&request.run_id).map_or_else(|o| refuse(&o), |paths| run_in(request, paths))
}

fn run_in(request: &ProbeRequest, paths: Paths) -> u8 {
    let mut stage = match Stage::new("sweep", request, paths) {
        Ok(stage) => stage,
        Err(o) => return refuse(&o),
    };
    let mut report = SweepReport::default();
    let outcome = match phases(&mut stage, &mut report) {
        Ok(()) => Outcome::new(exit::OK, "every capture was taken"),
        Err(o) => o,
    };
    report.conclude();
    stage.finish(&Phase::SWEEP, &outcome, &report, |report, _| {
        report
            .result
            .iter()
            .map(|line| format!("{line}\n"))
            .collect()
    })
}

/// Runs the phases in order; the first that went wrong says why.
fn phases(stage: &mut Stage<'_>, report: &mut SweepReport) -> Result<(), Outcome> {
    stage.step(Phase::Setup, |s| {
        s.setup(prune::KEEP_SWEEP, prune::Kind::Sweep)
    })?;
    // The OLED's limit on any monitor: a forgotten `--oled` can't wear it.
    let captured = stage
        .step(Phase::Testbed, |s| s.start_testbed(OLED_SECONDS_MAX))
        .and_then(|ready| stage.step(Phase::Warmup, Stage::warm_up).map(|()| ready))
        .and_then(|ready| stage.step(Phase::Captures, |s| captures(s, report, &ready)));
    stage.stop();
    captured
}

/// The monitor's list, one capture after the other. The first that failed says why, or the testbed
/// if it ended.
fn captures(
    stage: &mut Stage<'_>,
    report: &mut SweepReport,
    testbed: &Ready,
) -> Result<(), Outcome> {
    let request = stage.request;
    let list = sweep::list(testbed.refresh_mhz);
    report.planned = list.len();
    let (id, count, seconds) = (&request.run_id, list.len(), request.seconds);
    say(&format!(
        "{id}: {count} captures at 60 fps, at most {seconds} s each"
    ));
    say(sweep::HEAD);
    let mut all = Ok(());
    for (n, &capture) in list.iter().enumerate() {
        let left = (list.len() - n) as u32;
        let seconds = probe::share_of_seconds(request.seconds, stage.since.elapsed(), left);
        let mut facts = CaptureFacts::new(capture, n + 1, seconds);
        let taken = take(stage, capture, &mut facts, testbed);
        facts.judge(&taken, testbed.refresh_mhz);
        say(&facts.row());
        report.captures.push(facts);
        let _ = stage.write(report);
        match taken.and_then(|taken| taken.adapter) {
            Err(o) if !stage.moving() => return Err(o),
            this => all = all.and(this),
        }
    }
    all
}

/// One capture while the testbed moves, and what it left.
fn take(
    stage: &mut Stage<'_>,
    capture: Capture,
    facts: &mut CaptureFacts,
    testbed: &Ready,
) -> Result<Taken, Outcome> {
    let request = stage.request;
    let trace = facts.trace();
    let (monitor, extra) = (&request.monitor, &request.probe_args);
    let args = capture.args(monitor, testbed.hwnd, facts.seconds, &trace, extra);
    let (printed, summary) = stage.trace(&facts.name, &args, facts.seconds, &mut facts.probe)?;
    let testbed = stage.steadiness(facts.seconds);
    let used = &summary.setup.adapter_luid;
    let adapter = stage.facts.captured_on(used, request.software());
    Ok(Taken {
        printed: serde_json::from_str(&printed).ok(),
        trace: stage.read_trace(&trace)?,
        summary,
        adapter,
        testbed,
    })
}

fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform;
    use crate::probe_run::tests::{Run, kill_the_testbed, monitor, once_there, outcomes};
    use crate::report::REPORT;

    /// The second capture finds a file in its trace's place and fails: the third starts all the
    /// same. The testbed dies during that one: there is no fourth. A sweep that is stopped at any
    /// point has left the captures before it.
    #[test]
    fn a_capture_may_fail_but_the_testbed_may_not_end() {
        let _alone = platform::desktop();
        let Some(monitor) = monitor() else { return };
        let run = Run::new("sweep-20261226-201500", "sweep", &monitor, 3);
        let trace = |n: u32| run.folder().join(format!("0{n}.trace"));
        let taken = trace(2);
        let spoiler = once_there(trace(1), || std::fs::write(taken, "taken"));
        let so_far = run.folder().join(REPORT);
        let killer = once_there(trace(3), || {
            let left = std::fs::read_to_string(so_far);
            kill_the_testbed().and(left)
        });
        let (code, report) = run.go(run_in);
        spoiler.join().unwrap().unwrap();
        let left: serde_json::Value =
            serde_json::from_str(&killer.join().unwrap().unwrap()).unwrap();
        eprintln!("{report:#}");
        assert_eq!(left["reason"], "stopped before its end");
        assert_eq!(left["captures"].as_array().map(Vec::len), Some(2));
        assert_eq!(code, exit::FAILED);
        assert_eq!(report["reason"], "the testbed ended during the run");
        assert_eq!(outcomes(&report), ["ok", "ok", "ok", "failed", "ok"]);
        assert_eq!(report["planned"], 4, "GitHub's monitor has 64 Hz");
        let captures = report["captures"].as_array().unwrap();
        let why = |n: usize| captures[n]["why"].as_str().unwrap_or_default();
        assert_eq!(captures.len(), 3);
        assert!(captures[0]["check"]["replays"] == true && captures[0]["seconds"] == 3);
        assert!(captures[0]["delivered_per_s"].as_f64().unwrap() > 0.0);
        assert!(why(1).contains("couldn't write its trace"), "{}", why(1));
        assert_eq!(why(2), "the testbed ended during the run");
        for capture in &captures[1..] {
            assert_eq!(capture["verdict"], "unjudged");
            assert!(capture["probe"].is_object() && capture["check"].is_null());
        }
    }
}
