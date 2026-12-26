// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine's contract, v0.1 (docs/PLAN.md §2.1): the methods a client can call, what they
//! answer, the notifications the engine sends and its errors. The engine, the mock engine,
//! `kairo-cli`, the test harness and the interface all use these types. The README next to this
//! crate says how to change them.
//!
//! The messages are JSON-RPC 2.0, one per frame; [`kairo_core::rpc`] has the frames, the
//! envelopes and JSON-RPC's own errors. This crate has no pipe, no socket and no Windows code.
//!
//! - A server reads a call with [`Call::parse`] and answers it with [`Method::respond`]. Before
//!   `engine.hello`, it lets only [`BEFORE_HELLO`] through.
//! - A client writes a call with [`Method::request`] and reads what comes without an id with
//!   [`Notification::parse`].

#![forbid(unsafe_code)]
// The comments go into the TypeScript and the JSON Schema.
#![deny(missing_docs)]

mod error;
mod registry;
mod types;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod generated;

pub use error::*;
pub use registry::*;
pub use types::*;
