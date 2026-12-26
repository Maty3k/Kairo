// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-gpu`: from a captured picture to NV12, the format the encoder takes, and the lock around
//! the graphics context (docs/milestones/M3.md; docs/research/15-implementation-cookbook.md §3).
//!
//! - [`lock`] (Windows): [`lock::GpuLock`], which FFmpeg takes too.
//! - [`nv12`] (Windows): where a converted picture goes, a texture on the card or memory.
//! - `convert` (Windows): the converter, with its shaders in `nv12.hlsl` and `hdr.hlsl`.
//! - `selftest` (Windows): whether this card can draw into an NV12 texture.
//!
//! The device and a picture's shape are `kairo-capture`'s. Every shader is Kairo's own, written
//! from the published formulas: none comes from OBS (CLAUDE.md; docs/PLAN.md, decision 32).
//!
//! Each module says at its top whether it is for Windows only and whether it may use `unsafe`,
//! with a `// SAFETY:` comment on every block. Off Windows little is left, so that the workspace
//! builds, lints and tests on the Mac and Linux.

#![deny(unsafe_code)]

pub mod convert;
pub mod lock;
pub mod nv12;
pub mod selftest;

#[cfg(windows)]
pub use kairo_capture::gpu::Gpu;
pub use kairo_capture::slots::Shape;
