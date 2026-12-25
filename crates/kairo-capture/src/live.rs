// SPDX-License-Identifier: GPL-3.0-or-later
//! kairo-core's pacer run live on a capture, so that a replay of the trace it writes
//! (`kairo_core::trace::replay`, with [`Live::phase_hns`]) gives the same numbers exactly.
//!
//! As in the replay, a tick shows the frames that were ready at its exact time or before. A live
//! tick runs a little later, so it runs before any frame that got ready in between is pushed.

use kairo_core::pacer::{Frame, Pacer, PacerStats};
use kairo_core::timeline::{self, FrameRate, HNS_PER_SECOND};
use kairo_core::trace::{Numbers, TraceFrame, end_line};

use crate::mailbox::Stamp;

/// Without a usable frame for this long, a capture may be frozen: it is never called healthy.
pub const FROZEN_HNS: i64 = 3 * HNS_PER_SECOND;

/// The live pacer. Every time given to it is in QPC 100 ns; the trace's count from the first
/// frame's `SystemRelativeTime`.
pub struct Live {
    rate: FrameRate,
    start_hns: i64,
    first_ts: Option<i64>,
    pacer: Option<Pacer>,
    numbers: Numbers,
    last_ts: Option<i64>,
    ts_steps: Vec<i64>,
    last_usable: i64,
    longest_quiet: i64,
}

impl Live {
    /// A pacer whose tick 0 is at `start_hns`, when the capture starts.
    pub fn new(rate: FrameRate, start_hns: i64) -> Live {
        Live {
            rate,
            start_hns,
            first_ts: None,
            pacer: None,
            numbers: Numbers {
                stats: PacerStats::default(),
                shown_hns: Vec::new(),
            },
            last_ts: None,
            ts_steps: Vec::new(),
            last_usable: start_hns,
            longest_quiet: 0,
        }
    }

    /// The trace line of a frame that never reaches the pacer.
    pub fn unused(&mut self, stamp: Stamp) -> TraceFrame {
        self.line(stamp, None)
    }

    /// Gives the pacer a frame that was copied into slot `id` by `ready_hns`; returns its trace
    /// line.
    pub fn ready(&mut self, stamp: Stamp, id: u32, ready_hns: i64) -> TraceFrame {
        let line = self.line(stamp, Some(ready_hns));
        self.quiet_until(ready_hns);
        self.last_usable = ready_hns;
        let (phase, rate) = (self.phase_hns(), self.rate);
        let ready = ready_hns - self.zero();
        let mut pacer = self.pacer.take().unwrap_or_else(|| {
            let first = timeline::tick_at_or_after(ready, phase, rate);
            Pacer::new(rate, phase, first)
        });
        while !timeline::at_or_before(ready, pacer.next_tick(), phase, rate) {
            self.tick(&mut pacer);
        }
        pacer.push(Frame {
            ts_hns: line.ts_hns,
            id,
        });
        self.pacer = Some(pacer);
        line
    }

    /// Runs the ticks whose time is before `now_hns`.
    pub fn run_until(&mut self, now_hns: i64) {
        let (now, phase) = (now_hns - self.zero(), self.phase_hns());
        if let Some(mut pacer) = self.pacer.take() {
            while !timeline::at_or_before(now, pacer.next_tick(), phase, self.rate) {
                self.tick(&mut pacer);
            }
            self.pacer = Some(pacer);
        }
    }

    /// When to call [`Live::run_until`] next; `None` before the first usable frame.
    pub fn next_due_hns(&self) -> Option<i64> {
        let pacer = self.pacer.as_ref()?;
        Some(self.zero() + pacer.next_deadline_hns() + 1)
    }

    /// Whether the pacer may still show slot `id`.
    pub fn holds(&self, id: u32) -> bool {
        let held = |pacer: &Pacer| pacer.held().any(|h| h == id);
        self.pacer.as_ref().is_some_and(held)
    }

    /// Runs the ticks up to `end_hns`, when the capture stopped; returns the trace's last line.
    pub fn finish(&mut self, end_hns: i64) -> String {
        self.quiet_until(end_hns);
        let end = end_hns - self.zero();
        if let Some(mut pacer) = self.pacer.take() {
            while pacer.next_deadline_hns() <= end {
                self.tick(&mut pacer);
            }
            self.pacer = Some(pacer);
        }
        end_line(end)
    }

    /// Tick 0, counted from the trace's zero: the replay's `phase_hns`.
    pub fn phase_hns(&self) -> i64 {
        self.start_hns - self.zero()
    }

    /// Tick 0, in QPC time.
    pub fn start_hns(&self) -> i64 {
        self.start_hns
    }

    /// The pacer's counts and what it showed, as of the last tick.
    pub fn numbers(&self) -> &Numbers {
        &self.numbers
    }

    /// The steps from each delivered frame's `SystemRelativeTime` to the next one's.
    pub fn ts_steps(&self) -> &[i64] {
        &self.ts_steps
    }

    /// The longest time without a usable frame, the start and the end included.
    pub fn longest_quiet_hns(&self) -> i64 {
        self.longest_quiet
    }

    fn zero(&self) -> i64 {
        self.first_ts.unwrap_or(self.start_hns)
    }

