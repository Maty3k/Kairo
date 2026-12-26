// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * A running engine.
 */
export type EngineInfo = {
/**
 * `kairo-engine`, or `kairo-mock-engine` for the mock.
 */
name: string,
/**
 * Its version.
 */
version: string,
/**
 * Its process id.
 */
pid: number,
/**
 * When it started: RFC 3339, in UTC.
 */
startedAt: string, };
