// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe --probe`: one JSON report on what this PC can do with Kairo's own code, and
//! ten seconds of the test pattern as a clip. Not built yet: docs/milestones/M3.md, PR 7.

#![cfg(windows)]

use crate::cli::{Setup, exit};

/// Runs `--probe` and gives its exit code.
pub fn run(_setup: &Setup) -> u8 {
    eprintln!("kairo-engine: --probe isn't built yet");
    exit::FAILED
}
