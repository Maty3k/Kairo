// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * A job the engine has begun. A notification with the same `jobId` says how it ended.
 */
export type JobRef = {
/**
 * The job's id. Compare it, and read nothing into it.
 */
jobId: string, };
