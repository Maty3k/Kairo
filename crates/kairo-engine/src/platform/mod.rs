// SPDX-License-Identifier: GPL-3.0-or-later
//! The control side's Windows calls: the hidden window, `RegisterHotKey`, one engine at a time.
//! Not built yet: docs/milestones/M3.md, PR 11.

#![cfg(windows)]
#![allow(unsafe_code)]
