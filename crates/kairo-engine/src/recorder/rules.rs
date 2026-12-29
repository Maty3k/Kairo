// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder's rules, without Windows, threads or a clock, so that they are tested on every
//! system. Every time is QPC time in 100 ns.

#![cfg_attr(not(windows), allow(dead_code))]

use kairo_core::timeline::HNS_PER_SECOND;
use kairo_rpc::{BufferStatus, EngineState};
use serde::{Deserialize, Serialize};

use crate::pipeline::Hold;

/// How long the first picture may take, after the start or a hold. Then the state says `failed`
/// until it comes [proposed]. A minimised window has none.
const FIRST_PICTURE_HNS: i64 = 5 * HNS_PER_SECOND;
/// The pause before a recording that broke off is tried again. It doubles each time [proposed].
const PAUSE_HNS: i64 = HNS_PER_SECOND;
/// The longest of these pauses [proposed].
const LONGEST_PAUSE_HNS: i64 = 30 * HNS_PER_SECOND;
/// A recording that has gone on for so long is good, and what broke before no longer counts.
const GOOD_HNS: i64 = 60 * HNS_PER_SECOND;
/// The buffer's state is told at most this often (`BufferStatus` in the contract).
const BUFFER_EVERY_HNS: i64 = HNS_PER_SECOND / 2;

/// The larger and the smaller side of the picture, at most (docs/PLAN.md §2.2, "Recommended").
const MOST: (u32, u32) = (1_920, 1_080);
/// A window with less than this is minimised, or hasn't got its size yet.
const LEAST: (u32, u32) = (320, 180);

/// The reasons for a hold that there are just now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Held {
    pub locked: bool,
    pub display_off: bool,
}

impl Held {
    pub fn set(&mut self, why: Hold, on: bool) {
        match why {
            Hold::Locked => self.locked = on,
            Hold::DisplayOff => self.display_off = on,
        }
    }

    pub fn any(self) -> bool {
        self.locked || self.display_off
    }
}

/// What broke off a recording whose window or monitor is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Broke {
    /// The capture, or the conversion of its pictures.
    Pictures,
    /// The graphics card is gone or was reset.
    Card,
    /// The picture's encoder.
    Encoder,
}

/// Why nothing more is recorded, for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Over {
    /// The window or the monitor is gone, or something else is recorded now.
    Closed,
    /// It broke off too often.
    GaveUp,
}

/// Where a recording stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No picture is in the buffer yet, since the start, a hold or a new try. For a while the state
    /// stays what it was before.
    Opens {
        since_hns: i64,
        before: EngineState,
    },
    Records,
    /// Pictures come, but can't be converted. It goes on by itself.
    Unusable,
    /// It broke off, and is tried again at this time, or not any more.
    Broken {
        again_hns: Option<i64>,
    },
    Closed,
}

/// The course of one recording, and what the contract calls its state.
#[derive(Debug)]
pub(crate) struct Course {
    held: Held,
    phase: Phase,
    tries: Tries,
    began_hns: Option<i64>,
}

impl Course {
    pub fn new(now_hns: i64) -> Course {
        Course {
            held: Held::default(),
            phase: Phase::Opens {
                since_hns: now_hns,
                before: EngineState::Idle,
            },
            tries: Tries::default(),
            began_hns: None,
        }
    }

    pub fn state(&self, now_hns: i64) -> EngineState {
        match self.phase {
            // A hold makes no difference if there is nothing to record.
            Phase::Closed => EngineState::Idle,
            _ if self.held.any() => EngineState::Paused,
            Phase::Records => EngineState::Recording,
            Phase::Opens { since_hns, before } if now_hns - since_hns < FIRST_PICTURE_HNS => before,
            Phase::Opens { .. } | Phase::Unusable | Phase::Broken { .. } => EngineState::Failed,
        }
    }

    pub fn held(&self) -> Held {
        self.held
    }

    /// When its first picture was in the buffer.
    pub fn began_hns(&self) -> Option<i64> {
        self.began_hns
    }

