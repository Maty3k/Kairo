// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe`: see `kairo_engine::cli`'s usage text. A Windows program with no console
//! window, which would show up over a game. Elsewhere it builds to a stub that says it is Windows
//! only.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

use std::process::ExitCode;

use kairo_engine::cli::{self, Command, exit};

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|a| a.into_string().ok());
    let Some(args) = args.collect::<Option<Vec<String>>>() else {
        eprintln!(
            "kairo-engine: an argument isn't valid Unicode\n{}",
            cli::USAGE
        );
        return ExitCode::from(exit::USAGE);
    };
    match cli::parse(&args) {
        Ok(Command::Version) => {
            println!("kairo-engine {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Help) => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(command) => ExitCode::from(run(&command)),
        Err(message) => {
            eprintln!("kairo-engine: {message}");
            ExitCode::from(exit::USAGE)
        }
    }
}

#[cfg(windows)]
fn run(command: &Command) -> u8 {
    match command {
        Command::Record(config) => kairo_engine::recorder::run(config),
        Command::Probe(setup) => kairo_engine::probe::run(setup),
        Command::Version | Command::Help => exit::OK,
    }
}

#[cfg(not(windows))]
fn run(_command: &Command) -> u8 {
    eprintln!("kairo-engine is Windows only");
    exit::FAILED
}
