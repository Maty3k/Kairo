// SPDX-License-Identifier: GPL-3.0-or-later
//! The messages in `fixtures/` bind every implementation of the contract, in any language. These
//! tests hold them and the types together, so that a type can't change without its fixture. The
//! ones in `fixtures/newer/` come from a later minor version that nobody has written.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use kairo_core::rpc::{self, Incoming, Response};
use serde_json::{Value, json};

use crate::error::{ERRORS, ErrorData};
use crate::generated::{kind, schema};
use crate::registry::*;

const FOLDERS: [&str; 4] = ["requests", "responses", "notifications", "errors"];

/// A folder's messages, by file name without `.json`.
fn messages(folder: &str) -> BTreeMap<String, Value> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(folder);
    let files = fs::read_dir(folder).unwrap().map(|entry| {
        let path = entry.unwrap().path();
        assert_eq!(path.extension().unwrap(), "json", "{path:?}");
        let message = serde_json::from_str(&fs::read_to_string(&path).unwrap());
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        (name, message.unwrap_or_else(|e| panic!("{path:?}: {e}")))
    });
    files.collect()
}

/// What a folder has to show: every method, notification or kind of error.
fn names(folder: &str) -> Vec<String> {
    match folder {
        "notifications" => NOTIFICATIONS.iter().map(ToString::to_string).collect(),
        "errors" => ERRORS.iter().map(|(_, variant)| kind(variant)).collect(),
        _ => METHODS.iter().map(ToString::to_string).collect(),
    }
}

