// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * Why a save gave no clip.
 */
export type FailedReason = "noFootage" | "diskFull" | "cannotWrite" | "badFile" | "internal";
