// SPDX-License-Identifier: GPL-3.0-or-later
//! Drops, duplicates and judder from the barcodes (docs/research/16-verify-testbed/README.md
//! §2 items 11–12, §6.3): steps in testbed frames between each readable output frame and the next,
//! classified by `kairo_core::cadence::steps`, against an ideal every-vblank delivery replayed
//! through `kairo_core`'s pacer at the same rates, so a panel isn't blamed for its refresh rate.

use kairo_core::cadence;
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND};
use kairo_core::trace::{self, Replay, Trace, TraceFrame};

/// One step worth listing: the output frames on each side and the frame numbers they show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    /// The output frame it starts from; any between it and `frame` are unreadable.
    pub before: usize,
    /// The output frame the step ends on.
    pub frame: usize,
    /// The testbed frame before.
    pub from: i64,
    /// The testbed frame after.
    pub to: i64,
    /// Its ticks less one for each output frame it takes: pictures skipped above 0, shown again
    /// below 0.
    pub over: i128,
}

/// What the steps show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Counts {
    /// Steps measured, one for each output frame.
    pub steps: usize,
    /// Output frames that show a picture again.
    pub repeats: usize,
    /// Pictures skipped, each a tick.
    pub skipped: u64,
    /// Steps back in time.
    pub backwards: usize,
    /// Judder steps (README §2 item 12).
    pub judder: usize,
    /// The longest run of frames showing one picture.
    pub longest_hold: usize,
    /// The largest step, in ticks.
    pub max_step_ticks: i128,
    /// The repeats, skips and backward steps, in order.
    pub events: Vec<Event>,
    /// The judder steps, in order.
    pub judder_events: Vec<Event>,
    /// Steps left out because they touch a frame the testbed itself missed (README §6.3: with a
    /// log, events at testbed misses count as source), in order.
    pub source_events: Vec<Event>,
}

impl Counts {
    /// `(repeats + skipped) / steps` (core/cadence.rs: one stall counts in both).
    pub fn drop_dup_share(&self) -> f64 {
        share(self.repeats as f64 + self.skipped as f64, self.steps)
    }

    /// Judder steps over steps.
    pub fn judder_share(&self) -> f64 {
        share(self.judder as f64, self.steps)
    }
}

fn share(count: f64, steps: usize) -> f64 {
    if steps == 0 {
        0.0
    } else {
        count / steps as f64
    }
}

/// The steps of `numbers` (each output frame's testbed frame, `None` if unreadable) from each
/// readable frame to the next, at `source_fps` testbed frames per second and `fps` output frames
/// per second.
///
/// Unreadable frames hide nothing: a step over n output frames should be n ticks, and what it is
/// more or less counts as pictures skipped or shown again. Where in it they were is unknown, so
/// the longest hold and the largest step take the worst case.
pub fn count(numbers: &[Option<i64>], source_fps: u32, fps: u32) -> Option<Counts> {
    count_excluding(numbers, source_fps, fps, |_| false)
}

