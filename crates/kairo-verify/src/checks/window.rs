// SPDX-License-Identifier: GPL-3.0-or-later
//! `content.window` (docs/research/16-verify-testbed/README.md §6.3): whether a save holds the
//! moment its press asked for. The barcodes name the testbed frames of the clip's first and last
//! pictures, the testbed's log says when each was on screen, and `--pressed-at` when the key was
//! pressed, all on the QPC clock.

use serde_json::json;

use super::Outcome;
use super::source::{Source, seconds};
use crate::profile::{self, Press};

/// The clip's last picture was on screen at the press, and its first one length earlier or up to
/// a GOP before that, since a clip starts on a keyframe (PLAN:179).
pub(crate) fn window(
    press: Option<Press>,
    source: Option<&Source>,
    numbers: &[Option<i64>],
    fps: Option<u32>,
) -> Outcome {
    let (Some(press), Some(source)) = (press, source) else {
        return Outcome::cannot("needs the press and the log (--pressed-at, --testbed-log)");
    };
    let Some(fps) = fps else {
        return Outcome::cannot("no whole frame rate to count by");
    };
    let (rate, refresh) = (f64::from(fps), source.refresh_hz.max(1.0));
    let (frames, vblanks) = profile::WINDOW_SLACK;
    let slack = frames / rate + vblanks / refresh;
    // A testbed faster than its screen draws frames that never show, without a display time.
    let unshown = (f64::from(source.fps) / refresh).ceil() as usize;
    // How long before the press the picture at output frame `end` was on screen, least and most,
    // in seconds. One that doesn't read, or that the log can't time, goes by the nearest that
    // does, within a second.
    let ago = |end: usize, frames: &mut dyn Iterator<Item = usize>| {
        frames.take(fps as usize).find_map(|i| {
            let (from, until) = source.screen_window(numbers[i]?, unshown)?;
            let pressed = seconds(press.at_hns) + (i as f64 - end as f64) / rate;
            Some((pressed - until, pressed - from))
        })
    };
    let frames = 0..numbers.len();
    let first = ago(0, &mut frames.clone());
    let last = ago(numbers.len().saturating_sub(1), &mut frames.rev());
    let (Some(first), Some(last)) = (first, last) else {
        return Outcome::cannot("the testbed's log can't time the clip's first or last second");
    };
    let length = f64::from(press.seconds);
    let earliest = length + f64::from(profile::GOP_SECONDS);
    let mut outcome = Outcome {
        value: json!({"first_s": first.1, "last_s": last.1}),
        limit: json!({"last_s": 0, "first_s": [length, earliest], "slack_ms": 1_000.0 * slack,
                      "shortened": press.shortened,
                      "source": "PLAN:179, README §6.3 (slack proposed)"}),
        detail: format!("the clip runs from {} to {}", when(first.1), when(last.1)),
        ..Outcome::default()
    };
    outcome.require(last.0 <= slack && last.1 >= -slack, || {
        format!("the last picture was on screen {}, not at it", when(last.1))
    });
    let late = first.1 < length - slack && !press.shortened;
    outcome.require(first.0 <= earliest + slack && !late, || {
        let first = when(first.1);
        format!("the first picture was on screen {first}, not {length} to {earliest} s before it")
    });
    outcome
}

