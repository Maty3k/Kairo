// SPDX-License-Identifier: GPL-3.0-or-later
//! The control side's Windows calls, the only place in this crate with `unsafe` (CLAUDE.md).
//!
//! - [`window`]: the hidden window, and what it hears: the key, the lock, the screens, Windows' end.
//! - [`OnlyEngine`]: one engine at a time for each user.
//!
//! The key is `RegisterHotKey` and nothing else: nothing here hooks anything, makes input or opens
//! another process (CLAUDE.md, rules 1, 3 and 4).

#![cfg(windows)]
#![allow(unsafe_code)]

mod only;
#[cfg(test)]
mod tests;
pub mod window;

pub use only::OnlyEngine;
