// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * What `engine.shutdown` takes.
 */
export type ShutdownParams = {
/**
 * Why, for the engine's log, such as `update`.
 */
reason?: string | null, };
