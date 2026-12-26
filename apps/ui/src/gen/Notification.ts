// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { BufferStatus } from "./BufferStatus";
import type { ClipFailed } from "./ClipFailed";
import type { ClipSaved } from "./ClipSaved";

/**
 * What the engine tells its clients without being asked. A client gets them from its
 * `engine.hello` on, also between a call and its answer.
 */
export type Notification = { "method": "clip.saved", "params": ClipSaved } | { "method": "clip.failed", "params": ClipFailed } | { "method": "buffer.status", "params": BufferStatus };