/// [`count`], leaving out (into [`Counts::source_events`]) each repeat, skip, backward or judder
/// step, in order, for which `source` holds: an event the testbed's own miss explains. A step on
/// cadence needs no excuse and always counts.
pub fn count_excluding(
    numbers: &[Option<i64>],
    source_fps: u32,
    fps: u32,
    mut source: impl FnMut(&Event) -> bool,
) -> Option<Counts> {
    let mut counts = Counts {
        longest_hold: 1,
        ..Counts::default()
    };
    let mut hold = 1;
    let mut last = None;
    let readable = numbers.iter().enumerate();
    for (frame, to) in readable.filter_map(|(i, n)| Some((i, (*n)?))) {
        let Some((before, from)) = last.replace((frame, to)) else {
            continue;
        };
        let pair = [from, to];
        let step = cadence::steps(&pair, i64::from(source_fps), fps)
            .ok()?
            .next()?;
        let frames = frame - before;
        let mut over = step.ticks - frames as i128;
        if frames == 1 && step.delta > 0 {
            // A new picture, however early, isn't a repeat.
            over = over.max(0);
        }
        let event = Event {
            before,
            frame,
            from,
            to,
            over,
        };
        let judder = frames == 1 && step.is_judder();
        if (step.delta < 0 || over != 0 || judder) && source(&event) {
            counts.source_events.push(event);
            hold = 1;
            continue;
        }
        counts.steps += frames;
        let mut again = 0;
        if step.delta < 0 {
            counts.backwards += 1;
        } else if over < 0 {
            again = usize::try_from(-over).unwrap_or(frames);
        } else {
            let skipped = u64::try_from(over).unwrap_or(u64::MAX);
            counts.skipped = counts.skipped.saturating_add(skipped);
        }
        counts.repeats += again;
        counts.longest_hold = counts.longest_hold.max(hold + again);
        hold = if step.delta == 0 { hold } else { 1 } + again;
        counts.max_step_ticks = counts.max_step_ticks.max(over + 1);
        if step.delta < 0 || over != 0 {
            counts.events.push(event);
        } else if judder {
            counts.judder += 1;
            counts.judder_events.push(event);
        }
    }
    Some(counts)
}

/// The output rates `kairo_core`'s pacer runs at.
pub fn pacer_rate(fps: u32) -> Option<FrameRate> {
    match fps {
        30 => Some(FrameRate::Fps30),
        60 => Some(FrameRate::Fps60),
        120 => Some(FrameRate::Fps120),
        _ => None,
    }
}

/// How many phases of the pacer's ticks against the vblanks the ideal tries, worst case kept
/// (README §2 item 12).
pub const IDEAL_PHASES: i64 = 7;

/// How long the ideal delivery runs.
const IDEAL_SECONDS: f64 = 10.0;

/// Which testbed frame a display shows at each vblank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    /// Each frame for this many vblanks (vsync pacing): frame `⌊v / k⌋` at vblank `v`.
    Every(u32),
    /// The newest frame of a testbed drawing this many a second on its own clock (timer
    /// pacing): frame `⌊v × fps / refresh⌋` at vblank `v`, frames passed over above the refresh.
    Newest(u32),
}

impl Shows {
    /// The frame shown at vblank `v` of a display at `refresh_hz`.
    fn frame_at(self, v: i64, refresh_hz: f64) -> i64 {
        match self {
            Shows::Every(k) => v / i64::from(k),
            Shows::Newest(fps) => (v as f64 * f64::from(fps) / refresh_hz + 1e-9).floor() as i64,
        }
    }
}

