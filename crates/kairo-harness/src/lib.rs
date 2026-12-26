// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-harness`: the Windows orchestrator behind `tools/mac/pc harness`
//! (docs/research/16-verify-testbed/README.md §8). It runs as a hidden `\Kairo\Run` job, so it
//! is a console program that `kairo-devrun` starts without a window.
//!
//! `displays` writes what `kairo-display` finds for `pc harness displays`. `run` is gate 2's
//! capture: it starts the testbed on a monitor, waits until it presents steadily, records it with
//! FFmpeg into AMF, stops it, has `kairo-verify` judge the clip, and writes `harness.json`, all in
//! a new folder in `C:\kairo\logs`. `corpus` is gate 1's PC corpus: `kairo-verify` builds it with
//! AMF on the monitor's adapter and judges it, ffprobe cross-checking the parser, and the harness
//! reads the AMF sessions back and writes `harness.json`, in a folder of its own. `probe` (gate 3)
//! and `sweep` (SP2) have `kairo-wgc-probe` trace the testbed's motion pattern on either monitor,
//! once or at one delivery interval after the other. `compare` is SP1's quick look: what recording
//! costs in a game that the owner has in front. `engine` is M3's gate: it has `kairo-engine`
//! record the testbed, saves clips with `kairo-cli`, and has `kairo-verify` judge them. The
//! command lines, the FFmpeg arguments, the checks of FFmpeg's log and the testbed's ready file
//! and warm-up, the expect file, the read-back tables, the reports and verdicts, the phases'
//! limits and pruning are pure and tested everywhere; the Windows calls are in the `platform`
//! module, the only one allowed `unsafe` (CLAUDE.md), and `run` and the `*_run` modules tie them
//! together. It never opens another process, sends input or touches a game (CLAUDE.md, M1:15).

#![deny(unsafe_code)]

pub mod capture;
pub mod cli;
pub mod compare;
#[cfg(windows)]
pub mod compare_run;
pub mod corpus;
#[cfg(windows)]
pub mod corpus_run;
pub mod engine;
#[cfg(windows)]
pub mod engine_run;
pub mod expect;
pub mod ffmpeg_log;
pub mod outcome;
pub mod phases;
#[cfg(windows)]
#[allow(unsafe_code)]
mod platform;
pub mod probe;
#[cfg(windows)]
pub mod probe_run;
pub mod prune;
pub mod readback;
pub mod ready;
pub mod report;
#[cfg(windows)]
pub mod run;
pub mod sweep;
#[cfg(windows)]
pub mod sweep_run;
pub mod testbed;
#[cfg(windows)]
mod testbed_run;
pub mod warmup;
