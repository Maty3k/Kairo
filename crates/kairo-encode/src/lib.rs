// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-encode`: every call Kairo's recorder makes into FFmpeg (docs/milestones/M3.md;
//! docs/research/15-implementation-cookbook.md §4): the picture as H.264, the sound as AAC, and
//! the MP4 file.
//!
//! - [`settings`]: what the picture's encoder is asked for.
//! - [`packet`] (Windows): encoded packets and a track's parameters, as the rest of the engine
//!   passes them on without looking inside.
//! - `error` (Windows): what FFmpeg says about an error.
//! - [`video`], [`hw`] (Windows): the encoder, and its frames on the card or in memory.
//! - [`options`]: the encoder's options, each set and read back.
//! - [`aac`], [`mux`] (Windows): the sound's encoder, and the file.
//!
//! FFmpeg is the LGPL build that `tools/pc/bootstrap.ps1` pins, as DLLs (ADR-0002). Each module
//! says at its top whether it is for Windows only and whether it may use `unsafe`, with a
//! `// SAFETY:` comment on every block. Off Windows only [`settings`] and the list of
//! [`options`] are left, so that the workspace builds, lints and tests on the Mac and Linux.

#![deny(unsafe_code)]

pub mod aac;
mod error;
pub mod hw;
pub mod mux;
pub mod options;
pub mod packet;
pub mod settings;
pub mod video;
