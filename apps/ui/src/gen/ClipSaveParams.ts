// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * What `clip.save` takes: either `bindingId` or `lengthS`, and when the key was pressed.
 */
export type ClipSaveParams = {
/**
 * The key binding whose length the clip gets. Error -32004 if there is no such binding.
 */
bindingId?: string | null,
/**
 * The clip's length in whole seconds, from 1 to 300.
 */
lengthS?: number | null,
/**
 * When the key was pressed, which is where the clip ends however late the call arrives: QPC
 * time in units of 100 ns, so the counter times 10,000,000 divided by its frequency. Without
 * it, or if it lies in the future, the clip ends when the engine reads the call.
 */
qpc?: number | null, };