    pub fn over(&self) -> Option<Over> {
        match self.phase {
            Phase::Closed => Some(Over::Closed),
            Phase::Broken { again_hns: None } => Some(Over::GaveUp),
            _ => None,
        }
    }

    /// Adds a reason for a hold or takes it away. Returns whether it is on hold now, if that has
    /// changed.
    pub fn hold(&mut self, why: Hold, on: bool, now_hns: i64) -> Option<bool> {
        let before = self.held.any();
        self.held.set(why, on);
        let held = self.held.any();
        if held == before {
            return None;
        }
        if !held {
            self.phase = match self.phase {
                Phase::Opens { .. } | Phase::Records | Phase::Unusable => Phase::Opens {
                    since_hns: now_hns,
                    before: EngineState::Paused,
                },
                // Much can have changed since the last try, so the next one doesn't wait.
                Phase::Broken { again_hns: Some(_) } => Phase::Broken {
                    again_hns: Some(now_hns),
                },
                phase => phase,
            };
        }
        Some(held)
    }

    /// Pictures get into the buffer, for the first time or again.
    pub fn records(&mut self, now_hns: i64) {
        // Told before the video heard of the hold. It tells it again after that.
        if self.held.any() || !self.runs() {
            return;
        }
        self.phase = Phase::Records;
        self.began_hns.get_or_insert(now_hns);
        self.tries.records(now_hns);
    }

    /// The pictures that come can't be converted.
    pub fn unusable(&mut self) {
        if !self.held.any() && self.runs() {
            self.phase = Phase::Unusable;
        }
    }

    /// It broke off. Returns when it is tried again.
    pub fn broke(&mut self, what: Broke, now_hns: i64) -> Option<i64> {
        if self.phase == Phase::Closed {
            return None;
        }
        let again_hns = self.tries.after(what, now_hns);
        self.phase = Phase::Broken { again_hns };
        again_hns
    }

    /// Whether to try again now. If so, the try has begun.
    pub fn tries_again(&mut self, now_hns: i64) -> bool {
        let due = matches!(self.phase, Phase::Broken { again_hns: Some(at) } if at <= now_hns);
        let now = due && !self.held.any();
        if now {
            self.phase = Phase::Opens {
                since_hns: now_hns,
                before: EngineState::Failed,
            };
        }
        now
    }

    /// There is nothing more to record.
    pub fn closed(&mut self) {
        self.phase = Phase::Closed;
    }

    /// When the clock alone changes something next, after `now_hns`.
    pub fn next_hns(&self, now_hns: i64) -> Option<i64> {
        let next_hns = match self.phase {
            Phase::Opens { since_hns, .. } => Some(since_hns + FIRST_PICTURE_HNS),
            Phase::Broken { again_hns } => again_hns,
            _ => None,
        };
        next_hns.filter(|at| *at > now_hns && !self.held.any())
    }

    /// Whether there is a video that can tell something.
    fn runs(&self) -> bool {
        !matches!(self.phase, Phase::Broken { .. } | Phase::Closed)
    }
}

/// How often a recording has broken off lately.
#[derive(Debug, Default)]
struct Tries {
    pictures: u32,
    /// The card and the encoder.
    driver: u32,
    /// Since when it has recorded without breaking off.
    since_hns: Option<i64>,
}

impl Tries {
    fn records(&mut self, now_hns: i64) {
        self.since_hns.get_or_insert(now_hns);
    }

    /// When to try again after this.
    ///
    /// The capture gets one try after the other. The card and the encoder get a single one, because
    /// a driver that hangs keeps a thread and its memory each time. **The watchdog (PR 14) is to
    /// decide that better, and this is its place.**
    fn after(&mut self, what: Broke, now_hns: i64) -> Option<i64> {
        let since_hns = self.since_hns.take();
        if since_hns.is_some_and(|since_hns| now_hns - since_hns >= GOOD_HNS) {
            *self = Tries::default();
        }
        match what {
            Broke::Pictures => {
                self.pictures += 1;
                Some(now_hns + pause_hns(self.pictures))
            }
            Broke::Card | Broke::Encoder => {
                self.driver += 1;
                (self.driver == 1).then_some(now_hns + PAUSE_HNS)
            }
        }
    }
}

