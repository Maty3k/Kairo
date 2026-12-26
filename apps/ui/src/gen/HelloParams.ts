// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { ClientInfo } from "./ClientInfo";
import type { ProtocolVersion } from "./ProtocolVersion";
import type { Topic } from "./Topic";

/**
 * What `engine.hello` takes. Only `protocol` is needed.
 */
export type HelloParams = {
/**
 * The version the client speaks.
 */
protocol: ProtocolVersion,
/**
 * Which program is calling, for the engine's log.
 */
client?: ClientInfo | null,
/**
 * The notifications to send that a client has to ask for. All others come anyway.
 */
topics?: Array<Topic> | null, };
