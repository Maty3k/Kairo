// SPDX-License-Identifier: GPL-3.0-or-later
//! What carries the bytes: Windows' named pipe, and on the Mac and Linux a Unix socket. Both have
//! the same three things: `address`, the `places` that a server keeps for its clients, and
//! `connect` for a client.

#[cfg(windows)]
mod pipe;
#[cfg(unix)]
mod socket;

#[cfg(windows)]
pub use pipe::*;
#[cfg(unix)]
pub use socket::*;
