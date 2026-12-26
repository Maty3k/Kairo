// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 2 (docs/research/16-verify-testbed/README.md §8.3): whether the testbed presents
//! steadily and its display shows frames at the refresh, judged from its log over the last
//! second of frames: 3 s after it was ready, then every second until one is steady or the
//! phase's limit has passed. So a few late frames while Windows settles the new window cost a
//! second, not the run. A display that has gone dark gives no display times, and nothing wakes
//! it: the harness stops with "display off" (exit 3).
//!
//! `sweep` has the same judgement made over each of its captures ([`judge_capture`]).

use std::cmp::Reverse;
use std::time::Duration;

use kairo_core::testbed_log::{TestbedLog, TestbedRecord};

use crate::outcome::{self, Outcome};
use crate::phases::{Phase, exit};

/// How long the testbed settles before its first judgement, in seconds.
pub const SETTLE_S: u32 = 3;
/// How far the median step per frame may be from the frame period, as a share.
pub const STEP_TOLERANCE: f64 = 0.01;
/// The most frames in the window that may be missed, as a share.
pub const MISSED_MAX: f64 = 0.01;
/// The most frames that may be missed over a whole capture, as a share: what research 16 §4.12
/// asks of the testbed over a run.
pub const CAPTURE_MISSED_MAX: f64 = 0.001;
/// The least share of the window's frames that must have display times.
pub const DISPLAY_SHARE_MIN: f64 = 0.9;

/// What the steady display was judged by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// The display times DXGI's statistics gave.
    Display,
    /// The present times, after `e no_frame_statistics` (research 16 risk 7).
    Present,
}

impl Basis {
    /// Its name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Present => "present",
        }
    }
}

/// A steady warm-up's figures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Steady {
    /// What it was judged by.
    pub basis: Basis,
    /// The frames in the window.
    pub frames: usize,
    /// The share of them with a display time.
    pub display_share: f64,
    /// The median step per frame of the judged times, in 100 ns.
    pub median_step_hns: f64,
    /// The frame period: k vblanks, in 100 ns.
    pub step_hns: f64,
    /// The window's missed frames.
    pub misses: usize,
}

/// A window that wasn't steady: why, and its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsteady {
    /// Why.
    pub reason: &'static str,
    /// The frames due in it.
    pub due: u64,
    /// Those that missed their vblank, or aren't in the log yet.
    pub missed: u64,
    /// Those with a display time.
    pub shown: u64,
}

impl Unsteady {
    /// Its frames, in words.
    pub fn figures(&self) -> String {
        format!(
            "{} frames due, {} missed, {} displayed",
            self.due, self.missed, self.shown
        )
    }
}

/// The judgement.
#[derive(Debug, Clone, PartialEq)]
pub enum Judgement {
    /// Steady: go on to the capture.
    Steady(Steady),
    /// Not this second; a later one may be.
    Unsteady(Unsteady),
    /// No second can be judged: the display gives no vblank times (exit 3).
    NoClock,
    /// The testbed ended its log, with this reason.
    Ended(String),
}

/// The median of `values`, which aren't empty.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Judges the last second of `log`, a testbed drawing one frame every `k` vblanks.
pub fn judge(log: &TestbedLog, k: u32) -> Judgement {
    judge_last(log, k, log.header.fps.max(1) as usize, MISSED_MAX)
}

/// Judges the last `seconds` of `log`, a capture that has just ended. Frames are numbered by time,
/// so it goes back that many numbers, however many of those frames the testbed missed.
pub fn judge_capture(log: &TestbedLog, k: u32, seconds: u32) -> Judgement {
    let due = u64::from(log.header.fps.max(1)) * u64::from(seconds);
    let last = log.frames().last().map_or(0, |f| f.frame);
    let count = match last.checked_sub(due) {
        Some(before) => log.frames().filter(|f| f.frame > before).count(),
        None => due as usize,
    };
    judge_last(log, k, count, CAPTURE_MISSED_MAX)
}

