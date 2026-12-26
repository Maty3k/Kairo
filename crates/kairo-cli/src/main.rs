// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-cli`: talks to Kairo's named pipes, typically from an SSH session (docs/PLAN.md §2.1).
//!
//! To the running engine, or on the Mac and Linux to `kairo-mock-engine`:
//! - `kairo-cli status` calls `engine.status`.
//! - `kairo-cli save --length SECONDS` calls `clip.save` and waits for the clip. `result` is what
//!   `clip.saved` says about it. `pressed_qpc` is the moment of the press, where the clip ends, in
//!   QPC time of 100 ns (only Windows has that clock). `took_ms` is how long after that the clip
//!   was there.
//! - `kairo-cli shutdown` calls `engine.shutdown`.
//!
//! To the M0 probe, on Windows only:
//! - `kairo-cli ping [--pipe NAME]` calls `engine.hello` (default pipe `kairo-hello`).
//! - `kairo-cli keys [--pipe NAME]` calls `hello.keys`.
//!
//! It prints one JSON object (`ok`, `method`, then `round_trip_ms` and `result`, or `error`) and
//! exits 0 on success, 1 when the call failed and 2 for a bad command line. An error with the code
//! 0 is its own, any other the server's. `ping` and `keys` also name the `pipe`. The engine's has
//! the user's SID in its name, so it isn't printed.

#![forbid(unsafe_code)]

#[cfg(windows)]
mod client;
mod engine;

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use kairo_core::args::{self, CliCommand};
#[cfg(windows)]
use kairo_core::hello;
use kairo_core::rpc::RpcError;
use serde_json::{Map, Value, json};

/// The JSON object that a command prints.
type Report = Map<String, Value>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let report = match args::parse_cli(&args) {
        Ok(CliCommand::Status) => engine::status(),
        Ok(CliCommand::Save { seconds }) => engine::save(seconds),
        Ok(CliCommand::Shutdown) => engine::shutdown(),
        #[cfg(windows)]
        Ok(CliCommand::Ping { pipe }) => client::report(&pipe, hello::METHOD_ENGINE_HELLO),
        #[cfg(windows)]
        Ok(CliCommand::Keys { pipe }) => client::report(&pipe, hello::METHOD_HELLO_KEYS),
        #[cfg(not(windows))]
        Ok(CliCommand::Ping { .. } | CliCommand::Keys { .. }) => {
            let _ = writeln!(io::stderr(), "`ping` and `keys` are Windows only");
            return ExitCode::FAILURE;
        }
        Ok(CliCommand::Version) => {
            print_line(concat!("kairo-cli ", env!("CARGO_PKG_VERSION")));
            return ExitCode::SUCCESS;
        }
        Ok(CliCommand::Help) => {
            print_line(args::CLI_USAGE);
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let _ = writeln!(io::stderr(), "{message}");
            return ExitCode::from(2);
        }
    };
    let succeeded = report["ok"] == true;
    let text = serde_json::to_string_pretty(&report)
        .unwrap_or_else(|error| format!("{{\"ok\": false, \"error\": \"{error}\"}}"));
    print_line(&text);
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Prints a line; a closed stdout (e.g. `| Select-Object -First 1`) is not an error.
fn print_line(text: &str) {
    let _ = writeln!(io::stdout(), "{text}");
}

/// What every command prints about its call: how long it took and what came of it.
fn report(method: &str, outcome: Result<(Duration, Value), RpcError>) -> Report {
    let mut report = Report::new();
    report.insert("ok".to_owned(), json!(outcome.is_ok()));
    report.insert("method".to_owned(), json!(method));
    match outcome {
        Ok((round_trip, result)) => {
            report.insert("round_trip_ms".to_owned(), json!(millis(round_trip)));
            report.insert("result".to_owned(), result);
        }
        Err(error) => {
            report.insert("error".to_owned(), json!(error));
        }
    }
    report
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1_000.0
}
