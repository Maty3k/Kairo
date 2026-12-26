// SPDX-License-Identifier: GPL-3.0-or-later
//! `ping` and `keys`, for the M0 probe. This opens the pipe at identification level only (the
//! server may check who is calling but never act as the caller) and sends one framed JSON-RPC
//! request.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::hello;
use kairo_core::rpc::{self, Response, RpcError};
use serde_json::{Map, Value};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
use windows::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use crate::Report;

/// How long to retry while every pipe instance is busy.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the whole call.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Calls a method of the server at `\\.\pipe\<pipe>`.
pub fn report(pipe: &str, method: &'static str) -> Report {
    let path = hello::pipe_path(pipe);
    let began = Instant::now();
    let outcome = call_with_timeout(path.clone(), method)
        .unwrap_or_else(|message| Err(RpcError::new(0, message)))
        .map(|result| (began.elapsed(), result));
    let mut report = super::report(method, outcome);
    report.insert("pipe".to_owned(), Value::from(path));
    report
}

type CallOutcome = Result<Result<Value, RpcError>, String>;

/// Makes the call on a worker thread, so a server that never answers cannot hang SSH.
fn call_with_timeout(path: String, method: &'static str) -> CallOutcome {
    let (sender, receiver) = mpsc::channel();
    let _ = thread::spawn(move || {
        let _ = sender.send(call(&path, method));
    });
    receiver
        .recv_timeout(CALL_TIMEOUT)
        .unwrap_or_else(|_| Err(format!("no answer within {} s", CALL_TIMEOUT.as_secs())))
}

fn call(path: &str, method: &str) -> CallOutcome {
    let mut pipe = open(path)?;
    let request = rpc::request(1, method, Value::Object(Map::new()));
    rpc::write_frame(&mut pipe, &request).map_err(|error| format!("cannot send: {error}"))?;
    let frame = rpc::read_frame(&mut pipe)
        .map_err(|error| format!("cannot read the answer: {error}"))?
        .ok_or_else(|| "the server closed the pipe without answering".to_owned())?;
    let response: Response = serde_json::from_slice(&frame)
        .map_err(|error| format!("the answer is not JSON-RPC: {error}"))?;
    Ok(response.into_result())
}

/// Opens the pipe, retrying for a while if all its instances are busy.
fn open(path: &str) -> Result<File, String> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(path);
        match opened {
            Ok(file) => return Ok(file),
            Err(error) if is_os_error(&error, ERROR_PIPE_BUSY.0) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(describe_open_error(&error)),
        }
    }
}

fn describe_open_error(error: &io::Error) -> String {
    if is_os_error(error, ERROR_FILE_NOT_FOUND.0) {
        "not running: there is no pipe with this name".to_owned()
    } else if is_os_error(error, ERROR_ACCESS_DENIED.0) {
        "access denied: the pipe belongs to another user".to_owned()
    } else if is_os_error(error, ERROR_PIPE_BUSY.0) {
        "busy: no free pipe instance".to_owned()
    } else {
        format!("cannot open the pipe: {error}")
    }
}

fn is_os_error(error: &io::Error, code: u32) -> bool {
    error
        .raw_os_error()
        .is_some_and(|raw| raw.cast_unsigned() == code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_pipe_reads_as_not_running() {
        let path = hello::pipe_path(&format!("kairo-cli-test-none-{}", std::process::id()));
        let error = open(&path).unwrap_err();
        assert!(error.starts_with("not running"), "{error}");
        let outcome = call_with_timeout(path, hello::METHOD_ENGINE_HELLO);
        assert!(matches!(outcome, Err(message) if message.starts_with("not running")));
    }
}
