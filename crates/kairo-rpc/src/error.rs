// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine's own errors, −32001 to −32012, each with a typed `data` that programs can tell
//! apart. JSON-RPC's own (a method that doesn't exist, bad parameters) are in
//! [`kairo_core::rpc`] and have no `data`.

use kairo_core::rpc::{INTERNAL_ERROR, RpcError};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use {schemars::JsonSchema, ts_rs::TS};

use crate::registry::to_json;
use crate::types::ProtocolVersion;

macro_rules! rpc_errors {
    ($(
        $(#[doc = $doc:literal])+
        $code:literal $name:ident: $variant:ident
        $({ $( $(#[doc = $field_doc:literal])+ $field:ident: $type:ty, )+ })?
    )+) => {
        $( $(#[doc = $doc])+ pub const $name: i64 = $code; )+

        /// An error's `data`: its `kind`, and what else a program needs to know about it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(test, derive(TS, JsonSchema))]
        #[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
        pub enum ErrorData {
            $( $(#[doc = $doc])+ $variant $({ $( $(#[doc = $field_doc])+ $field: $type, )+ })?, )+
            /// One from a newer version.
            #[serde(other)]
            #[cfg_attr(test, ts(skip), schemars(skip))]
            Unknown,
        }

        impl ErrorData {
            /// The error's code.
            pub const fn code(&self) -> i64 {
                match self {
                    $( Self::$variant { .. } => $name, )+
                    Self::Unknown => INTERNAL_ERROR,
                }
            }
        }

        /// Every error's code, and its kind as Rust spells it.
        #[cfg(test)]
        pub(crate) const ERRORS: &[(i64, &str)] = &[$( ($code, stringify!($variant)) ),+];
    };
}

rpc_errors! {
    /// The connection hasn't had a successful `engine.hello` yet.
    -32001 NOT_READY: NotReady
    /// The client and the engine speak different major versions. The client should ask the engine
    /// to stop with `engine.shutdown`, and start the one it belongs to.
    -32002 PROTOCOL_MISMATCH: ProtocolMismatch {
        /// The version the engine speaks.
        engine: ProtocolVersion,
    }
    /// The engine is doing something that rules this out for now.
    -32003 BUSY: Busy
    /// There is nothing with the id that the call names.
    -32004 NOT_FOUND: NotFound
    /// Somebody else changed it since the client read it.
    -32005 CONFLICT: Conflict
    /// Another program holds that key.
    -32006 HOTKEY_IN_USE: HotkeyInUse
    /// Nothing can be captured.
    -32007 CAPTURE_UNAVAILABLE: CaptureUnavailable
    /// No encoder works.
    -32008 ENCODER_UNAVAILABLE: EncoderUnavailable
    /// Windows, or a setting, doesn't allow it.
    -32009 DENIED: Denied
    /// It was cancelled.
    -32010 CANCELLED: Cancelled
    /// This engine or this PC can't do that.
    -32011 UNSUPPORTED: Unsupported
    /// Not in safe mode.
    -32012 SAFE_MODE: SafeMode
}

impl ErrorData {
    /// The error to answer with. The message is for a log or a terminal, and never holds a path;
    /// a program goes by the `data`.
    pub fn error(self, message: impl Into<String>) -> RpcError {
        RpcError {
            code: self.code(),
            message: message.into(),
            data: Some(to_json(&self)),
        }
    }
}
