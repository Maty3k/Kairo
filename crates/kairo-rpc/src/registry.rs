// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry: the one list of methods and notifications, at the end of this file. Two macros
//! make the rest out of it: the names, what reads and writes the messages, and, for the tests, a
//! walk over every type for the TypeScript, the JSON Schema and the fixtures.

use kairo_core::rpc::{self, INVALID_PARAMS, METHOD_NOT_FOUND, Response, RpcError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::ErrorData;
use crate::types::*;

/// A method, by the type of its parameters.
pub trait Method: Serialize + DeserializeOwned {
    /// Its name.
    const NAME: &'static str;
    /// What it answers.
    type Result: Serialize + DeserializeOwned;

    /// A call with these parameters, ready for [`rpc::write_frame`].
    fn request(&self, id: u64) -> Vec<u8> {
        rpc::request(id, Self::NAME, to_json(self))
    }

    /// The response to such a call.
    fn respond(id: Value, result: Result<Self::Result, RpcError>) -> Response {
        match result {
            Ok(result) => Response::success(id, to_json(&result)),
            Err(error) => Response::failure(id, error),
        }
    }
}

/// The methods that work before `engine.hello` has succeeded on a connection. Every other call
/// gets [`crate::NOT_READY`] until then, whether or not its method exists.
///
/// `engine.shutdown` is one of them because a client of another major version uses it to make
/// room for the engine it belongs to. For the same reason, these stay as they are in every major
/// version: the frames, `protocol.major` in `engine.hello`, [`crate::PROTOCOL_MISMATCH`] with its
/// data, and `engine.shutdown`.
pub const BEFORE_HELLO: &[&str] = &[HelloParams::NAME, ShutdownParams::NAME];

macro_rules! rpc_methods {
    ($(
        $(#[doc = $doc:literal])+
        $name:literal => $call:ident($params:ident) -> $result:ident,
    )+) => {
        /// The names of all methods: what the interface's shell lets through.
        pub const METHODS: &[&str] = &[$($name),+];

        /// A call with its parameters. A server matches on it without a wildcard, so that it
        /// doesn't compile until it handles every method.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Call {
            $( $(#[doc = $doc])+ $call($params), )+
        }

        impl Call {
            /// Reads the method and parameters of an [`rpc::Incoming::Call`]. Parameters that are
            /// missing count as `{}`. An `engine.hello` from another major version is refused
            /// before the rest of it is read, since the rest may look different there.
            ///
            /// The error is the one to answer with. Its message can quote what the client sent,
            /// so it doesn't belong in a log.
            pub fn parse(method: &str, params: Value) -> Result<Self, RpcError> {
                if method == HelloParams::NAME {
                    same_major(&params)?;
                }
                match method {
                    $( $name => read(params).map(Self::$call), )+
                    _ => Err(RpcError::new(METHOD_NOT_FOUND, "Method not found")),
                }
            }
        }

        $(
            impl Method for $params {
                const NAME: &'static str = $name;
                type Result = $result;
            }
        )+

        #[cfg(test)]
        pub(crate) fn each_method(visitor: &mut impl Visitor) {
            $( visitor.method::<$params>(concat!($($doc, "\n"),+)); )+
        }
    };
}

macro_rules! rpc_notifications {
    ($(
        $(#[doc = $doc:literal])+
        $name:literal => $notification:ident($params:ident),
    )+) => {
        /// The names of all notifications.
        pub const NOTIFICATIONS: &[&str] = &[$($name),+];

        /// What the engine tells its clients without being asked. A client gets them from its
        /// `engine.hello` on, also between a call and its answer.
        // Not `Deserialize`: serde's `other` can't pass over an unknown one that has params.
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        #[cfg_attr(test, derive(ts_rs::TS))]
        #[serde(tag = "method", content = "params")]
        pub enum Notification {
            $( $(#[doc = $doc])+ #[serde(rename = $name)] $notification($params), )+
        }

        impl Notification {
            /// Reads the method and parameters of an [`rpc::Incoming::Notification`]. `None` is
            /// one from a newer version, which a client passes over.
            pub fn parse(method: &str, params: Value) -> serde_json::Result<Option<Self>> {
                Ok(Some(match method {
                    $( $name => Self::$notification(serde_json::from_value(params)?), )+
                    _ => return Ok(None),
                }))
            }

            /// The message, ready for [`rpc::write_frame`].
            pub fn to_bytes(&self) -> Vec<u8> {
                match self {
                    $( Self::$notification(params) => rpc::notification($name, to_json(params)), )+
                }
            }
        }

        #[cfg(test)]
        pub(crate) fn each_notification(visitor: &mut impl Visitor) {
            $( visitor.notification::<$params>($name, concat!($($doc, "\n"),+)); )+
        }
    };
}

/// Meets every entry of the registry, with its types and its comment.
#[cfg(test)]
pub(crate) trait Visitor {
    fn method<M: Method<Result: Shape> + Shape>(&mut self, doc: &str);
    fn notification<P: Shape>(&mut self, name: &'static str, doc: &str);
}

/// What the tests need of a type in the contract.
#[cfg(test)]
pub(crate) trait Shape:
    Serialize + DeserializeOwned + ts_rs::TS + schemars::JsonSchema + 'static
{
}

#[cfg(test)]
impl<T: Serialize + DeserializeOwned + ts_rs::TS + schemars::JsonSchema + 'static> Shape for T {}

/// One of the contract's types as JSON. They are plain structs and enums, so this can't fail.
pub(crate) fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// Reads a method's parameters, which JSON-RPC lets a client leave out or give as an array.
/// Kairo's always have names, so an array is refused.
fn read<M: Method>(params: Value) -> Result<M, RpcError> {
    let params = match params {
        Value::Null => Value::Object(Map::new()),
        params => params,
    };
    let wrong = |why: &str| RpcError::new(INVALID_PARAMS, format!("{}: {why}", M::NAME));
    if !params.is_object() {
        return Err(wrong("params must be an object"));
    }
    serde_json::from_value(params).map_err(|error| wrong(&error.to_string()))
}

/// Refuses an `engine.hello` whose `protocol.major` isn't ours.
fn same_major(params: &Value) -> Result<(), RpcError> {
    let major = params["protocol"]["major"].as_u64();
    if major.is_some_and(|major| major != u64::from(PROTOCOL.major)) {
        return Err(ErrorData::ProtocolMismatch { engine: PROTOCOL }.error("Protocol mismatch"));
    }
    Ok(())
}

rpc_methods! {
    /// Opens a connection: the client says which version it speaks, and learns who the engine is.
    /// Every connection starts with it. Error -32002 if the two speak different major versions.
    /// A client may call it again to ask for other topics.
    "engine.hello" => Hello(HelloParams) -> HelloResult,

    /// What the engine is doing right now.
    "engine.status" => Status(StatusParams) -> EngineStatus,

    /// Stops the engine: it answers, finishes the saves in flight, and ends, which closes the
    /// connections. It works before `engine.hello` too.
    "engine.shutdown" => Shutdown(ShutdownParams) -> Empty,

    /// Saves the last seconds as a clip. The answer comes at once, with the id of the job.
    /// `clip.saved` or `clip.failed` follows it with the same id, whatever happens to the save.
    "clip.save" => ClipSave(ClipSaveParams) -> JobRef,
}

rpc_notifications! {
    /// A clip has been saved, by whatever key, program or button. Every client gets this.
    "clip.saved" => ClipSaved(ClipSaved),

    /// A save has given no clip. Every client gets this.
    "clip.failed" => ClipFailed(ClipFailed),

    /// The state of the replay buffer, at most twice a second. Only a client that asked for the
    /// topic in `engine.hello` gets this.
    "buffer.status" => BufferStatus(BufferStatus),
}

#[cfg(test)]
mod tests {
    use kairo_core::rpc::Incoming;
    use serde_json::json;

    use super::*;
    use crate::error::{ERRORS, NOT_FOUND, PROTOCOL_MISMATCH};

    fn code(method: &str, params: Value) -> i64 {
        Call::parse(method, params).unwrap_err().code
    }

    #[test]
    fn a_call_is_read_by_its_method() {
        let params = json!({"lengthS": 30, "qpc": null});
        let save = ClipSaveParams {
            length_s: Some(30),
            ..ClipSaveParams::default()
        };
        assert_eq!(
            Call::parse("clip.save", params),
            Ok(Call::ClipSave(save.clone()))
        );
        // JSON-RPC lets a client leave out params.
        let none = Call::parse("engine.status", Value::Null);
        assert_eq!(none, Ok(Call::Status(StatusParams {})));
        assert_eq!(code("clip.saved", json!({})), METHOD_NOT_FOUND);
        for params in [
            json!([30]),
            json!({"lengthS": "30"}),
            json!({"lengthS": -1}),
        ] {
            assert_eq!(code("clip.save", params), INVALID_PARAMS);
        }
        assert_eq!(code("engine.status", json!([])), INVALID_PARAMS);

        let Ok(Incoming::Call { id, method, params }) = rpc::parse_incoming(&save.request(7))
        else {
            panic!("not a call");
        };
        assert_eq!((id, method.as_str()), (json!(7), ClipSaveParams::NAME));
        assert_eq!(params, json!({"lengthS": 30}));
    }

    #[test]
    fn another_major_version_is_refused_before_the_rest_is_read() {
        let ProtocolVersion { major, minor } = PROTOCOL;
        for params in [
            json!({"protocol": {"major": major + 1, "minor": 0}}),
            json!({"protocol": {"major": major + 1}, "client": 5, "topics": "all"}),
            json!({"protocol": {"major": 5_000_000_000_u64, "minor": minor}}),
        ] {
            let error = Call::parse("engine.hello", params).unwrap_err();
            assert_eq!(error.code, PROTOCOL_MISMATCH);
            let data = json!({"kind": "protocolMismatch", "engine": PROTOCOL});
            assert_eq!(error.data, Some(data));
        }
        // Without a version, or with half of one, it isn't a hello at all.
        for params in [
            Value::Null,
            json!({}),
            json!([major, minor]),
            json!({"protocol": {"major": major}}),
            json!({"protocol": {"major": -1, "minor": minor}}),
            json!({"protocol": {"major": major.to_string(), "minor": minor}}),
            json!({"protocol": {"major": 0.5, "minor": minor}}),
        ] {
            assert_eq!(code("engine.hello", params), INVALID_PARAMS);
        }
    }

    #[test]
    fn a_save_names_a_binding_or_a_length_but_not_both() {
        let save = |binding: Option<&str>, length_s| ClipSaveParams {
            binding_id: binding.map(str::to_owned),
            length_s,
            qpc: None,
        };
        assert_eq!(
            save(Some("short"), None).length(),
            Ok(ClipLength::Binding("short"))
        );
        for seconds in [1, 300] {
            let params = save(None, Some(seconds));
            assert_eq!(params.length(), Ok(ClipLength::Seconds(seconds)));
        }
        for wrong in [
            save(None, None),
            save(Some("short"), Some(30)),
            save(None, Some(0)),
            save(None, Some(301)),
        ] {
            assert_eq!(
                wrong.length().unwrap_err().code,
                INVALID_PARAMS,
                "{wrong:?}"
            );
        }
    }

    #[test]
    fn the_engines_errors_keep_their_codes_and_kinds() {
        let codes: Vec<i64> = ERRORS.iter().map(|&(code, _)| code).collect();
        assert_eq!(codes, (-32012..=-32001).rev().collect::<Vec<_>>());
        let error = ErrorData::NotFound.error("no such clip");
        assert_eq!(error.code, NOT_FOUND);
        assert_eq!(error.data, Some(json!({"kind": "notFound"})));
    }
}
