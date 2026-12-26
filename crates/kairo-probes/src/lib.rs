// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-probes`: M1's probes (docs/milestones/M1.md, Deliverables; docs/PLAN.md §2.11's tree).
//! Today it holds `hotkey-probe`, the program `kairo-hotkey-probe.exe` ([`hotkey`]), for SP5
//! (PLAN §4, M2): it registers Kairo's default hotkeys and reports each one's status and any of
//! AMD's hotkeys on the same chords, and in SP5 it logs each press of them and of the mouse side
//! buttons with its QPC time and the foreground window's elevation. `wgc-probe` and `audio-soak`
//! join this crate later.
//!
//! The crate has the testbed's shape: `unsafe` only in the Windows-only `hotkey::platform`
//! module, every block with a `// SAFETY:` comment (CLAUDE.md). Off Windows it builds to its
//! pure parts (the bindings and their names, `RegisterHotKey`'s statuses, AMD's values and the
//! clash rule, the command line, the watch's bookkeeping and the output lines), so the Mac and
//! Linux build, lint and test them.
//!
//! **The exit-rule clock.** `hotkey-probe` is outside it (M1, "The exit-rule clock"): it is
//! neither capture, encode nor audio code.

#![deny(unsafe_code)]

pub mod hotkey;
