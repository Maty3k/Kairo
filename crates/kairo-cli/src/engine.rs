// SPDX-License-Identifier: GPL-3.0-or-later
//! `status`, `save` and `shutdown`: calls to the running engine.

use std::time::{Duration, Instant};

use kairo_core::rpc::RpcError;
use kairo_pipe::{CallError, Client};
use kairo_rpc::{
    ClientInfo, ClipSaveParams, HelloParams, Method, Notification, PROTOCOL, ShutdownParams,
    StatusParams,
};
use serde_json::{Value, json};

use crate::{Report, millis, report};

/// How long the engine has to answer.
const ANSWER: Duration = Duration::from_secs(10);
/// How long after the press a clip has to be there. `pc cli` ends this program after 30 s
/// (tools/mac/remote/cli.ps1).
const CLIP: Duration = Duration::from_secs(25);

/// `engine.status`.
pub fn status() -> Report {
    call(&StatusParams {}, connect)
}

/// `engine.shutdown`. It doesn't say hello first, so it stops an engine of any version.
pub fn shutdown() -> Report {
    let params = ShutdownParams {
        reason: Some("kairo-cli".to_owned()),
    };
    call(&params, |limit| {
        Client::open(&address()?, limit).map_err(said)
    })
}

fn call<M: Method>(params: &M, open: impl Fn(Duration) -> Result<Client, RpcError>) -> Report {
    let began = Instant::now();
    let answer = open(ANSWER).and_then(|mut engine| engine.call(params, ANSWER).map_err(said));
    let answer = answer.map(|answer| (began.elapsed(), json!(answer)));
    report(M::NAME, answer)
}

/// `clip.save`, and the clip it gives.
pub fn save(seconds: u32) -> Report {
    // First of all: the clip ends at this moment, however long the rest takes.
    let pressed = now_hns();
    let began = Instant::now();
    let params = ClipSaveParams {
        length_s: Some(seconds),
        qpc: pressed,
        ..ClipSaveParams::default()
    };
    let clip = saved(&params, began);
    let took = began.elapsed();
    let mut report = report(ClipSaveParams::NAME, clip);
    if let Some(pressed) = pressed {
        report.insert("pressed_qpc".to_owned(), json!(pressed));
    }
    report.insert("took_ms".to_owned(), json!(millis(took)));
    report
}

/// Asks for a clip and waits until the engine says how that ended: when it answered, and the clip.
/// Once the engine has taken the save, an error has the job's id in its data: the clip may be there
/// all the same.
fn saved(params: &ClipSaveParams, began: Instant) -> Result<(Duration, Value), RpcError> {
    let left = || CLIP.saturating_sub(began.elapsed());
    let mut engine = connect(ANSWER)?;
    let job = engine.call(params, ANSWER).map_err(said)?;
    let round_trip = began.elapsed();
    let no_clip = |data: Value, why: String| RpcError {
        data: Some(data),
        ..RpcError::new(0, why)
    };
    loop {
        match engine.news(left()) {
            Ok(Some(Notification::ClipSaved(clip))) if clip.job_id == job.job_id => {
                return Ok((round_trip, json!(clip)));
            }
            Ok(Some(Notification::ClipFailed(failed))) if failed.job_id == job.job_id => {
                return Err(no_clip(json!(failed), failed.message));
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                let why = format!("no clip after {} s", CLIP.as_secs());
                return Err(no_clip(json!(job), why));
            }
            Err(error) => return Err(no_clip(json!(job), error.to_string())),
        }
    }
}

/// A connection that has said hello.
fn connect(limit: Duration) -> Result<Client, RpcError> {
    let hello = HelloParams {
        protocol: PROTOCOL,
        client: Some(ClientInfo {
            name: env!("CARGO_PKG_NAME").to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }),
        topics: None,
    };
    Client::connect(&address()?, &hello, limit).map_err(said)
}

fn address() -> Result<String, RpcError> {
    kairo_pipe::address()
        .map_err(|error| RpcError::new(0, format!("can't tell the pipe's name: {error}")))
}

/// The engine's own error, or this side's with the code 0.
fn said(error: CallError) -> RpcError {
    match error {
        CallError::Refused(error) => error,
        error => RpcError::new(0, error.to_string()),
    }
}

/// The clock that the engine goes by, which only Windows has.
fn now_hns() -> Option<i64> {
    #[cfg(windows)]
    return Some(kairo_window::platform::now_hns());
    #[cfg(not(windows))]
    None
}
