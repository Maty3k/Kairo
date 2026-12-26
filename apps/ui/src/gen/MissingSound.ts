// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { Track } from "./Track";

/**
 * How much sound one audio track lacks.
 */
export type MissingSound = {
/**
 * The track.
 */
track: Track,
/**
 * How much is missing in all, in ms.
 */
missingMs: number, };
