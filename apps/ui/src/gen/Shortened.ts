// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { ShortenedReason } from "./ShortenedReason";

/**
 * Why a clip is shorter than asked.
 */
export type Shortened = {
/**
 * The length asked for, in ms.
 */
askedMs: number,
/**
 * What made it shorter. If several things did, the one that cost the most.
 */
reason: ShortenedReason, };
