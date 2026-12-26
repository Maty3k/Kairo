// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { BufferStatus } from "./BufferStatus";
import type { EngineState } from "./EngineState";
import type { Game } from "./Game";

/**
 * What `engine.status` answers: what the engine is doing right now.
 */
export type EngineStatus = {
/**
 * Whether it is recording.
 */
state: EngineState,
/**
 * The replay buffer, as in `buffer.status`.
 */
buffer: BufferStatus,
/**
 * The game it records. Missing when there is none.
 */
game?: Game | null,
/**
 * How many saves have not ended in `clip.saved` or `clip.failed` yet.
 */
savesInFlight: number,
/**
 * The PC is locked, so nothing can be captured.
 */
sessionLocked: boolean,
/**
 * The PC's screens are on. While they are off, nothing can be captured.
 */
displayOn: boolean, };
