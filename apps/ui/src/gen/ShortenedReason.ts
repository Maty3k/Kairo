// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * What can make a clip shorter than asked.
 */
export type ShortenedReason = "justStarted" | "paused" | "restarted" | "memoryLimit" | "stopped";
