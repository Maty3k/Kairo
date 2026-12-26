// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-mock-engine`: a stand-in for Kairo's engine on the Mac (docs/PLAN.md §3.1; M1
//! contract), so the UI can be built and tested without the PC.
//!
//! It serves `kairo-engine.sock` in the per-user temp folder, or `--socket PATH`, with the
//! engine's framing: one JSON-RPC 2.0 object per frame behind a 4-byte big-endian length, at
//! most 1 MiB. It speaks the engine's contract (`crates/kairo-rpc`): each connection starts with
//! `engine.hello`, `clip.save` is followed by `clip.saved`, or by `clip.failed` with
//! `--fail-saves`, and `engine.shutdown` stops the mock. No file is written.
//! Exit codes: 0 after `engine.shutdown`, 1 when it can't serve, 2 for a bad command line.
//! On Windows it builds to a stub, since the PC runs the real engine.

#![forbid(unsafe_code)]

#[cfg(unix)]
mod protocol;
#[cfg(unix)]
mod server;

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    use std::io::Write;

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let (path, fail_saves) = match parse_args(&args) {
        Ok(Command::Serve { socket, fail_saves }) => (socket, fail_saves),
        Ok(Command::Version) => {
            let _ = writeln!(
                std::io::stdout(),
                concat!("kairo-mock-engine ", env!("CARGO_PKG_VERSION"))
            );
            return ExitCode::SUCCESS;
        }
        Ok(Command::Help) => {
            let _ = writeln!(std::io::stdout(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "{message}");
            return ExitCode::from(2);
        }
    };
    let server = match server::Server::bind(&path) {
        Ok(server) => server,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "kairo-mock-engine: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The file name only: the house rules keep raw paths out of output.
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let _ = writeln!(std::io::stderr(), "kairo-mock-engine: listening on {name}");
    match server.run(protocol::Engine::new(fail_saves)) {
        Ok(()) => {
            let _ = writeln!(std::io::stderr(), "kairo-mock-engine: shut down");
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "kairo-mock-engine: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("kairo-mock-engine runs on the Mac; the PC runs the real engine");
    ExitCode::FAILURE
}

/// The command line's usage line.
#[cfg(unix)]
const USAGE: &str = "usage: kairo-mock-engine [--socket PATH] [--fail-saves] | --version | --help";

/// What the command line asks for.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Command {
    /// Serve on this socket.
    Serve {
        socket: std::path::PathBuf,
        /// Every save ends in `clip.failed`.
        fail_saves: bool,
    },
    /// `--version`.
    Version,
    /// `--help`.
    Help,
}

/// Parses the arguments, without the program name.
#[cfg(unix)]
fn parse_args(args: &[std::ffi::OsString]) -> Result<Command, String> {
    use std::path::PathBuf;

    match args {
        [flag] if flag == "--version" || flag == "-V" => return Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => return Ok(Command::Help),
        _ => {}
    }
    let (mut socket, mut fail_saves) = (None, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--fail-saves" {
            fail_saves = true;
            continue;
        }
        let path = if arg == "--socket" {
            args.next().map(PathBuf::from)
        } else {
            let arg = arg.to_str().and_then(|arg| arg.strip_prefix("--socket="));
            arg.map(PathBuf::from)
        };
        match path {
            Some(path) if !path.as_os_str().is_empty() => socket = Some(path),
            _ => return Err(format!("bad argument `{}`; {USAGE}", arg.to_string_lossy())),
        }
    }
    Ok(Command::Serve {
        socket: socket.unwrap_or_else(server::default_socket_path),
        fail_saves,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::*;

    fn args(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn parses_the_command_line() {
        let serve = |socket: PathBuf, fail_saves| Ok(Command::Serve { socket, fail_saves });
        let (default, at) = (server::default_socket_path, PathBuf::from);
        assert!(default().ends_with("kairo-engine.sock"));
        for (line, command) in [
            ("", serve(default(), false)),
            ("--fail-saves", serve(default(), true)),
            ("--socket /tmp/a.sock", serve(at("/tmp/a.sock"), false)),
            ("--socket=/tmp/b.sock", serve(at("/tmp/b.sock"), false)),
            ("--fail-saves --socket /tmp/a", serve(at("/tmp/a"), true)),
            ("--socket=/tmp/a --fail-saves", serve(at("/tmp/a"), true)),
            ("--version", Ok(Command::Version)),
            ("-h", Ok(Command::Help)),
        ] {
            assert_eq!(parse_args(&args(line)), command, "{line}");
        }
        for bad in [
            "--socket",
            "--socket=",
            "--sockets /tmp/a",
            "serve",
            "--help --version",
            "--fail-saves --help",
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad}");
        }
        // An empty value, as from an unset variable in `--socket "$SOCK"`.
        assert!(parse_args(&[OsString::from("--socket"), OsString::new()]).is_err());
    }
}
