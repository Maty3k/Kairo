// SPDX-License-Identifier: GPL-3.0-or-later
//! The converter: a captured picture, from a monitor in SDR or in HDR, as NV12 in BT.709's limited
//! range, scaled to fit, with black bars where its proportions aren't the output's.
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
//! **HDR.** A monitor in HDR is captured as light, in scRGB. Such a picture first becomes one in
//! SDR of the same size, by the curve that docs/PLAN.md calls Natural: hdr.hlsl. From there on it
//! is like any other.
//! - Scaling comes after the curve, on the codes as above. In light, one very bright pixel would
//!   outweigh all the others in its square.
//! - A pixel follows its brightest colour, which keeps its hue. That is the brightest of BT.709's
//!   three, the output's own. The cookbook's §3.4 takes BT.2020's. Then bright colours don't fit
//!   into BT.709 afterwards and are cut off: with a white of 240 nits and a peak of 1,000, a pure
//!   red of 300, 400 and 600 nits gets the code 255 each time, instead of 241, 249 and 254, and
//!   fire turns yellow [calculated 2026-12-26]. Greys are the same either way.
//! - How it looks is for SP3 to decide, on a real monitor.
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
