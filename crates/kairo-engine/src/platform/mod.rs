// SPDX-License-Identifier: GPL-3.0-or-later
//! The control side's Windows calls, the only place in this crate with `unsafe` (CLAUDE.md).
//!
//! - [`window`]: the hidden window, and what it hears: the key, the lock, the screens, Windows' end.
//! - [`Keyboard`]: whether that key is down.
//! - [`OnlyEngine`]: one engine at a time for each user.
//!
//! The key is `RegisterHotKey`, and the state of that key and of those to hold with it
//! (`GetAsyncKeyState`). Nothing here hooks anything, makes input or opens another process
//! (CLAUDE.md, rules 1, 3 and 4).

#![cfg(windows)]
#![allow(unsafe_code)]

mod keyboard;
mod only;
#[cfg(test)]
mod tests;
pub mod window;

pub use keyboard::Keyboard;
pub use only::OnlyEngine;