/// Which of them a file shows. It is called `<name>.json`, or `<name>.<what differs>.json`.
fn shown_by<'a>(file: &str, names: &'a [String]) -> Option<&'a String> {
    names.iter().find(|name| {
        let rest = file.strip_prefix(name.as_str());
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

type ReadCall = fn(u64, Value) -> serde_json::Result<Vec<u8>>;
type ReadResult = fn(Value, Value) -> serde_json::Result<Response>;

/// For each method, what reads its parameters or its result as their types and writes them again.
struct Methods(BTreeMap<&'static str, (ReadCall, ReadResult)>);

impl Visitor for Methods {
    fn method<M: Method<Result: Shape> + Shape>(&mut self, _: &str) {
        let call: ReadCall = |id, params| Ok(serde_json::from_value::<M>(params)?.request(id));
        let result: ReadResult =
            |id, result| Ok(M::respond(id, Ok(serde_json::from_value(result)?)));
        self.0.insert(M::NAME, (call, result));
    }

    fn notification<P: Shape>(&mut self, _: &'static str, _: &str) {}
}

/// Reads a message as an implementation does, and writes what it understood. `None` is a
/// notification or a kind of error that this version doesn't know.
fn rewritten(folder: &str, method: &str, message: &Value) -> Option<Value> {
    let mut methods = Methods(BTreeMap::new());
    each_method(&mut methods);
    let bytes = message.to_string().into_bytes();
    let written = match folder {
        "requests" => {
            let Ok(Incoming::Call { id, method, params }) = rpc::parse_incoming(&bytes) else {
                panic!("not a request: {message}");
            };
            Call::parse(&method, params.clone()).unwrap();
            methods.0[method.as_str()].0(id.as_u64().unwrap(), params).unwrap()
        }
        "responses" => {
            let response: Response = serde_json::from_slice(&bytes).unwrap();
            let (id, result) = (response.id.clone(), response.into_result().unwrap());
            methods.0[method].1(id, result).unwrap().to_bytes()
        }
        "notifications" => {
            let Ok(Incoming::Notification { method, params }) = rpc::parse_incoming(&bytes) else {
                panic!("not a notification: {message}");
            };
            Notification::parse(&method, params).unwrap()?.to_bytes()
        }
        _ => {
            let response: Response = serde_json::from_slice(&bytes).unwrap();
            let (id, error) = (response.id.clone(), response.into_result().unwrap_err());
            let data: ErrorData = serde_json::from_value(error.data.unwrap()).unwrap();
            if data == ErrorData::Unknown {
                return None;
            }
            assert_eq!(data.code(), error.code);
            Response::failure(id, data.error(error.message)).to_bytes()
        }
    };
    Some(serde_json::from_slice(&written).unwrap())
}

#[test]
fn the_registry_and_the_fixtures_match() {
    for folder in FOLDERS {
        let (names, messages) = (names(folder), messages(folder));
        for name in &names {
            assert!(messages.contains_key(name), "no {folder}/{name}.json");
        }
        for (file, message) in &messages {
            let name = shown_by(file, &names);
            let name = name.unwrap_or_else(|| panic!("{folder}/{file}.json: not in the registry"));
            let inside = match folder {
                "requests" | "notifications" => &message["method"],
                "errors" => &message["error"]["data"]["kind"],
                _ => continue, // a response doesn't say what it answers
            };
            assert_eq!(inside, name, "{folder}/{file}.json");
        }
    }
}

#[test]
fn fixtures_are_read_and_written_back_unchanged() {
    for folder in FOLDERS {
        let names = names(folder);
        for (file, message) in messages(folder) {
            let name = shown_by(&file, &names).unwrap();
            let written = rewritten(folder, name, &message);
            assert_eq!(written, Some(message), "{folder}/{file}.json");
        }
    }
}

/// Follows a value along its schema, and notes every field it shows as `Type.field`.
fn note(defs: &Value, owner: &str, schema: &Value, value: &Value, shown: &mut BTreeSet<String>) {
    if let Some(path) = schema["$ref"].as_str() {
        let name = path.strip_prefix("#/$defs/").unwrap();
        return note(defs, name, &defs[name], value, shown);
    }
    let branches = ["anyOf", "oneOf"].map(|key| schema[key].as_array());
    for branch in branches.into_iter().flatten().flatten() {
        // Of the kinds of error, only the value's own.
        let kind = &branch["properties"]["kind"]["const"];
        if kind.is_null() || *kind == value["kind"] {
            note(defs, owner, branch, value, shown);
        }
    }
    for (field, schema) in schema["properties"].as_object().into_iter().flatten() {
        if let Some(value) = value.get(field) {
            shown.insert(format!("{owner}.{field}"));
            note(defs, owner, schema, value, shown);
        }
    }
    for item in value.as_array().into_iter().flatten() {
        note(defs, owner, &schema["items"], item, shown);
    }
}

#[test]
fn fixtures_show_every_field() {
    let schema = schema();
    let defs = &schema["$defs"];
    let mut shown = BTreeSet::new();
    for folder in FOLDERS {
        let names = names(folder);
        for (file, message) in messages(folder) {
            let name = shown_by(&file, &names).unwrap().as_str();
            let (schema, value) = match folder {
                "requests" => (&schema["methods"][name]["params"], &message["params"]),
                "responses" => (&schema["methods"][name]["result"], &message["result"]),
                "notifications" => (&schema["notifications"][name]["params"], &message["params"]),
                _ => (&defs["ErrorData"], &message["error"]["data"]),
            };
            note(defs, "ErrorData", schema, value, &mut shown);
        }
    }
    let mut missing = BTreeSet::new();
    for (name, def) in defs.as_object().unwrap() {
        let branches = def["oneOf"].as_array().into_iter().flatten();
        for def in branches.chain([def]) {
            for field in def["properties"].as_object().into_iter().flatten() {
                missing.insert(format!("{name}.{}", field.0));
            }
        }
    }
    missing.retain(|field| !shown.contains(field));
    assert!(missing.is_empty(), "no fixture shows {missing:?}");
}

#[test]
fn enums_json_has_every_value() {
    let schema = schema();
    let mut enums = BTreeMap::new();
    for (name, def) in schema["$defs"].as_object().unwrap() {
        let values = def["oneOf"].as_array().into_iter().flatten();
        let values: Vec<&Value> = values.filter_map(|value| value.get("const")).collect();
        if !values.is_empty() {
            enums.insert(name, values);
        }
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/enums.json");
    let fixture: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(json!(enums), fixture);
}

/// What this version understands of a message from a newer one.
fn newer(folder: &str, name: &str) -> Option<Value> {
    let folder_there = format!("newer/{folder}");
    rewritten(folder, name, &messages(&folder_there)[name])
}

#[test]
fn messages_from_a_newer_minor_version_are_still_read() {
    for folder in FOLDERS {
        for (name, message) in messages(&format!("newer/{folder}")) {
            // Reading works, and leaves out what this version doesn't know.
            assert_ne!(
                newer(folder, &name),
                Some(message),
                "newer/{folder}/{name}.json"
            );
        }
    }
    let hello = &newer("requests", "engine.hello").unwrap()["params"];
    assert_eq!(
        *hello,
        json!({
            "protocol": {"major": 0, "minor": 9},
            "client": {"name": "kairo-ui", "version": "0.9.2"},
            "topics": ["unknown", "buffer.status"],
        })
    );
    // Its `bindingId` is null, which is the same as missing.
    let save = &newer("requests", "clip.save").unwrap()["params"];
    assert_eq!(*save, json!({"lengthS": 30, "qpc": 1_234_567_890_123_i64}));
    let status = &newer("responses", "engine.status").unwrap()["result"];
    assert_eq!(status["state"], "unknown");
    assert_eq!(status["game"], json!({"name": "Example Game"}));
    let saved = &newer("notifications", "clip.saved").unwrap()["params"];
    assert_eq!(
        saved["shortened"],
        json!({"askedMs": 30_000, "reason": "unknown"})
    );
    assert_eq!(
        saved["missingSound"],
        json!([{"track": "unknown", "missingMs": 4_011}, {"track": "mic", "missingMs": 21}])
    );
    let failed = &newer("notifications", "clip.failed").unwrap()["params"];
    assert_eq!(failed["reason"], "unknown");
    assert_eq!(newer("notifications", "engine.state"), None);
    assert_eq!(newer("errors", "libraryMoving"), None);
}
