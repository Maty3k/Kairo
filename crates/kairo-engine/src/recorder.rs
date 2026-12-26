// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder: its threads, joined, as one [`crate::pipeline::Pipeline`]. Not built yet:
//! docs/milestones/M3.md, PR 12.

#![cfg(windows)]

use crate::cli::{RecordConfig, exit};

/// Records until it is told to stop, and gives the exit code.
pub fn run(_config: &RecordConfig) -> u8 {
    eprintln!("kairo-engine: recording isn't built yet");
    exit::FAILED
}