/// The pause before the next try, after so many that failed in a row.
pub(crate) fn pause_hns(failed: u32) -> i64 {
    let doubled = failed.saturating_sub(1).min(16);
    (PAUSE_HNS << doubled).min(LONGEST_PAUSE_HNS)
}

/// The buffer's state on its way to the clients: only if it has changed, and at most twice a
/// second.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    told: Option<BufferStatus>,
    next_hns: i64,
}

impl Meter {
    /// Whether it is time to look at the buffer again.
    pub fn is_due(&self, now_hns: i64) -> bool {
        now_hns >= self.next_hns
    }

    /// When that is.
    pub fn next_hns(&self) -> i64 {
        self.next_hns
    }

    /// A look at the buffer. Returns what to tell, if anything.
    pub fn look(&mut self, now_hns: i64, buffer: BufferStatus) -> Option<BufferStatus> {
        self.next_hns = now_hns + BUFFER_EVERY_HNS;
        (self.told.replace(buffer) != Some(buffer)).then_some(buffer)
    }
}

/// The size of the recorded picture, for a window or monitor of size `shown` on a monitor of size
/// `monitor`.
///
/// It has the shape of what is shown, is never larger, and has at most 1920x1080 pixels, or
/// 1080x1920 on an upright monitor. Both sides are even, as NV12 needs it. The encoder keeps this
/// size when the window gets another one, and the converter fits the picture into it with black
/// bars. So a window that is minimised or still opening gets its monitor's size, which it may fill
/// later.
pub(crate) fn picture_size(shown: (u32, u32), monitor: (u32, u32)) -> (u32, u32) {
    let sides = |(width, height): (u32, u32)| (width.max(height), width.min(height));
    let (long, short) = sides(shown);
    let (width, height) = if long < LEAST.0 || short < LEAST.1 {
        monitor
    } else {
        shown
    };
    let (long, short) = sides((width, height));
    // The side that is furthest above its limit decides.
    let (most, of) = if u64::from(long) * u64::from(MOST.1) > u64::from(short) * u64::from(MOST.0) {
        (MOST.0, long)
    } else {
        (MOST.1, short)
    };
    let fitted = |side: u32| {
        let side = u64::from(side);
        let (most, of) = (u64::from(most), u64::from(of.max(1)));
        let scaled = if of > most { side * most / of } else { side };
        // At most as large as `side`, so it fits.
        (scaled as u32 & !1).max(2)
    };
    (fitted(width), fitted(height))
}

#[cfg(test)]
mod tests {
    use EngineState::{Failed, Idle, Paused, Recording};

    use super::*;

    const S: i64 = HNS_PER_SECOND;

    /// One whose first picture came after half a second.
    fn recording() -> Course {
        let mut course = Course::new(0);
        course.records(S / 2);
        course
    }

    #[test]
    fn it_records_once_a_picture_is_there_and_has_failed_if_none_comes() {
        let mut course = Course::new(0);
        assert_eq!((course.state(0), course.next_hns(0)), (Idle, Some(5 * S)));
        assert_eq!(course.state(5 * S - 1), Idle);
        assert_eq!((course.state(5 * S), course.began_hns()), (Failed, None));
        // There is nothing to wait for but a picture, however long that takes.
        assert_eq!(course.next_hns(5 * S), None);
        course.records(6 * S);
        assert_eq!(course.state(6 * S), Recording);
        course.records(9 * S);
        assert_eq!(course.began_hns(), Some(6 * S));
        assert_eq!((course.next_hns(9 * S), course.over()), (None, None));
    }

