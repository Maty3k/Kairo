// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-wgc-probe.exe`: see `kairo_capture::cli`'s usage text. A Windows program with no
//! console window, which would show up in the capture: `\\Kairo\\Run` jobs start it, and
//! `kairo-devrun` keeps its standard output and error as the job's logs. Elsewhere it builds to a
//! stub that says it is Windows only.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
#![deny(unsafe_code)]

use std::process::ExitCode;

use kairo_capture::cli::{self, Command, exit};

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|a| a.into_string().ok());
    let Some(args) = args.collect::<Option<Vec<String>>>() else {
        eprintln!(
            "kairo-wgc-probe: an argument isn't valid Unicode\n{}",
            cli::USAGE
        );
        return ExitCode::from(exit::USAGE);
    };
    match cli::parse(&args) {
        Ok(Command::Version) => {
            println!("kairo-wgc-probe {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Help) => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(command) => ExitCode::from(run(&command)),
        Err(message) => {
            eprintln!("kairo-wgc-probe: {message}");
            ExitCode::from(exit::USAGE)
        }
    }
}

#[cfg(windows)]
fn run(command: &Command) -> u8 {
    kairo_capture::probe::run(command)
}

#[cfg(not(windows))]
fn run(_command: &Command) -> u8 {
    eprintln!("kairo-wgc-probe is Windows only");
    exit::DEVICE
}
