// SPDX-License-Identifier: GPL-3.0-or-later
//! The converter: a captured picture as NV12 in BT.709's limited range, scaled to fit, with black
//! bars where its proportions aren't the output's. An HDR picture is an error until PR 15
//! (docs/milestones/M3.md).
//!
//! **Colours.** BT.709's matrix works on sRGB's codes as they are, so nothing is made linear for
//! it. U and V sit where H.264 has them by default. nv12.hlsl has the formulas and says where they
//! come from.
//!
//! **Scaling.** An output pixel is the mean of what it covers, also on the codes. Seven filters
//! were compared on made-up small text and crosshairs, scaled down by 1.33, 2 and 2.67, as from
//! 2560x1440, 3840x2160 and 5120x2880 to 1920x1080 (2026-12-26):
//! - Beyond a factor of 2, blending the four nearest pixels skips some, and letters break up.
//! - Catmull-Rom and Lanczos looked no better, read several times as many pixels, and leave faint
//!   edges around letters.
//! - In linear light, dark text on a light ground gets thin and grey. On the codes, dark and light
//!   text keep the same weight, and `kairo-verify` compares clips on the codes too. The price: a
//!   thin bright line on a dark ground gets a little darker.
//!
//! **The shared context.** The capture and FFmpeg use it too, and so does the encoder's driver, on
//! threads of its own and without our lock. So the converter first collects a picture's calls in a
//! context of its own. They reach the shared one as a single call, which leaves everything set
//! there as it was.

#[cfg(windows)]
mod draw;
#[cfg(any(windows, test))]
mod plain;

#[cfg(windows)]
pub use draw::Converter;
#[cfg(windows)]
pub(crate) use draw::{Draws, For, read, texture};
