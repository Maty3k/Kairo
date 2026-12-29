// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine`: Kairo's recorder (docs/milestones/M3.md). It captures a window or a monitor,
//! keeps the last minutes of picture, game sound and microphone in memory, and saves a clip when a
//! key is pressed or `kairo-cli` asks for one.
//!
//! - [`cli`]: `kairo-engine.exe`'s command line.
//! - [`pipeline`]: the recorder as the control side sees it.
//! - `parts` (Windows): what the recorder's parts give each other.
//! - Control (PR 11): `shell`, `service`, `log` and `platform`.
//! - The recorder: `video` and `encoder` (PR 8), `sound` (PR 9), `store` and `save` (PR 10),
//!   `recorder` and `target` (PR 12), `watchdog` (PR 14).
//! - `probe` (PR 7): `--probe`, which says what this PC can do.
//!
//! Each module says at its top whether it is for Windows only, so that work on several of them side
//! by side never meets in this file. `unsafe` only in `platform`, with a `// SAFETY:` comment on
//! every block (CLAUDE.md). Off Windows the crate builds to its pure parts.
//!
//! Nothing here opens a game's process, hooks anything or makes input, and nothing logs a window's
//! title or a path (CLAUDE.md, rules 1 to 4 and privacy).

#![deny(unsafe_code)]

pub mod cli;
pub mod encoder;
pub mod key;
pub mod log;
pub mod parts;
pub mod pipeline;
pub mod platform;
pub mod probe;
pub mod recorder;
pub mod save;
pub mod service;
pub mod shell;
pub mod sound;
pub mod store;
pub mod target;
pub mod video;
pub mod watchdog;
