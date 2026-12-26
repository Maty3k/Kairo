// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.

/**
 * The replay buffer. As the notification `buffer.status` it comes at most twice a second, and
 * only to a client that asked for that topic in `engine.hello`.
 */
export type BufferStatus = {
/**
 * How long a clip could be if a key were pressed now, in ms. It starts again from 0 after a
 * pause or a restart of the recording, because a clip never spans one.
 */
bufferedMs: number,
/**
 * How much the buffer holds once it is full, in ms.
 */
capacityMs: number,
/**
 * The memory it uses, in bytes.
 */
bytes: number, };