/// Judges the last `due` frames that `log` has.
fn judge_last(log: &TestbedLog, k: u32, due: usize, missed_max: f64) -> Judgement {
    let mut no_statistics = false;
    for record in &log.records {
        if let TestbedRecord::Event(e) = record {
            match e.name() {
                "end" => {
                    let reason = e
                        .fields()
                        .iter()
                        .find(|(key, _)| key == "reason")
                        .map_or("", |(_, v)| v.as_str());
                    return Judgement::Ended(reason.to_owned());
                }
                "no_vblank_timing" => return Judgement::NoClock,
                "no_frame_statistics" => no_statistics = true,
                _ => {}
            }
        }
    }
    let frames: Vec<_> = log.frames().filter(|f| f.frame >= 1).collect();
    if frames.len() < due {
        return Judgement::Unsteady(Unsteady {
            reason: "display off: too few frames",
            due: due as u64,
            missed: (due - frames.len()) as u64,
            shown: frames.iter().filter(|f| f.display_hns.is_some()).count() as u64,
        });
    }
    let window = &frames[frames.len() - due..];
    let (first, last) = (window[0].frame, window[window.len() - 1].frame);
    let misses = log
        .records
        .iter()
        .filter(|r| matches!(r, TestbedRecord::Miss(n, _) if (first..=last).contains(n)))
        .count();
    let shown = window.iter().filter(|f| f.display_hns.is_some()).count();
    let unsteady = |reason| {
        Judgement::Unsteady(Unsteady {
            reason,
            due: last - first + 1,
            missed: misses as u64,
            shown: shown as u64,
        })
    };
    if misses as f64 > missed_max * window.len() as f64 {
        return unsteady("the testbed misses frames");
    }
    let step_hns = f64::from(k) * 1e10 / log.header.refresh_mhz.max(1) as f64;
    let off = |median: f64| (median - step_hns).abs() > STEP_TOLERANCE * step_hns;
    let steps = |time: &dyn Fn(usize) -> Option<i64>| -> Vec<f64> {
        window
            .windows(2)
            .enumerate()
            .filter_map(|(i, pair)| {
                let (a, b) = (time(i)?, time(i + 1)?);
                Some((b - a) as f64 / (pair[1].frame - pair[0].frame) as f64)
            })
            .collect()
    };
    let presents = steps(&|i| Some(window[i].present_hns));
    let present_median = median(presents);
    if off(present_median) {
        return unsteady("the testbed doesn't present at the frame rate");
    }
    let display_share = shown as f64 / window.len() as f64;
    let mut steady = Steady {
        basis: Basis::Present,
        frames: window.len(),
        display_share,
        median_step_hns: present_median,
        step_hns,
        misses,
    };
    if no_statistics {
        return Judgement::Steady(steady);
    }
    if display_share < DISPLAY_SHARE_MIN {
        return unsteady("display off: too few display times");
    }
    let displays = steps(&|i| window[i].display_hns);
    if displays.is_empty() {
        return unsteady("display off: too few display times");
    }
    let display_median = median(displays);
    if off(display_median) {
        return unsteady("display off: display times don't advance at the refresh");
    }
    steady.basis = Basis::Display;
    steady.median_step_hns = display_median;
    Judgement::Steady(steady)
}

/// What the harness does next.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Look again shortly.
    Wait,
    /// Start the capture.
    Capture(Steady),
    /// The phase's limit has passed without a steady second: why.
    NeverSteady(Outcome),
    /// Stop the run.
    Stop(Outcome),
}

/// The warm-up so far: the seconds judged, none of them steady.
#[derive(Debug, Default)]
pub struct WarmUp {
    /// How many judgements have been made, those of a log that didn't read included.
    judged: u32,
    unsteady: Vec<Unsteady>,
}

impl WarmUp {
    /// What to do `elapsed` after the testbed was ready, its log judged as `judgement` (`None`:
    /// it doesn't read). What ends the run ends it at once; the rest waits for the next second.
    pub fn next(&mut self, elapsed: Duration, judgement: Option<Judgement>) -> Next {
        let due = elapsed >= Duration::from_secs((SETTLE_S + self.judged).into());
        let over = elapsed >= Duration::from_secs(Phase::Warmup.limit_s(0).into());
        match judgement {
            Some(Judgement::Ended(reason)) => return Next::Stop(outcome::testbed_ended(&reason)),
            Some(Judgement::NoClock) => {
                let reason = "display off: no vblank timing";
                return Next::Stop(Outcome::new(exit::REFUSED, reason));
            }
            _ if !due => return Next::Wait,
            Some(Judgement::Steady(steady)) => return Next::Capture(steady),
            Some(Judgement::Unsteady(second)) => self.unsteady.push(second),
            None => {}
        }
        self.judged += 1;
        if over {
            self.never_steady()
        } else {
            Next::Wait
        }
    }

