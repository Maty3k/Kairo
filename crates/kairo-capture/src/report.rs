// SPDX-License-Identifier: GPL-3.0-or-later
//! What `kairo-wgc-probe` prints at the end of a trace: aggregates only, as one JSON object on
//! standard output. With the monitor's refresh rate and the adapter in it, it is a record of the
//! PC: it stays out of the trace and out of the repository (docs/milestones/M1.md, Formats).

use kairo_core::cadence::cadence;
use kairo_core::timeline::FrameRate;
use serde::Serialize;

use crate::cli::exit;
use crate::live::{FROZEN_HNS, Live};

/// The version of the trace summary's format.
pub const SUMMARY_VERSION: u32 = 1;

/// Why a capture ended by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The window closed (a game may only have swapped it for another), or the monitor went away.
    Closed,
    /// The graphics device was removed or reset.
    DeviceLost(String),
    /// Something else failed.
    Failed(String),
}

/// What ended a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// Its time was up.
    Seconds,
    /// Standard input ended.
    StdinEof,
    /// The capture ended.
    Capture(Ended),
    /// The trace couldn't be written.
    Trace(String),
}

impl End {
    /// Its name in the summary.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Seconds => "seconds",
            Self::StdinEof => "stdin_eof",
            Self::Capture(Ended::Closed) => "target_closed",
            Self::Capture(Ended::DeviceLost(_)) => "device_lost",
            Self::Capture(Ended::Failed(_)) => "capture_failed",
            Self::Trace(_) => "trace_failed",
        }
    }

    /// Whether the run saw all there was to see until it stopped, so its trace gets an end line.
    pub fn is_whole(&self) -> bool {
        matches!(
            self,
            Self::Seconds | Self::StdinEof | Self::Capture(Ended::Closed)
        )
    }

    /// The exit code: a run to its end can still be a frozen one.
    pub fn exit(&self, frozen: bool) -> u8 {
        match self {
            Self::Seconds | Self::StdinEof if frozen => exit::FROZEN,
            Self::Seconds | Self::StdinEof => exit::OK,
            Self::Capture(Ended::Closed) => exit::TARGET,
            Self::Capture(_) => exit::DEVICE,
            Self::Trace(_) => exit::USAGE,
        }
    }
}

/// How often frames came, in ms: nearest-rank percentiles of the steps between consecutive
/// `SystemRelativeTime`s.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Steps {
    p1: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

impl Steps {
    fn of(steps: &[i64]) -> Option<Steps> {
        let mut sorted = steps.to_vec();
        sorted.sort_unstable();
        let at = |percent| percentile(&sorted, percent).map(ms);
        Some(Steps {
            p1: at(1)?,
            p50: at(50)?,
            p95: at(95)?,
            p99: at(99)?,
            max: at(100)?,
        })
    }
}

/// The nearest-rank percentile of sorted values, `percent` from 1 to 100.
fn percentile(sorted: &[i64], percent: usize) -> Option<i64> {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

/// 100 ns as ms.
pub fn ms(hns: i64) -> f64 {
    hns as f64 / 10_000.0
}

/// What the capture itself counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Counts {
    /// Frames that reached our textures.
    pub copied: u64,
    /// Frames a newer one replaced before they were taken.
    pub replaced: u64,
    /// Frames without a picture to use: an empty one, or one too large for WGC's pool.
    pub unusable: u64,
    /// Times the picture's size changed.
    pub resizes: u64,
    /// Times the monitor's HDR was switched on or off.
    pub hdr_changes: u64,
}

/// How long the `FrameArrived` callback ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CallbackTime {
    /// Calls.
    pub calls: u64,
    /// All of them together, in 100 ns.
    pub total_hns: i64,
    /// The longest, in 100 ns.
    pub max_hns: i64,
}

