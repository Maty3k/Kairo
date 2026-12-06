// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-hotkey-probe.exe`, M1's `hotkey-probe` (docs/milestones/M1.md, Programs and Formats;
//! the library's `hotkey` module holds the work). A console program with no window of its own:
//! a hidden `\Kairo\Run` job starts it with no console window and keeps its standard output as
//! the job's `.out.log`, and run by hand it prints to the terminal. Elsewhere it builds to a
//! stub that says it is Windows only.

#![deny(unsafe_code)]

use std::process::ExitCode;

use kairo_probes::hotkey::cli::{self, Command, exit};

fn main() -> ExitCode {
    let Some(args) = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect::<Option<Vec<String>>>()
    else {
        eprintln!(
            "kairo-hotkey-probe: an argument isn't valid Unicode\n{}",
            cli::USAGE
        );
        return ExitCode::from(exit::USAGE);
    };
    match cli::parse(&args) {
        Ok(Command::Version) => {
            println!("kairo-hotkey-probe {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Help) => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::Check) => ExitCode::from(check()),
        Ok(Command::Watch(watch)) => ExitCode::from(run_watch(&watch)),
        Err(message) => {
            eprintln!("kairo-hotkey-probe: {message}");
            ExitCode::from(exit::USAGE)
        }
    }
}

#[cfg(windows)]
fn check() -> u8 {
    kairo_probes::hotkey::run::check()
}

#[cfg(windows)]
fn run_watch(watch: &cli::Watch) -> u8 {
    kairo_probes::hotkey::run::watch(watch)
}

#[cfg(not(windows))]
fn check() -> u8 {
    windows_only()
}

#[cfg(not(windows))]
fn run_watch(_watch: &cli::Watch) -> u8 {
    windows_only()
}

#[cfg(not(windows))]
fn windows_only() -> u8 {
    eprintln!("kairo-hotkey-probe is Windows only");
    exit::FAILED
}
