// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound's encoder: 1,024 frames at a time, as AAC at 48 kHz.
//! Not built yet: docs/milestones/M3.md, PR 5.

#![cfg(windows)]
#![allow(unsafe_code)]