/// What was captured, and how.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Setup {
    /// `monitor` or `window`.
    pub target: &'static str,
    /// `monitor` (the adapter that drives it) or `software`.
    pub device: &'static str,
    /// The device's adapter.
    pub adapter_luid: String,
    /// The picture's size at the end.
    pub size: (u32, u32),
    /// Whether frames were FP16 at the end, for a monitor in HDR.
    pub hdr: bool,
    /// The monitor's refresh rate, in mHz.
    pub refresh_mhz: Option<u64>,
    /// `MinUpdateInterval` as it was before it was set; `None` where Windows doesn't have it.
    pub default_interval_ms: Option<f64>,
    /// `MinUpdateInterval` as it was read back.
    pub interval_ms: Option<f64>,
    /// Windows' answer about capture without a border.
    pub borderless: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Ticks {
    fresh: u64,
    repeated: u64,
    empty: u64,
    /// Content steps of 2 ticks or more: the ticks they passed over.
    skipped: u64,
    /// The most ticks in a row that showed one frame.
    longest_hold: usize,
    max_staleness_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Callback {
    mean_ms: f64,
    max_ms: f64,
}

/// The summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    kairo_wgc_trace: u32,
    ended: &'static str,
    /// No usable frame for 3 s or more, or none at all.
    possibly_frozen: bool,
    fps: i64,
    /// The replay's `phase_hns`: with it, a replay of the trace gives `ticks` again.
    phase_hns: i64,
    delivered: u64,
    counts: Counts,
    step_ms: Option<Steps>,
    longest_quiet_ms: f64,
    ticks: Ticks,
    callback: Callback,
    setup: Setup,
}

impl Summary {
    /// The summary of a run that `live` has finished.
    pub fn new(
        end: &End,
        rate: FrameRate,
        live: &Live,
        counts: Counts,
        callback: CallbackTime,
        setup: Setup,
    ) -> Summary {
        let numbers = live.numbers();
        let cadence = cadence(&numbers.shown_hns, rate).ok();
        Summary {
            kairo_wgc_trace: SUMMARY_VERSION,
            ended: end.name(),
            possibly_frozen: counts.copied == 0 || live.longest_quiet_hns() >= FROZEN_HNS,
            fps: rate.hz(),
            phase_hns: live.phase_hns(),
            delivered: counts.copied + counts.replaced + counts.unusable,
            counts,
            step_ms: Steps::of(live.ts_steps()),
            longest_quiet_ms: ms(live.longest_quiet_hns()),
            ticks: Ticks {
                fresh: numbers.stats.fresh,
                repeated: numbers.stats.repeated(),
                empty: numbers.stats.empty,
                skipped: cadence.map_or(0, |c| c.skipped),
                longest_hold: cadence.map_or(numbers.shown_hns.len(), |c| c.longest_hold),
                max_staleness_ms: ms(numbers.stats.max_staleness_hns),
            },
            callback: Callback {
                mean_ms: ms(callback.total_hns / callback.calls.max(1) as i64),
                max_ms: ms(callback.max_hns),
            },
            setup,
        }
    }

