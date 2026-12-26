// SPDX-License-Identifier: GPL-3.0-or-later
//! `hotkey-probe` (docs/milestones/M1.md, Deliverables; docs/PLAN.md §2.5 and SP5; cookbook
//! §7.2), the program `kairo-hotkey-probe.exe`.
//!
//! - `check` (M1's PC item: "registers the default keys and reports clashes") registers Kairo's
//!   default hotkeys ([`binding::DEFAULTS`]: Alt+F8, Alt+Shift+F8, Alt+F6) with `RegisterHotKey`
//!   and `MOD_NOREPEAT` on a message-only window, reports each one's status ([`binding::Status`]:
//!   registered, in use, reserved, failed), reads AMD's hotkeys from the registry ([`amd`]) and
//!   reports any on a default chord, then exits. AMD's in-game hook catches its own chords
//!   inside a game whatever `RegisterHotKey` says, so its clashes come from its values only.
//! - `watch --seconds N` (SP5) does the same, keeps the hotkeys for N seconds and logs each
//!   press: every `WM_HOTKEY`, with its QPC time read first, and every press of a mouse side
//!   button, from a poll every 8 ms on a high-resolution waitable timer (ignored while a Kairo
//!   window is in front), each with the foreground window's elevation ([`watch::Elevation`]).
//!
//! The output is one JSON object per line on standard output ([`lines`]), which `kairo-devrun`
//! keeps as the job's `.out.log`; [`cli`] has the command line and the exit codes.
//!
//! **House rules** (CLAUDE.md, Never 1–4, and Privacy). The probe never synthesises input, never
//! hooks anything (no hook of any kind, low-level or in-context) and reads no raw input: Windows
//! delivers only the bound chords through `RegisterHotKey`, and `GetAsyncKeyState` is read for the
//! two side buttons only, so nothing it does sees a typed key. The only process handle it opens is
//! `PROCESS_QUERY_LIMITED_INFORMATION` on the foreground window's process, for its token's
//! elevation; it opens AMD's registry keys for reading only. No output line names a window, a
//! process, a file or a person: a window's class name is read only to tell a Kairo window apart
//! and is never kept, and AMD's value names print only when they are plain ([`amd::shown_name`]).

pub mod amd;
pub mod binding;
pub mod cli;
pub mod lines;
#[cfg(windows)]
#[allow(unsafe_code)]
mod platform;
#[cfg(windows)]
pub mod run;
pub mod watch;
