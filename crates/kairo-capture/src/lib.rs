// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-capture`: Kairo's own Windows.Graphics.Capture module, which the engine will record
//! with, and `kairo-wgc-probe.exe`, the program that measures it (docs/milestones/M1.md;
//! docs/research/08-capture-rust.md §3–5; docs/research/15-implementation-cookbook.md §2).
//!
//! - `gpu` (Windows): the D3D11 device on the adapter that drives the monitor, by LUID, or the
//!   software one if it is asked for by name.
//! - `capture` (Windows): a capture session on a monitor or a window. WGC's callback only stamps
//!   a frame and puts it in the [`mailbox`]; the thread that owns the session copies it into a
//!   texture of its own ([`slots`]) and gives it back at once. It says why it ended: the target
//!   closed, the device lost, or what failed.
//! - [`interval`]: how often WGC may deliver.
//! - [`live`]: kairo-core's pacer on live frames, with the trace that replays to the same
//!   numbers, and the freeze rule.
//! - [`cli`], [`report`] and `probe` (Windows): the program. `trace` writes the times of every
//!   frame and prints a summary; `caps` prints what the PC can do.
//!
//! `unsafe` only in the Windows-only `gpu` and `capture` modules, every block with a
//! `// SAFETY:` comment (CLAUDE.md). Off Windows the crate builds to its pure parts, so the
//! workspace builds, lints and tests on the Mac and Linux. Nothing here opens another process,
//! hooks anything or sends input: a window is only named to Windows, which delivers its picture
//! (CLAUDE.md house rules 1–4). No window title, device path or file path is ever printed in a
//! message.
//!
//! **The exit-rule clock.** This is capture code: days on it count, from its first commit
//! (docs/milestones/M1.md, "The exit-rule clock"; docs/spikes/engine-log.md).

#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(unsafe_code)]
pub mod capture;
pub mod cli;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod gpu;
pub mod interval;
pub mod live;
pub mod mailbox;
#[cfg(windows)]
pub mod probe;
pub mod report;
pub mod slots;