    #[test]
    fn a_hold_lasts_until_both_reasons_are_gone() {
        let mut course = recording();
        assert_eq!(course.hold(Hold::Locked, true, S), Some(true));
        assert_eq!(course.hold(Hold::DisplayOff, true, 2 * S), None);
        assert_eq!(course.hold(Hold::Locked, false, 3 * S), None);
        assert_eq!(
            (course.state(3 * S), course.next_hns(3 * S)),
            (Paused, None)
        );
        assert_eq!(course.hold(Hold::DisplayOff, false, 4 * S), Some(false));
        // On hold until there is a picture again.
        assert_eq!(course.state(4 * S), Paused);
        assert_eq!(course.state(9 * S), Failed);
        course.records(10 * S);
        assert_eq!(course.state(10 * S), Recording);
        // The same again changes nothing.
        assert_eq!(course.hold(Hold::Locked, false, 11 * S), None);
        assert_eq!(course.state(11 * S), Recording);
    }

    #[test]
    fn a_hold_can_come_before_there_is_a_picture_or_with_the_news_of_one() {
        let mut course = Course::new(0);
        assert_eq!(course.hold(Hold::Locked, true, 1), Some(true));
        // Told by the video before it heard of the hold.
        course.records(2);
        course.unusable();
        assert_eq!((course.state(60 * S), course.began_hns()), (Paused, None));
        course.hold(Hold::Locked, false, 60 * S);
        assert_eq!(course.state(60 * S), Paused);
        course.records(61 * S);
        assert_eq!(course.state(61 * S), Recording);
    }

    #[test]
    fn pictures_that_cannot_be_used_are_a_failure_that_passes() {
        let mut course = recording();
        course.unusable();
        assert_eq!((course.state(S), course.next_hns(S)), (Failed, None));
        course.records(2 * S);
        assert_eq!(course.state(2 * S), Recording);
    }

    #[test]
    fn a_capture_that_ends_is_tried_again_with_longer_and_longer_pauses() {
        let mut course = recording();
        let (mut now, mut pauses) = (S, Vec::new());
        for _ in 0..8 {
            let again = course.broke(Broke::Pictures, now).unwrap();
            assert_eq!(course.state(now), Failed);
            assert!(!course.tries_again(again - 1));
            assert_eq!(course.next_hns(now), Some(again));
            assert!(course.tries_again(again));
            // Failed until a picture comes, and one try at a time.
            assert_eq!(course.state(again), Failed);
            assert!(!course.tries_again(again));
            pauses.push((again - now) / S);
            now = again;
        }
        assert_eq!(pauses, [1, 2, 4, 8, 16, 30, 30, 30]);
        // Less than a good minute, and the next pause is the longest again.
        course.records(now);
        assert_eq!(course.state(now), Recording);
        now += 59 * S;
        assert_eq!(course.broke(Broke::Pictures, now), Some(now + 30 * S));
        now += 30 * S;
        assert!(course.tries_again(now));
        course.records(now);
        now += 60 * S;
        assert_eq!(course.broke(Broke::Pictures, now), Some(now + S));
    }

    #[test]
    fn the_card_and_the_encoder_get_one_new_try() {
        let mut course = recording();
        assert_eq!(course.broke(Broke::Encoder, S), Some(2 * S));
        assert!(course.tries_again(2 * S));
        course.records(3 * S);
        assert_eq!(course.broke(Broke::Card, 62 * S), None);
        assert_eq!(course.over(), Some(Over::GaveUp));
        assert_eq!((course.state(900 * S), course.next_hns(S)), (Failed, None));
        // Not even a hold helps, and what an old video still says makes no difference.
        course.hold(Hold::Locked, true, 900 * S);
        assert_eq!(course.state(900 * S), Paused);
        course.hold(Hold::Locked, false, 901 * S);
        course.records(901 * S);
        assert!(!course.tries_again(902 * S));
        assert_eq!(course.state(902 * S), Failed);

        // After a good minute there is one more.
        let mut course = recording();
        course.broke(Broke::Encoder, S);
        assert!(course.tries_again(2 * S));
        course.records(3 * S);
        assert_eq!(course.broke(Broke::Encoder, 63 * S), Some(64 * S));
    }