/// A time `ago` seconds before the press, for messages.
fn when(ago: f64) -> String {
    let side = if ago < 0.0 { "after" } else { "before" };
    format!("{:.3} s {side} the press", ago.abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::testbed_log::TestbedLog;

    /// QPC time, in 100 ns, when the testbed's frame 0 came on screen.
    const START: i64 = 1_000_000_000_000;

    /// A log of 40 s at `fps` on a 180 Hz screen, frame n shown n/`fps` s after [`START`]. Faster
    /// than the screen, only the newest frame at each vblank has a display time.
    fn source(fps: u32) -> Source {
        let shown = |n: u32| START + i64::from(n) * 10_000_000 / i64::from(fps);
        let mut text = format!(
            "# kairo-testbed 1\nh pattern=1 run=0 mode=borderless pace=timer fps={fps} F={fps} size=320x180 refresh_mhz=180000 hdr=0 sdr_white_nits=- max_nits=- start_hns={START}\n"
        );
        for n in 0..40 * fps {
            let t = shown(n);
            let display = match n % (fps / 180) {
                0 => t.to_string(),
                _ => "-".to_owned(),
            };
            text.push_str(&format!("f {n} {t} {t} {display}\n"));
        }
        Source::new(&TestbedLog::parse(&text).unwrap())
    }

    /// A 60 fps clip whose first picture came on screen `first` ms and whose last `last` ms after
    /// [`START`], judged against a press 35 s in that asked for 30 s.
    fn judge(first: i64, last: i64, change: impl Fn(&mut Press, &mut [Option<i64>])) -> Outcome {
        let number = |ms: i64| ms * 180 / 1_000;
        let count = (last - first) * 60 / 1_000 + 1;
        let mut numbers: Vec<Option<i64>> = (0..count)
            .map(|k| Some(number(first) + (number(last) - number(first)) * k / (count - 1)))
            .collect();
        let mut press = Press {
            at_hns: START + 35 * 10_000_000,
            seconds: 30,
            shortened: false,
        };
        change(&mut press, &mut numbers);
        window(Some(press), Some(&source(180)), &numbers, Some(60))
    }

    #[test]
    fn a_save_ends_at_the_press_and_starts_a_length_before_it() {
        // The slack is 44.4 ms: 2 frames at 60 fps and 2 vblanks at 180 Hz.
        for (first, last, fails) in [
            (5_000, 35_000, 0),
            (4_020, 35_000, 0),
            // Just inside: an end 40 ms early or late, a start 40 ms late or a GOP and 40 ms early.
            (5_000, 34_960, 0),
            (5_000, 35_040, 0),
            (5_040, 35_000, 0),
            (3_960, 35_000, 0),
            // Just outside: 60 ms.
            (5_000, 34_940, 1),
            (5_000, 35_060, 1),
            (5_060, 35_000, 1),
            (3_940, 35_000, 1),
            // The start of the run, and 30 s that ended 5 s before the press.
            (0, 30_000, 2),
            (1_000, 30_000, 2),
        ] {
            let outcome = judge(first, last, |_, _| {});
            assert_eq!(
                outcome.fails.len(),
                fails,
                "{first} to {last} ms: {:?}",
                outcome.fails
            );
        }
    }

    #[test]
    fn a_shortened_save_may_start_later_but_ends_at_the_press() {
        let shortened = |press: &mut Press, _: &mut [Option<i64>]| press.shortened = true;
        assert!(judge(20_000, 35_000, shortened).fails.is_empty());
        assert_eq!(judge(20_000, 35_000, |_, _| {}).fails.len(), 1);
        assert_eq!(judge(20_000, 34_000, shortened).fails.len(), 1);
        assert_eq!(judge(3_000, 35_000, shortened).fails.len(), 1);
    }

    #[test]
    fn an_end_that_does_not_read_goes_by_its_neighbours() {
        // Half a second unreadable at each end hides no wrong moment, and blames no right one.
        let blank = |_: &mut Press, numbers: &mut [Option<i64>]| {
            let count = numbers.len();
            numbers[..30].fill(None);
            numbers[count - 30..].fill(None);
        };
        assert!(judge(5_000, 35_000, blank).fails.is_empty());
        assert_eq!(judge(5_000, 34_900, blank).fails.len(), 1);
        assert_eq!(judge(5_100, 35_000, blank).fails.len(), 1);
        // A whole second can't be placed, nor a clip of another run.
        let gone = |_: &mut Press, numbers: &mut [Option<i64>]| numbers[..60].fill(None);
        assert!(judge(5_000, 35_000, gone).cannot.is_some());
        let other = |_: &mut Press, numbers: &mut [Option<i64>]| numbers.fill(Some(900_000));
        assert!(judge(5_000, 35_000, other).cannot.is_some());
    }

    #[test]
    fn a_testbed_faster_than_its_screen_is_timed_by_what_showed() {
        // 360 fps on 180 Hz: the frame after each one that showed has no display time.
        let source = source(360);
        let press = |ms: i64| Press {
            at_hns: START + ms * 10_000,
            seconds: 30,
            shortened: false,
        };
        let numbers: Vec<Option<i64>> = (0..1_800).map(|k| Some(1_800 + 6 * k)).collect();
        for (pressed, fails) in [(35_000, false), (35_100, true), (34_900, true)] {
            let outcome = window(Some(press(pressed)), Some(&source), &numbers, Some(60));
            assert_eq!(!outcome.fails.is_empty(), fails, "{:?}", outcome.fails);
        }
        let none = window(None, Some(&source), &numbers, Some(60));
        assert!(none.cannot.is_some());
    }
}