    /// Whether the capture may have been frozen.
    pub fn possibly_frozen(&self) -> bool {
        self.possibly_frozen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::Stamp;
    use serde_json::json;

    #[test]
    fn percentiles_are_nearest_rank() {
        let hundred: Vec<i64> = (1..=100).collect();
        for p in [1, 50, 95, 99, 100] {
            assert_eq!(percentile(&hundred, p), Some(p as i64));
        }
        assert_eq!(percentile(&[7], 1), Some(7));
        assert_eq!(percentile(&[1, 2, 3], 50), Some(2));
        assert_eq!(percentile(&[1, 2, 3, 4], 50), Some(2));
        assert_eq!(percentile(&[1, 2, 3, 4], 95), Some(4));
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(Steps::of(&[]), None);
        assert_eq!(
            Steps::of(&[-20_000, 160_000]).map(|s| (s.p1, s.max)),
            Some((-2.0, 16.0))
        );
    }

    #[test]
    fn every_end_has_its_name_its_exit_code_and_its_end_line() {
        let why = || "why".to_owned();
        for (end, name, code, whole) in [
            (End::Seconds, "seconds", 0, true),
            (End::StdinEof, "stdin_eof", 0, true),
            (End::Capture(Ended::Closed), "target_closed", 3, true),
            (
                End::Capture(Ended::DeviceLost(why())),
                "device_lost",
                4,
                false,
            ),
            (
                End::Capture(Ended::Failed(why())),
                "capture_failed",
                4,
                false,
            ),
            (End::Trace(why()), "trace_failed", 2, false),
        ] {
            assert_eq!(
                (end.name(), end.exit(false), end.is_whole()),
                (name, code, whole)
            );
            let frozen = if code == 0 { 1 } else { code };
            assert_eq!(end.exit(true), frozen, "{name}: a frozen run never exits 0");
        }
    }

    fn setup() -> Setup {
        Setup {
            target: "monitor",
            device: "software",
            adapter_luid: "0x0000000000012345".to_owned(),
            size: (640, 360),
            hdr: false,
            refresh_mhz: Some(60_000),
            default_interval_ms: Some(16.0),
            interval_ms: Some(8.3333),
            borderless: "allowed",
        }
    }

    #[test]
    fn the_summary_holds_aggregates_and_the_setup() {
        let mut live = Live::new(FrameRate::Fps60, 1_000);
        for n in 0..4 {
            let t = 1_000 + n * 333_334;
            let (ts_hns, arr_hns) = (t, t + 500);
            live.ready(Stamp { ts_hns, arr_hns }, 0, t + 600);
        }
        live.finish(1_001_100);
        let counts = Counts {
            copied: 4,
            ..Counts::default()
        };
        let callback = CallbackTime {
            calls: 4,
            total_hns: 400,
            max_hns: 250,
        };
        let summary = Summary::new(
            &End::Seconds,
            FrameRate::Fps60,
            &live,
            counts,
            callback,
            setup(),
        );
        assert!(!summary.possibly_frozen());
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            json!({
                "kairo_wgc_trace": 1, "ended": "seconds", "possibly_frozen": false, "fps": 60,
                "phase_hns": 0, "delivered": 4,
                "counts": {"copied": 4, "replaced": 0, "unusable": 0, "resizes": 0, "hdr_changes": 0},
                "step_ms": {"p1": 33.3334, "p50": 33.3334, "p95": 33.3334, "p99": 33.3334, "max": 33.3334},
                "longest_quiet_ms": 33.3334,
                "ticks": {"fresh": 3, "repeated": 3, "empty": 0, "skipped": 2, "longest_hold": 2,
                          "max_staleness_ms": 16.6667},
                "callback": {"mean_ms": 0.01, "max_ms": 0.025},
                "setup": {"target": "monitor", "device": "software", "adapter_luid": "0x0000000000012345",
                          "size": [640, 360], "hdr": false, "refresh_mhz": 60_000,
                          "default_interval_ms": 16.0, "interval_ms": 8.3333, "borderless": "allowed"},
            })
        );
    }

    #[test]
    fn a_run_without_frames_or_with_a_3_s_gap_is_possibly_frozen() {
        let summary = |live: &Live, copied| {
            let counts = Counts {
                copied,
                ..Counts::default()
            };
            let callback = CallbackTime::default();
            Summary::new(
                &End::Seconds,
                FrameRate::Fps60,
                live,
                counts,
                callback,
                setup(),
            )
        };
        let mut none = Live::new(FrameRate::Fps60, 0);
        none.finish(10_000);
        assert!(summary(&none, 0).possibly_frozen());
        for (end_hns, frozen) in [(FROZEN_HNS - 1, false), (FROZEN_HNS, true)] {
            let mut live = Live::new(FrameRate::Fps60, 0);
            let (ts_hns, arr_hns) = (0, 0);
            live.ready(Stamp { ts_hns, arr_hns }, 0, 0);
            live.finish(end_hns);
            assert_eq!(summary(&live, 1).possibly_frozen(), frozen);
        }
    }
}
