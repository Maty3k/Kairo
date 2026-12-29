# Engine day log

The exit rule's public log ([M1, "The exit-rule clock"](../milestones/M1.md#the-exit-rule-clock); decisions 26, 37 and 39). Claude keeps it and adds a row for every engine day. It holds aggregates only. When the PC was free comes from the owner's activity, so here it is only a yes or a no; the hours and any raw output stay in `.dogfood/`.

- **First `wgc-probe` commit:** 2026-12-26, just after midnight. The clock starts here (a squash merge hides the commit's own date).
- **M3's start:** not yet: it waits for three measurements on the PC and the owner's "go" (decision 42). Its code is being written since 2026-12-26, and those days are logged here like the others.
- **Counted days:** 0 of 7.

## Days

| Date | Day | Engine work | PC available for 2 hours | Code | Counted so far | Loop signals |
|---|---|---|---|---|---|---|
| 2026-12-25 | Before the first commit, and excluded in any case: the PC was unavailable | About 1 hour | No | `kairo-capture` and `kairo-wgc-probe`, tested on GitHub's Windows runner | 0 | None |
| 2026-12-26 | Excluded: the PC was unavailable | About 7 hours, most of them by several helpers side by side | No | After midnight `kairo-capture` was merged (#53). From noon on, M3's parts were written and tested on GitHub's Windows machine: the crates and what they ask of each other (#67), what to record (#70), a made-up game for the tests (#71), the sound's encoder and the MP4 file (#72), the picture's encoder (#73) and a stand-in for AMD's driver to test it with (#86), the picture's conversion (#74) with HDR (#80), the pipe and `kairo-cli` (#75), the game's sound and the microphone (#76), the keys, the lock and the log (#77), the sound loop (#82), the video loop (#84), a clip from all of these that passes M3's gate (#83), the replay buffer and the saver (#88), and `kairo-engine --probe` (#85) | 0 | None |
| 2026-12-27 | Excluded: the PC was unavailable | About 2 hours, after midnight | No | The recorder, put together from its parts, got its last fixes and tests (#93) | 0 | None |
| 2026-12-29 | Neither: less than 4 hours of engine work | About 1 hour | Yes, from 03:21 on, after a new Windows and the full setup | #93 was tested once more with the real program, and merged. Then the recorder ran on the PC for the first time: three clips of the owner's, one of them from an hour in a game, all good in their words | 0 | None |

A loop signal is the same compile, borrow or COM error class unresolved after 3 attempts, or an `unsafe` crash unresolved after 1 day.

## Day 1: how Claude reads the edge cases

These are readings of the rule, for the owner's veto. Without one, they hold.

1. **The code that counts.** In M1: `kairo-capture` with `kairo-wgc-probe`, `audio-soak`, and the media maths in `kairo-core` (pacer, ring, cut planning, aligner, mixer, limiter), since the plan puts them in the capture and audio pipelines. Not the testbed, `kairo-verify`, loadgen, the bench, `hotkey-probe`, `pc harness`, the AMD diff script or the mock engine.
2. **Shared crates.** `kairo-window` and `kairo-display` are instrument code. A change made in them for `kairo-capture` counts as capture code from today on (research 17 §3.12, research 16 §10).
3. **A counted day.** At least 4 hours of that work on a day when the PC was available for at least 2 hours. Claude measures the PC's hours with its own `pc status` checks, so hours nobody checked don't count as available.
4. **An excluded day.** Either the PC was unavailable, or the blocker reproduces with the FFmpeg CLI or a C++ sample; logged the same day with the reason. Work still goes on, on the Mac and on GitHub's Windows runner; it just doesn't use up a day.
5. **Neither.** A day with less than 4 hours of engine work, with the PC available, is logged and not counted.
6. **The day 3 to 5 steps apply before M3 too**, since the rule doesn't tie them to a milestone: a one-line summary to the owner every day from counted day 3; on day 4 without an end-to-end hard path, a draft of the C# plan; on day 5, a note listing every exclusion.
7. **M2's days count only** with 4 hours of Rust capture, encode or audio work. Running a spike and writing it up isn't that.
