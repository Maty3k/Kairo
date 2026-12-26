// SPDX-License-Identifier: GPL-3.0-or-later
//! How often WGC may deliver a frame, `MinUpdateInterval` (docs/research/08-capture-rust.md §5;
//! docs/research/15-implementation-cookbook.md §2.1). It is a ceiling, not a rate: a frame still
//! comes only when the screen changes.

use kairo_core::timeline::{FrameRate, HNS_PER_SECOND};

/// What `MinUpdateInterval` is set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interval {
    /// [`rule_hns`]'s value for the monitor.
    Rule,
    /// This many 100 ns.
    Hns(i64),
    /// Windows' own default: the property is left alone.
    OsDefault,
}

/// The rule: (k − ½) refresh periods, with k = max(1, ⌊refresh ÷ (1.2 × fps)⌋). WGC then delivers
/// every k-th refresh, at least 1.2 times the output rate, and half a period of slack keeps
/// jitter from adding one. 360 Hz gives 12.5 ms at 60 fps, and 180 and 60 Hz give 8.33 ms.
///
/// `refresh_mhz` is `None` when the monitor's rate is unknown: half an output frame then. A slow
/// screen, or a virtual one that says 1 Hz, gets at most the longest interval that still leaves
/// 1.2 times the output rate.
pub fn rule_hns(refresh_mhz: Option<u64>, rate: FrameRate) -> i64 {
    let fps = rate.hz();
    let Some(refresh) = refresh_mhz.and_then(|mhz| i64::try_from(mhz).ok()) else {
        return HNS_PER_SECOND / (2 * fps);
    };
    let refresh = refresh.max(1);
    let k = (refresh / (1_200 * fps)).max(1);
    let hns = (i128::from(2 * k - 1) * i128::from(HNS_PER_SECOND) * 500) / i128::from(refresh);
    let longest = 10 * HNS_PER_SECOND / (12 * fps);
    i64::try_from(hns).map_or(longest, |hns| hns.min(longest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use FrameRate::{Fps30, Fps60, Fps120};

    #[test]
    fn the_rule_gives_the_cookbooks_intervals() {
        for (mhz, rate, hns) in [
            (360_000, Fps60, 125_000),
            (240_000, Fps60, 104_166),
            (180_000, Fps60, 83_333),
            (165_000, Fps60, 90_909),
            (144_000, Fps60, 104_166),
            (120_000, Fps60, 41_666),
            (60_000, Fps60, 83_333),
            (59_940, Fps60, 83_416),
            (360_000, Fps120, 41_666),
            (360_000, Fps30, 263_888),
        ] {
            assert_eq!(rule_hns(Some(mhz), rate), hns, "{mhz} mHz at {rate:?}");
        }
    }

    /// Research 08 §5: exactly one output frame undershoots the rate, and 0 lets a fast game
    /// flood the callback.
    #[test]
    fn it_is_never_zero_and_always_leaves_more_than_the_output_rate() {
        for rate in [Fps30, Fps60, Fps120] {
            let frame = HNS_PER_SECOND / rate.hz();
            let unknown = rule_hns(None, rate);
            assert!((frame / 2 - 1..=frame / 2).contains(&unknown));
            for mhz in (1..=1_000_000).step_by(997).chain([1, 1_000, 64_000]) {
                let hns = rule_hns(Some(mhz), rate);
                assert!(hns > 0 && 12 * hns <= 10 * frame + 12, "{mhz}: {hns}");
            }
        }
    }
}
