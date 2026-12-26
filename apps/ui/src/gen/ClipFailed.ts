// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { FailedReason } from "./FailedReason";

/**
 * What `clip.failed` says: there is no clip.
 */
export type ClipFailed = {
/**
 * The id that `clip.save` answered. A save that a key started has one too.
 */
jobId: string,
/**
 * Why, for the program that reads this.
 */
reason: FailedReason,
/**
 * Why, in English, for a log or a terminal. It never holds a path.
 */
message: string, };
