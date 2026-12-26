// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { MissingSound } from "./MissingSound";
import type { Shortened } from "./Shortened";

/**
 * What `clip.saved` says: the clip's file is complete and has passed its check.
 */
export type ClipSaved = {
/**
 * The id that `clip.save` answered. A save that a key started has one too.
 */
jobId: string,
/**
 * The clip's id in the library, which stays the same when its file gets another name.
 */
clipId: string,
/**
 * Its file's name, without the folder.
 */
fileName: string,
/**
 * How long it is, in ms. It can be up to a second longer than asked, because it starts on a
 * keyframe.
 */
durationMs: number,
/**
 * Set exactly when the clip is shorter than asked.
 */
shortened?: Shortened | null,
/**
 * The audio tracks where silence stands in for sound that was lost. Usually empty.
 */
missingSound: Array<MissingSound>, };
