// SPDX-License-Identifier: GPL-3.0-or-later
//! A client's end of the pipe.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, ErrorKind};
use std::time::{Duration, Instant};

use kairo_core::rpc::{self, Incoming, Response, RpcError};
use kairo_rpc::{HelloParams, Method, Notification};
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;

use crate::platform::{self, Connection};
use crate::wire::Wire;

/// How much news a client keeps that came while it waited for an answer.
const KEPT: usize = 256;

/// Why a call gave no result. The text of each is for a log or a terminal: it has no path and no
/// name in it.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// There is no engine at this address.
    NotRunning,
    /// What is there isn't an engine of this user's, or doesn't let this program in.
    Denied,
    /// The time was up. The engine may still do what it was asked. While others have all the
    /// places, a client gets this too.
    TimedOut,
    /// The engine has ended, or has hung up.
    Closed,
    /// The engine's own error.
    Refused(RpcError),
    /// Something else, in words.
    Other(String),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotRunning => "the engine isn't running",
            Self::Denied => "access denied: the pipe isn't for this user, or isn't the engine's",
            Self::TimedOut => "the engine didn't answer in time",
            Self::Closed => "the engine closed the connection",
            Self::Refused(error) => &error.message,
            Self::Other(why) => why,
        })
    }
}

impl std::error::Error for CallError {}

/// A connection to the engine. Its methods block, each for as long as its limit allows.
pub struct Client {
    wire: Wire<Connection>,
    runtime: Runtime,
    /// The id of the last call.
    id: u64,
    /// What came while a call waited for its answer.
    news: VecDeque<Notification>,
}

/// A message from the engine.
enum Heard {
    Answer(Response),
    News(Notification),
    /// News from a newer version.
    Unknown,
}

impl Client {
    /// Opens a connection and says hello. To see the answer, or to ask for other topics, call
    /// `engine.hello` again.
    pub fn connect(address: &str, hello: &HelloParams, limit: Duration) -> Result<Self, CallError> {
        let began = Instant::now();
        let mut client = Self::open(address, limit)?;
        client.call(hello, limit.saturating_sub(began.elapsed()))?;
        Ok(client)
    }

    /// Opens a connection without a hello. Only the calls in [`kairo_rpc::BEFORE_HELLO`] work on
    /// it, such as the one that stops an engine of another major version.
    pub fn open(address: &str, limit: Duration) -> Result<Self, CallError> {
        let other = |error: io::Error| CallError::Other(format!("can't open the pipe: {error}"));
        let runtime = Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .map_err(other)?;
        let connection = within(&runtime, limit, async {
            platform::connect(address)
                .await
                .map_err(|error| match error.kind() {
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused => CallError::NotRunning,
                    ErrorKind::PermissionDenied => CallError::Denied,
                    _ => other(error),
                })
        })?;
        Ok(Self {
            wire: Wire::new(connection),
            runtime,
            id: 0,
            news: VecDeque::new(),
        })
    }

    /// Makes a call and waits for its answer. After one that timed out, the connection still works.
    pub fn call<M: Method>(&mut self, params: &M, limit: Duration) -> Result<M::Result, CallError> {
        self.id += 1;
        let (id, request) = (self.id, params.request(self.id));
        let Self { wire, news, .. } = self;
        let answer = within(&self.runtime, limit, async {
            wire.send(&request).await.map_err(broken)?;
            loop {
                match hear(wire).await? {
                    Heard::Answer(answer) if answer.id == id => return Ok(answer),
                    Heard::News(new) => {
                        if news.len() == KEPT {
                            news.pop_front();
                        }
                        news.push_back(new);
                    }
                    // The other answers are to calls whose time was up.
                    Heard::Answer(_) | Heard::Unknown => {}
                }
            }
        })?;
        let result = answer.into_result().map_err(CallError::Refused)?;
        serde_json::from_value(result).map_err(|_| not_in_the_contract())
    }

    /// The next news, or `None` if none comes in time. News that came during a call is kept for
    /// this, but not more than the newest 256.
    pub fn news(&mut self, limit: Duration) -> Result<Option<Notification>, CallError> {
        if let Some(news) = self.news.pop_front() {
            return Ok(Some(news));
        }
        let wire = &mut self.wire;
        let news = within(&self.runtime, limit, async {
            loop {
                if let Heard::News(news) = hear(wire).await? {
                    return Ok(news);
                }
            }
        });
        match news {
            Err(CallError::TimedOut) => Ok(None),
            news => news.map(Some),
        }
    }
}

/// Runs `work`, but not longer than the limit.
fn within<T>(
    runtime: &Runtime,
    limit: Duration,
    work: impl Future<Output = Result<T, CallError>>,
) -> Result<T, CallError> {
    runtime.block_on(async {
        let done = timeout(limit, work).await;
        done.unwrap_or(Err(CallError::TimedOut))
    })
}

/// The next message.
async fn hear(wire: &mut Wire<Connection>) -> Result<Heard, CallError> {
    let message = wire.next().await.map_err(broken)?;
    let message = message.ok_or(CallError::Closed)?;
    // An answer has no method, so this passes it over.
    if let Ok(Incoming::Notification { method, params }) = rpc::parse_incoming(&message) {
        let news = Notification::parse(&method, params).map_err(|_| not_in_the_contract())?;
        return Ok(news.map_or(Heard::Unknown, Heard::News));
    }
    let answer = serde_json::from_slice(&message).map_err(|_| not_in_the_contract())?;
    Ok(Heard::Answer(answer))
}

/// Why an open connection failed. Only the frames have errors of their own. All others mean that
/// the other end has gone.
fn broken(error: io::Error) -> CallError {
    match error.kind() {
        ErrorKind::InvalidData | ErrorKind::InvalidInput => CallError::Other(error.to_string()),
        _ => CallError::Closed,
    }
}

fn not_in_the_contract() -> CallError {
    CallError::Other("the engine sent something that isn't in the contract".to_owned())
}
