// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-pipe`: the engine's named pipe (docs/milestones/M3.md, PR 2;
//! docs/research/15-implementation-cookbook.md §7.4). It has the pipe's name and who may open it,
//! a server that a running engine answers its clients with, and the client that `kairo-cli`, the
//! harness and later the interface use. What they say to each other is `kairo-rpc`.
//!
//! `tokio` stays inside this crate: it runs on one thread of its own, and nothing here is `async`
//! to the outside. `unsafe` only in a module named `platform` (CLAUDE.md). On the Mac and Linux the
//! client talks to `kairo-mock-engine`'s socket, so that `kairo-cli` can be tried there.
//!
//! Built so far: [`Service`]. PR 2 adds the rest.

#![deny(unsafe_code)]

use kairo_core::rpc::RpcError;
use kairo_rpc::{ClipSaveParams, EngineStatus, JobRef};

/// The engine, as its clients see it. The server does the rest by itself: frames, `engine.hello`,
/// topics, and the calls that are not in the contract. It calls these on the pipe's thread, which
/// serves every client, so none of them may wait for anything.
pub trait Service: Send + Sync {
    /// `engine.status`.
    fn status(&self) -> EngineStatus;

    /// `clip.save`: the job it began. Its answer goes out before the news of how it ended.
    fn save(&self, save: ClipSaveParams) -> Result<JobRef, RpcError>;

    /// `engine.shutdown`: starts to end the engine, which finishes its saves first.
    fn shutdown(&self);
}
