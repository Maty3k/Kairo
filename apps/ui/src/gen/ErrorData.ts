// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { ProtocolVersion } from "./ProtocolVersion";

/**
 * An error's `data`: its `kind`, and what else a program needs to know about it.
 */
export type ErrorData = { "kind": "notReady" } | { "kind": "protocolMismatch",
/**
 * The version the engine speaks.
 */
engine: ProtocolVersion, } | { "kind": "busy" } | { "kind": "notFound" } | { "kind": "conflict" } | { "kind": "hotkeyInUse" } | { "kind": "captureUnavailable" } | { "kind": "encoderUnavailable" } | { "kind": "denied" } | { "kind": "cancelled" } | { "kind": "unsupported" } | { "kind": "safeMode" };
