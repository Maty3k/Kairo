// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * A version of the contract. Two programs can talk when their `major` is the same: within one
 * `major`, versions only add.
 */
export type ProtocolVersion = {
/**
 * Goes up when something is changed or taken away.
 */
major: number,
/**
 * Goes up when something is added.
 */
minor: number, };