    /// Why no second was steady: the last one's reason, with its figures and the best one's.
    fn never_steady(&self) -> Next {
        // The fewest missed, then the most shown.
        let best = self
            .unsteady
            .iter()
            .min_by_key(|s| (s.missed, Reverse(s.shown)));
        let (Some(last), Some(best)) = (self.unsteady.last(), best) else {
            let reason = "the testbed's log doesn't read";
            return Next::Stop(Outcome::new(exit::FAILED, reason));
        };
        Next::NeverSteady(Outcome::new(exit::REFUSED, last.reason).with(format!(
            "{} in the last second; {} in the best of {}",
            last.figures(),
            best.figures(),
            self.unsteady.len()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A borderless vsync log at `fps` on a 179.96 Hz panel, frames 0..`frames`, each shown a
    /// vblank after its present, changed by `change` (a record line or `None` to drop it).
    pub(crate) fn log(
        fps: u32,
        frames: u64,
        events: &str,
        change: impl Fn(u64, String) -> Option<String>,
    ) -> TestbedLog {
        let k = (179.96 / f64::from(fps)).round();
        let period = 1e10 / 179_960.0;
        let mut text = format!(
            "# kairo-testbed 1\nh pattern=1 run=5 mode=borderless pace=vsync fps={fps} F={fps} size=1920x1080 refresh_mhz=179960 hdr=0 sdr_white_nits=- max_nits=- start_hns=10000000\n{events}"
        );
        for n in 0..frames {
            let t = 10_000_000 + (n as f64 * k * period).round() as i64;
            let line = format!("f {n} {t} {} {}\n", t - 20_000, t + period.round() as i64);
            if let Some(line) = change(n, line) {
                text.push_str(&line);
            }
        }
        TestbedLog::parse(&text).unwrap()
    }

    fn steady(j: &Judgement) -> Steady {
        match j {
            Judgement::Steady(s) => *s,
            other => panic!("{other:?}"),
        }
    }

    fn unsteady(reason: &'static str, due: u64, missed: u64, shown: u64) -> Judgement {
        Judgement::Unsteady(Unsteady {
            reason,
            due,
            missed,
            shown,
        })
    }

    #[test]
    fn a_steady_run_is_judged_by_its_display_times() {
        for (fps, k) in [(180, 1), (90, 2), (60, 3)] {
            let s = steady(&judge(&log(fps, u64::from(fps) * 3, "", |_, l| Some(l)), k));
            assert_eq!(s.basis, Basis::Display, "{fps}");
            assert_eq!((s.frames, s.misses), (fps as usize, 0));
            assert!((s.median_step_hns - s.step_hns).abs() < 2.0, "{fps}: {s:?}");
        }
    }

    #[test]
    fn display_times_off_by_two_percent_are_off() {
        let skewed = log(180, 540, "", |n, line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let display = 10_000_000 + (n as f64 * 1.02 * 1e10 / 179_960.0).round() as i64;
            Some(format!("f {n} {} {} {display}\n", words[2], words[3]))
        });
        let reason = "display off: display times don't advance at the refresh";
        assert_eq!(judge(&skewed, 1), unsteady(reason, 180, 0, 180));
    }

    #[test]
    fn without_statistics_the_presents_decide() {
        let dark = log(180, 540, "e no_frame_statistics\n", |_, line| {
            let mut words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            words[4] = "-".to_owned();
            Some(words.join(" ") + "\n")
        });
        assert_eq!(steady(&judge(&dark, 1)).basis, Basis::Present);
        // The same log without the event: its display is off.
        let text = dark.to_text().replace("e no_frame_statistics\n", "");
        assert_eq!(
            judge(&TestbedLog::parse(&text).unwrap(), 1),
            unsteady("display off: too few display times", 180, 0, 0)
        );
        let clockless = log(
            180,
            540,
            "e no_frame_statistics\ne no_vblank_timing\n",
            |_, l| Some(l),
        );
        assert_eq!(judge(&clockless, 1), Judgement::NoClock);
    }

    #[test]
    fn misses_few_frames_and_an_end() {
        // 3 frames missed among the last 180 presented (2%).
        let missing = log(180, 540, "", |n, line| match n {
            500..=502 => Some(format!("m {n} vblank\n")),
            _ => Some(line),
        });
        assert_eq!(
            judge(&missing, 1),
            unsteady("the testbed misses frames", 183, 3, 180)
        );
        // Frame 0 isn't judged.
        let short = log(180, 100, "", |_, l| Some(l));
        assert_eq!(
            judge(&short, 1),
            unsteady("display off: too few frames", 180, 81, 99)
        );
        let ended = log(180, 540, "e end reason=hdr_changed\n", |_, l| Some(l));
        assert_eq!(judge(&ended, 1), Judgement::Ended("hdr_changed".to_owned()));
        // A torn last line is left out, not misread.
        let text = log(180, 540, "", |_, l| Some(l)).to_text() + "f 540 123";
        let torn = TestbedLog::parse(&text).unwrap();
        assert!(torn.torn_tail());
        assert_eq!(steady(&judge(&torn, 1)).frames, 180);
    }

    /// A capture's length is judged as a whole, and by a stricter limit than a second is.
    #[test]
    fn a_capture_may_miss_a_thousandth_of_its_frames() {
        // 20 s, or 3,600 frames, after a second that lost 40.
        let missing = |last: u64| {
            log(180, 3_841, "", |n, line| match n {
                100..=139 => Some(format!("m {n} vblank\n")),
                _ if n > 1_000 && n <= 1_000 + last => Some(format!("m {n} vblank\n")),
                _ => Some(line),
            })
        };
        let judged = steady(&judge_capture(&missing(3), 1, 20));
        assert_eq!((judged.frames, judged.misses), (3_597, 3));
        assert_eq!(
            judge_capture(&missing(4), 1, 20),
            unsteady("the testbed misses frames", 3_600, 4, 3_596)
        );
        // A second more, and the one that lost 40 counts.
        assert_eq!(
            judge_capture(&missing(0), 1, 21),
            unsteady("the testbed misses frames", 3_780, 40, 3_740)
        );
        // A third missed from the start on, in a capture nearly as long as the log.
        let thirds = log(180, 3_841, "", |n, line| match n % 3 {
            2 => Some(format!("m {n} vblank\n")),
            _ => Some(line),
        });
        assert_eq!(
            judge_capture(&thirds, 1, 21),
            unsteady("the testbed misses frames", 3_780, 1_260, 2_520)
        );
        let Judgement::Unsteady(too_long) = judge_capture(&missing(0), 1, 22) else {
            panic!("it only ran for 21 s");
        };
        assert_eq!(too_long.reason, "display off: too few frames");
    }

    /// Looks every 100 ms, as the harness does, until the warm-up is over: when that was, how
    /// many judgements were made, and what came of it.
    fn warm_up(judgement: impl Fn(u64) -> Option<Judgement>) -> (u64, u32, Next) {
        let mut warm_up = WarmUp::default();
        for ms in (0..60_000).step_by(100) {
            let next = warm_up.next(Duration::from_millis(ms), judgement(ms));
            if next != Next::Wait {
                return (ms, warm_up.judged, next);
            }
        }
        panic!("the warm-up never ended");
    }

    #[test]
    fn the_capture_starts_at_the_first_steady_second() {
        let good = judge(&log(180, 540, "", |_, l| Some(l)), 1);
        let missing = || Some(unsteady("the testbed misses frames", 182, 2, 180));
        // Steady from the start: after the settling time, and no later.
        let (ms, judged, next) = warm_up(|_| Some(good.clone()));
        assert_eq!((ms, judged), (3_000, 0));
        assert_eq!(next, Next::Capture(steady(&good)));
        // Two late frames in the third second cost one second, not the run.
        let (ms, judged, next) = warm_up(|ms| {
            if ms < 3_700 {
                missing()
            } else {
                Some(good.clone())
            }
        });
        assert_eq!((ms, judged), (4_000, 1));
        assert_eq!(next, Next::Capture(steady(&good)));
        // The last second allowed can still be the steady one.
        let (ms, _, next) = warm_up(|ms| {
            if ms < 9_100 {
                missing()
            } else {
                Some(good.clone())
            }
        });
        assert_eq!((ms, next), (10_000, Next::Capture(steady(&good))));
    }

    #[test]
    fn a_refusal_carries_its_figures() {
        // The fifth second judged is the best; the display then goes dark.
        let (ms, judged, next) = warm_up(|ms| {
            Some(match ms / 1_000 {
                0..=6 => unsteady("the testbed misses frames", 185, 5, 180),
                7 => unsteady("the testbed misses frames", 182, 2, 179),
                _ => unsteady("display off: too few display times", 182, 2, 12),
            })
        });
        assert_eq!((ms, judged), (10_000, 8));
        let Next::NeverSteady(o) = next else {
            panic!("{next:?}")
        };
        assert_eq!(o.code, exit::REFUSED);
        assert_eq!(
            o.text(),
            "display off: too few display times: 182 frames due, 2 missed, 12 displayed in the \
             last second; 182 frames due, 2 missed, 179 displayed in the best of 8"
        );
    }

    #[test]
    fn what_ends_the_run_ends_it_at_once() {
        let stop = |judgement: Option<Judgement>| match warm_up(|_| judgement.clone()) {
            (ms, _, Next::Stop(o)) => (ms, o.code, o.text()),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            stop(Some(Judgement::Ended("hdr_changed".to_owned()))),
            (0, exit::REFUSED, "the monitor's HDR changed".to_owned())
        );
        assert_eq!(
            stop(Some(Judgement::NoClock)),
            (0, exit::REFUSED, "display off: no vblank timing".to_owned())
        );
        // A log that never reads isn't the PC refusing.
        assert_eq!(
            stop(None),
            (
                10_000,
                exit::FAILED,
                "the testbed's log doesn't read".to_owned()
            )
        );
    }
}
