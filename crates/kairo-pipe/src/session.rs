// SPDX-License-Identifier: GPL-3.0-or-later
//! One client's side of the contract: what it has said so far, and what it gets for it.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use kairo_core::rpc::{self, Incoming, Response, RpcError};
use kairo_rpc::{
    BEFORE_HELLO, Call, ClipSaveParams, Empty, EngineInfo, ErrorData, HelloParams, HelloResult,
    Method, Notification, PROTOCOL, ShutdownParams, StatusParams, Topic,
};

use crate::Service;

/// What all clients talk to.
pub struct Engine {
    pub info: EngineInfo,
    pub service: Arc<dyn Service>,
    /// How long the server waits for a client that doesn't read.
    pub patience: Duration,
}

/// A connection, from its first message on.
#[derive(Debug, Default)]
pub struct Session {
    /// Whether an `engine.hello` succeeded.
    greeted: bool,
    /// The topics that the last one asked for.
    topics: Vec<Topic>,
}

impl Session {
    /// The answer to a message. A notification gets none.
    pub fn answer(&mut self, engine: &Engine, message: &[u8]) -> Option<Response> {
        let (id, method, params) = match rpc::parse_incoming(message) {
            Err(rejection) => return Some(rejection.into_response()),
            Ok(Incoming::Notification { .. }) => return None,
            Ok(Incoming::Call { id, method, params }) => (id, method, params),
        };
        if !self.greeted && !BEFORE_HELLO.contains(&method.as_str()) {
            let error = ErrorData::NotReady.error("call engine.hello first");
            return Some(Response::failure(id, error));
        }
        let bug = RpcError::new(rpc::INTERNAL_ERROR, "a bug in the engine");
        let bug = Response::failure(id.clone(), bug);
        let service = &engine.service;
        // A panic is for the program's panic hook. Here it ends one call, and not the connection.
        let answer = panic::catch_unwind(AssertUnwindSafe(|| match Call::parse(&method, params) {
            Err(error) => Response::failure(id, error),
            Ok(Call::Hello(hello)) => HelloParams::respond(id, Ok(self.greet(engine, hello))),
            Ok(Call::Status(_)) => StatusParams::respond(id, Ok(service.status())),
            Ok(Call::ClipSave(save)) => ClipSaveParams::respond(id, service.save(save)),
            Ok(Call::Shutdown(_)) => {
                service.shutdown();
                ShutdownParams::respond(id, Ok(Empty {}))
            }
        }));
        Some(answer.unwrap_or(bug))
    }

    fn greet(&mut self, engine: &Engine, hello: HelloParams) -> HelloResult {
        self.greeted = true;
        self.topics = hello.topics.unwrap_or_default();
        HelloResult {
            protocol: PROTOCOL,
            engine: engine.info.clone(),
            features: Vec::new(),
            safe_mode: None,
        }
    }

    /// Whether this client gets a piece of news: how a save ended goes to everyone who has said
    /// hello, and the state of the buffer to those who asked for it.
    pub fn wants(&self, news: &Notification) -> bool {
        match news {
            Notification::ClipSaved(_) | Notification::ClipFailed(_) => self.greeted,
            Notification::BufferStatus(_) => self.topics.contains(&Topic::BufferStatus),
        }
    }
}
