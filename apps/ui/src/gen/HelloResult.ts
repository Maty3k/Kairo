// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { EngineInfo } from "./EngineInfo";
import type { ProtocolVersion } from "./ProtocolVersion";

/**
 * What `engine.hello` answers.
 */
export type HelloResult = {
/**
 * The version the engine speaks.
 */
protocol: ProtocolVersion,
/**
 * The engine itself.
 */
engine: EngineInfo,
/**
 * What this engine can do that not every engine can. No names are defined yet.
 */
features: Array<string>,
/**
 * The safe mode the engine is in after repeated crashes: 1 is the fallback encoder, 2 also
 * the fallback capture, 3 no recording at all. Missing when all is well.
 */
safeMode?: number | null, };