    fn line(&mut self, stamp: Stamp, ready_hns: Option<i64>) -> TraceFrame {
        let zero = *self.first_ts.get_or_insert(stamp.ts_hns);
        if let Some(last) = self.last_ts.replace(stamp.ts_hns) {
            self.ts_steps.push(stamp.ts_hns - last);
        }
        TraceFrame {
            ts_hns: stamp.ts_hns - zero,
            arr_hns: stamp.arr_hns - zero,
            ready_hns: ready_hns.map(|ready| ready - zero),
        }
    }

    fn quiet_until(&mut self, now_hns: i64) {
        self.longest_quiet = self.longest_quiet.max(now_hns - self.last_usable);
    }

    /// One tick. The counts are read now: a frame pushed after the last tick isn't in a replay's.
    fn tick(&mut self, pacer: &mut Pacer) {
        if let Some(frame) = pacer.tick().frame {
            self.numbers.shown_hns.push(frame.ts_hns);
        }
        self.numbers.stats = pacer.stats();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::trace::{Replay, TRACE_HEADER, Trace, replay};

    const START: i64 = 5_000_000_000;

    fn stamp(ts_hns: i64, arr_hns: i64) -> Stamp {
        Stamp { ts_hns, arr_hns }
    }

    /// Pseudo-random numbers (SplitMix64).
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: i64) -> i64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) % n as u64) as i64
        }
    }

    /// Runs `rate` live over random frames, waking late as a real timer does, and returns the
    /// trace's text with the live side.
    fn random_run(seed: u64, rate: FrameRate) -> (String, Live) {
        let random = &mut Random(seed);
        let mut live = Live::new(rate, START);
        let mut text = format!("{TRACE_HEADER}\n");
        let mut now = START + random.below(400_000);
        for _ in 0..300 {
            // The next frame comes at `now`; until then the ticks run, each a little late.
            while let Some(due) = live.next_due_hns().filter(|&due| due <= now) {
                live.run_until((due + random.below(30_000)).min(now));
            }
            let ts = now + random.below(120_000) - 100_000;
            let arrived = stamp(ts, now);
            now += random.below(3_000);
            let line = if random.below(10) == 0 {
                live.unused(arrived)
            } else {
                live.ready(arrived, 0, now)
            };
            text.push_str(&format!("{line}\n"));
            now += match random.below(20) {
                0 => 2_000_000,
                1..=4 => 1,
                _ => random.below(300_000),
            };
        }
        text.push_str(&format!("{}\n", live.finish(now)));
        (text, live)
    }

    #[test]
    fn a_replay_of_its_trace_gives_the_live_numbers_exactly() {
        for seed in 0..200 {
            for rate in [FrameRate::Fps30, FrameRate::Fps60, FrameRate::Fps120] {
                let (text, live) = random_run(seed, rate);
                let trace = Trace::parse(&text).unwrap();
                assert_eq!(trace.to_text(), text);
                assert_eq!(
                    replay(&trace, rate, live.phase_hns()),
                    Replay::Whole(live.numbers().clone()),
                    "seed {seed} at {rate:?}"
                );
                assert_eq!(live.ts_steps().len(), trace.frames().len() - 1);
            }
        }
    }

    /// Frames exactly on a tick's time, and ticks woken exactly at it or 100 ns before the next.
    #[test]
    fn a_frame_ready_exactly_at_a_tick_is_shown_by_it() {
        let mut live = Live::new(FrameRate::Fps60, START);
        live.ready(stamp(START, START), 0, START);
        live.run_until(START);
        assert_eq!(
            live.numbers().stats.ticks,
            0,
            "a frame could still be ready now"
        );
        live.run_until(START + 1);
        assert_eq!(live.numbers().stats.fresh, 1);
        // Tick 3 is at exactly 500,000.
        live.ready(stamp(START + 400_000, START + 500_000), 1, START + 500_000);
        assert_eq!(live.numbers().stats.ticks, 3);
        assert_eq!(live.next_due_hns(), Some(START + 500_001));
        assert_eq!(live.finish(START + 500_000), "end 500000");
        assert_eq!(live.numbers().shown_hns, [0, 0, 0, 400_000]);
        assert!(live.holds(1) && !live.holds(0));
    }

    /// CLAUDE.md's freeze rule, at the start, in the middle and at the end; frames that never
    /// reach the pacer don't end a quiet time.
    #[test]
    fn the_longest_time_without_a_usable_frame_counts_the_start_and_the_end() {
        let second = HNS_PER_SECOND;
        let mut live = Live::new(FrameRate::Fps60, START);
        live.unused(stamp(START, START + second));
        assert_eq!(live.next_due_hns(), None);
        let ready = START + 2 * second;
        live.ready(stamp(ready, ready), 0, ready);
        assert_eq!(live.longest_quiet_hns(), 2 * second);
        live.unused(stamp(ready + 1, ready + second));
        live.finish(ready + 4 * second);
        assert_eq!(live.longest_quiet_hns(), 4 * second);
        assert_eq!(live.numbers().stats.repeated(), 240);

        let mut nothing = Live::new(FrameRate::Fps60, START);
        assert_eq!(nothing.finish(START + second), format!("end {second}"));
        assert_eq!(nothing.longest_quiet_hns(), second);
        assert_eq!(nothing.numbers().stats, PacerStats::default());
    }
}