/// The ideal: a display at `refresh_hz` showing testbed frames as `shows` says, delivered on
/// every vblank and paced at `rate`. Returns the worst drop-and-duplicate share and the worst
/// judder share over [`IDEAL_PHASES`] phases, ticks falling 1/14 to 13/14 of a vblank after one.
pub fn ideal(
    refresh_hz: f64,
    shows: Shows,
    source_fps: u32,
    rate: FrameRate,
) -> Option<(f64, f64)> {
    let valid = match shows {
        Shows::Every(k) => k > 0,
        Shows::Newest(fps) => fps > 0,
    };
    if !(refresh_hz.is_finite() && refresh_hz >= 1.0) || !valid {
        return None;
    }
    let vblank = HNS_PER_SECOND as f64 / refresh_hz;
    let frames: Vec<TraceFrame> = (0..(refresh_hz * IDEAL_SECONDS) as i64)
        .map(|v| {
            let ts = (v as f64 * vblank).round() as i64;
            TraceFrame {
                ts_hns: ts,
                arr_hns: ts,
                ready_hns: Some(ts),
            }
        })
        .collect();
    let end_hns = frames.last()?.ts_hns;
    let trace = Trace::from_frames(frames, Some(end_hns)).ok()?;
    let mut worst = (0.0_f64, 0.0_f64);
    for j in 0..IDEAL_PHASES {
        let phase = ((2 * j + 1) as f64 * vblank / 14.0).round() as i64;
        let Replay::Whole(replay) = trace::replay(&trace, rate, phase) else {
            return None;
        };
        let numbers: Vec<Option<i64>> = replay
            .shown_hns
            .iter()
            .map(|&ts| Some(shows.frame_at((ts as f64 / vblank).round() as i64, refresh_hz)))
            .collect();
        let counts = count(&numbers, source_fps, rate.hz() as u32)?;
        worst.0 = worst.0.max(counts.drop_dup_share());
        worst.1 = worst.1.max(counts.judder_share());
    }
    Some(worst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(values: &[i64]) -> Vec<Option<i64>> {
        values.iter().map(|&v| Some(v)).collect()
    }

    #[test]
    fn only_events_at_source_misses_are_set_aside() {
        // 180 fps content at 60 fps: a repeat of 9 and the skip after it, around a miss at 10.
        let n = numbers(&[0, 3, 6, 9, 9, 15, 18, 21]);
        let blind = count(&n, 180, 60).unwrap();
        assert_eq!((blind.repeats, blind.skipped), (1, 1));
        let counts = count_excluding(&n, 180, 60, |e| {
            let (low, high) = (e.from.min(e.to), e.from.max(e.to));
            (low + 1..=high + 1).contains(&10)
        })
        .unwrap();
        assert_eq!((counts.repeats, counts.skipped, counts.steps), (0, 0, 5));
        let set_aside: Vec<(i64, i64)> = counts
            .source_events
            .iter()
            .map(|e| (e.from, e.to))
            .collect();
        // 6 → 9 lands just before the miss but is on cadence: it counts.
        assert_eq!(set_aside, [(9, 9), (9, 15)]);
    }

    #[test]
    fn counts_repeats_skips_backward_steps_and_judder() {
        // 180 fps content at 60 fps: one tick is 3 testbed frames.
        let good = count(&numbers(&[0, 3, 6, 9, 12]), 180, 60).unwrap();
        assert_eq!(
            (good.steps, good.repeats, good.skipped, good.judder),
            (4, 0, 0, 0)
        );
        let bad = count(&numbers(&[0, 3, 3, 9, 6, 8, 11]), 180, 60).unwrap();
        assert_eq!(bad.steps, 6);
        assert_eq!(bad.repeats, 1);
        assert_eq!(bad.skipped, 1);
        assert_eq!(bad.backwards, 1);
        // 6 → 8 is 2/3 of a tick: rounds to one but is more than a quarter off.
        assert_eq!(bad.judder, 1);
        let listed = |events: &[Event]| -> Vec<(usize, usize, i64, i64, i128)> {
            let fields = |e: &Event| (e.before, e.frame, e.from, e.to, e.over);
            events.iter().map(fields).collect()
        };
        assert_eq!(listed(&bad.judder_events), [(4, 5, 6, 8, 0)]);
        assert_eq!(
            listed(&bad.events),
            [(1, 2, 3, 3, -1), (2, 3, 3, 9, 1), (3, 4, 9, 6, -2)]
        );
        assert_eq!(bad.longest_hold, 2);
        assert_eq!(bad.max_step_ticks, 2);
        assert!((bad.drop_dup_share() - 2.0 / 6.0).abs() < 1e-12);
    }

    #[test]
    fn unreadable_frames_hide_nothing() {
        // Steps, repeats, skips, backward steps, longest hold and largest step at 180 fps on 60.
        let counts = |shown: &[i64]| {
            let numbers: Vec<Option<i64>> = shown.iter().map(|&n| (n >= 0).then_some(n)).collect();
            let c = count(&numbers, 180, 60).unwrap();
            let (hold, step) = (c.longest_hold, c.max_step_ticks);
            (c.steps, c.repeats, c.skipped, c.backwards, hold, step)
        };
        // The content moved on as far as the output did, a testbed frame of beat either way.
        for after in [8, 9, 10] {
            assert_eq!(counts(&[-1, 0, 3, -1, after, -1]), (3, 0, 0, 0, 1, 1));
        }
        assert_eq!(counts(&[0, 3, -1, -1, -1, 15, 18]), (6, 0, 0, 0, 1, 1));
        // Three seconds lost behind one frame; one picture lost behind another.
        assert_eq!(counts(&[0, 3, -1, 549]), (3, 0, 180, 0, 1, 181));
        assert_eq!(counts(&[0, 3, -1, 12]), (3, 0, 1, 0, 1, 2));
        // A picture held through them, one that may have been held before or after them, and a
        // step back.
        assert_eq!(counts(&[0, 3, -1, -1, 3]), (4, 3, 0, 0, 4, 1));
        assert_eq!(counts(&[0, 3, 3, -1, 6, 9]), (5, 2, 0, 0, 3, 1));
        assert_eq!(counts(&[6, 9, -1, 3]), (3, 0, 0, 1, 1, 1));
        assert_eq!(count(&[None, None], 180, 60).unwrap().steps, 0);
        assert!(count(&numbers(&[0, 3]), 0, 60).is_none());
    }

    #[test]
    fn the_ideal_matches_the_design_table() {
        // README §2 item 12 (judder_rule.py): every-vblank delivery paced at 60 fps.
        let rate = FrameRate::Fps60;
        let at = |hz: f64| ideal(hz, Shows::Every(1), hz as u32, rate).unwrap();
        let close = |a: f64, b: f64| (a - b).abs() < 0.005;
        assert_eq!(at(180.0), (0.0, 0.0));
        assert_eq!(at(120.0), (0.0, 0.0));
        let (drops, judder) = at(144.0);
        assert!(close(judder, 0.0) && close(drops, 0.0), "{drops} {judder}");
        assert!(close(at(175.0).1, 1.0 / 12.0), "{:?}", at(175.0));
        assert!(close(at(170.0).1, 1.0 / 6.0), "{:?}", at(170.0));
        assert!(close(at(165.0).1, 0.25), "{:?}", at(165.0));
        assert!(close(at(75.0).0, 0.251), "{:?}", at(75.0));
        assert!(close(at(50.0).0, 1.0 / 6.0), "{:?}", at(50.0));
        // A 90 fps testbed on a 180 Hz panel (each frame shows for two vblanks) judders at
        // 60 fps however well it is delivered, so the ideal carries it and the clip isn't blamed.
        assert_eq!(
            ideal(180.0, Shows::Every(2), 90, rate).map(|i| i.1),
            Some(1.0)
        );
        assert!(ideal(f64::NAN, Shows::Every(1), 180, rate).is_none());
        assert!(ideal(180.0, Shows::Every(0), 180, rate).is_none());
        assert_eq!(pacer_rate(25), None);
    }

    #[test]
    fn a_timer_testbed_shows_its_newest_frame_each_vblank() {
        // 360 fps on 180 Hz: every other frame shows, so a 30 or 60 fps capture steps evenly
        // and a 120 fps one, a vblank and a half a frame, judders on every step (counting it as
        // 360 a second, every step would be half a tick).
        for rate in [FrameRate::Fps30, FrameRate::Fps60] {
            assert_eq!(
                ideal(180.0, Shows::Newest(360), 360, rate),
                Some((0.0, 0.0))
            );
        }
        let (_, judder) = ideal(180.0, Shows::Newest(360), 360, FrameRate::Fps120).unwrap();
        assert_eq!(judder, 1.0);
        let (drops, judder) = ideal(180.0, Shows::Newest(120), 120, FrameRate::Fps60).unwrap();
        assert!(drops == 0.0 && judder == 0.0, "{drops} {judder}");
        assert_eq!(Shows::Newest(120).frame_at(3, 180.0), 2);
        assert_eq!(Shows::Newest(360).frame_at(180, 179.96), 360);
    }
}
