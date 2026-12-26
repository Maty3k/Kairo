// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * Whether the engine is recording into its replay buffer.
 */
export type EngineState = "idle" | "recording" | "paused" | "failed";