    #[test]
    fn nothing_is_tried_during_a_hold_and_at_once_after_it() {
        let mut course = recording();
        course.broke(Broke::Pictures, S);
        course.hold(Hold::DisplayOff, true, S);
        assert!(!course.tries_again(100 * S));
        assert_eq!((course.state(100 * S), course.next_hns(S)), (Paused, None));
        course.hold(Hold::DisplayOff, false, 100 * S);
        assert!(course.tries_again(100 * S));
        // One that breaks off during a hold, too.
        course.hold(Hold::Locked, true, 101 * S);
        course.broke(Broke::Pictures, 101 * S);
        assert_eq!(course.state(101 * S), Paused);
        course.hold(Hold::Locked, false, 102 * S);
        assert!(course.tries_again(102 * S));
    }

    #[test]
    fn once_its_window_has_closed_nothing_changes_any_more() {
        let mut course = recording();
        course.closed();
        assert_eq!(course.over(), Some(Over::Closed));
        course.records(S);
        course.unusable();
        assert_eq!(course.broke(Broke::Card, S), None);
        course.hold(Hold::Locked, true, S);
        assert_eq!(course.state(S), Idle);
        course.hold(Hold::Locked, false, 2 * S);
        assert_eq!((course.state(60 * S), course.next_hns(S)), (Idle, None));
        assert!(!course.tries_again(60 * S));
        assert_eq!(course.began_hns(), Some(S / 2));
    }

    #[test]
    fn the_buffer_is_told_twice_a_second_at_most_and_only_if_it_changed() {
        let buffer = |buffered_ms| BufferStatus {
            buffered_ms,
            capacity_ms: 30_000,
            bytes: 1,
        };
        let mut meter = Meter::default();
        // Looked at every tenth of a second, while it fills for three seconds and then doesn't.
        let looks = (0..60).map(|n| (n * S / 10, buffer((n.min(30) * 100) as u32)));
        let told = looks.filter_map(|(now, buffer)| {
            let told = meter.is_due(now).then(|| meter.look(now, buffer))?;
            told.map(|_| now * 10 / S)
        });
        assert_eq!(told.collect::<Vec<i64>>(), [0, 5, 10, 15, 20, 25, 30]);
        assert_eq!(meter.next_hns(), 6 * S);
    }

    #[test]
    fn the_picture_has_the_shape_of_what_is_shown_and_1080p_at_most() {
        const MONITOR: (u32, u32) = (2_560, 1_440);
        let size = |width, height| picture_size((width, height), MONITOR);
        assert_eq!(size(1_920, 1_080), (1_920, 1_080));
        assert_eq!(size(2_560, 1_440), (1_920, 1_080));
        assert_eq!(size(3_840, 2_160), (1_920, 1_080));
        assert_eq!(size(1_024, 768), (1_024, 768));
        assert_eq!(size(1_920, 1_200), (1_728, 1_080));
        assert_eq!(size(3_440, 1_440), (1_920, 802));
        assert_eq!(size(1_440, 2_560), (1_080, 1_920));
        // Even, and never larger than what is shown.
        assert_eq!(size(1_367, 769), (1_366, 768));
        assert_eq!(size(1_920, 1_081), (1_918, 1_080));
        // Minimised, or not open yet.
        for small in [(1, 1), (160, 28), (1_000, 40)] {
            assert_eq!(picture_size(small, MONITOR), (1_920, 1_080));
        }
        assert_eq!(picture_size((0, 0), (0, 0)), (2, 2));
        for width in (320..5_200).step_by(7) {
            for height in (180..3_000).step_by(11) {
                let (w, h) = size(width, height);
                assert!(w % 2 == 0 && h % 2 == 0 && w <= width && h <= height);
                assert!(w.max(h) <= MOST.0 && w.min(h) <= MOST.1);
                // The same shape, to two pixels.
                let (w, h) = (i64::from(w), i64::from(h));
                let (width, height) = (i64::from(width), i64::from(height));
                assert!((w * height - h * width).abs() <= 2 * width.max(height));
            }
        }
    }
}
