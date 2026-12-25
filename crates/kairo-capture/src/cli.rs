// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-wgc-probe.exe`'s command line, in `testbed.exe`'s style
//! (docs/research/16-verify-testbed/README.md §4.10).

use std::path::PathBuf;

use kairo_core::timeline::FrameRate;

use crate::interval::Interval;

/// The usage text.
pub const USAGE: &str =
    "usage: kairo-wgc-probe trace (--monitor <monitorDevicePath> | --window <HWND>) [--seconds S]
                       [--fps 30|60|120] [--interval rule|default|MS] [--device monitor|software]
                       [--trace FILE] [--stop-on-stdin-eof]
       kairo-wgc-probe caps
       kairo-wgc-probe --version | --help
trace captures a monitor or a window with Windows.Graphics.Capture, runs Kairo's frame pacer on
it, and prints a summary as JSON; --trace also writes each frame's times to FILE, which must not
exist yet. caps prints what this PC's Windows, adapters and monitors can do. Both print facts
about the PC, on standard output only. Both ask Windows once for capture without a border, which
can show a Windows prompt; nobody has to answer it.
--monitor takes the monitor's device path (pc harness displays lists them); there is no default
screen. --seconds is 1 to 3600 (default 60), --fps the output frame rate (default 60). --interval
is the shortest time between two frames: Kairo's rule for the monitor (the default), Windows' own
default, or 0 to 1000 ms. --device software uses Windows' software renderer instead of the
monitor's graphics card; it is never used unasked.
Exit codes: 0 ok, 1 no new frame for 3 s or more (possibly frozen), 2 usage or the trace file,
3 monitor or window not found or gone, 4 device or capture failed, or the time limit.";

/// Exit codes, the testbed's where they mean the same.
pub mod exit {
    /// Ran to the end.
    pub const OK: u8 = 0;
    /// Ran to the end, but no usable frame came for 3 s or more.
    pub const FROZEN: u8 = 1;
    /// A bad command line, or a trace file that can't be made or written.
    pub const USAGE: u8 = 2;
    /// The monitor or window isn't there, or went away.
    pub const TARGET: u8 = 3;
    /// The device or the capture failed, or the time limit ended the run.
    pub const DEVICE: u8 = 4;
}

/// What to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// The monitor with this `monitorDevicePath`.
    Monitor(String),
    /// The window with this handle.
    Window(isize),
}

/// Which device to capture on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// The adapter that drives the monitor.
    Monitor,
    /// Windows' software renderer.
    Software,
}

/// What `trace` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceConfig {
    /// The monitor or window.
    pub pick: Pick,
    /// How long to capture.
    pub seconds: u32,
    /// The output frame rate.
    pub rate: FrameRate,
    /// `MinUpdateInterval`.
    pub interval: Interval,
    /// The device.
    pub device: Device,
    /// The trace file.
    pub trace: Option<PathBuf>,
    /// Stop at EOF on standard input.
    pub stop_on_stdin_eof: bool,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `trace`.
    Trace(TraceConfig),
    /// `caps`.
    Caps,
    /// `--version`.
    Version,
    /// `--help`.
    Help,
}

/// Parses the arguments, without the program name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    match args {
        [flag] if flag == "--version" || flag == "-V" => Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => Ok(Command::Help),
        [mode, rest @ ..] if mode == "trace" => parse_trace(rest),
        [mode] if mode == "caps" => Ok(Command::Caps),
        _ => Err(format!("give trace or caps\n{USAGE}")),
    }
}

fn parse_trace(args: &[String]) -> Result<Command, String> {
    let (mut pick, mut seconds, mut rate, mut interval) = (None, None, None, None);
    let (mut on, mut trace, mut stop_on_stdin_eof) = (None, None, false);
    let mut words = args.iter();
    while let Some(flag) = words.next() {
        let mut value = |seen: bool| {
            if seen {
                return Err(format!("{flag} is given twice\n{USAGE}"));
            }
            words
                .next()
                .filter(|v| !v.is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--monitor" | "--window" if pick.is_some() => {
                return Err(format!("give one --monitor or one --window\n{USAGE}"));
            }
            "--monitor" => pick = Some(Pick::Monitor(value(false)?.clone())),
            "--window" => pick = Some(Pick::Window(window(value(false)?)?)),
            "--seconds" => {
                let given = value(seconds.is_some())?.parse().ok();
                let valid = given.filter(|s| (1..=3_600).contains(s));
                seconds = Some(valid.ok_or_else(|| format!("{flag} takes 1 to 3600\n{USAGE}"))?);
            }
            "--fps" => {
                let given = value(rate.is_some())?.parse::<u32>().ok();
                let valid = given.and_then(|fps| FrameRate::try_from(fps).ok());
                rate = Some(valid.ok_or_else(|| format!("{flag} takes 30, 60 or 120\n{USAGE}"))?);
            }
            "--interval" => interval = Some(self::interval(value(interval.is_some())?)?),
            "--device" => on = Some(device(value(on.is_some())?)?),
            "--trace" => trace = Some(PathBuf::from(value(trace.is_some())?)),
            "--stop-on-stdin-eof" if !stop_on_stdin_eof => stop_on_stdin_eof = true,
            _ => return Err(format!("unknown or repeated argument\n{USAGE}")),
        }
    }
    let Some(pick) = pick else {
        return Err(format!(
            "--monitor or --window is required: there is no default screen\n{USAGE}"
        ));
    };
    Ok(Command::Trace(TraceConfig {
        pick,
        seconds: seconds.unwrap_or(60),
        rate: rate.unwrap_or(FrameRate::Fps60),
        interval: interval.unwrap_or(Interval::Rule),
        device: on.unwrap_or(Device::Monitor),
        trace,
        stop_on_stdin_eof,
    }))
}

fn window(text: &str) -> Result<isize, String> {
    let hwnd = text.parse().ok().filter(|hwnd| *hwnd > 0);
    hwnd.ok_or_else(|| format!("--window takes a window handle, as a number\n{USAGE}"))
}

fn interval(text: &str) -> Result<Interval, String> {
    match text {
        "rule" => Ok(Interval::Rule),
        "default" => Ok(Interval::OsDefault),
        ms => {
            let ms = ms
                .parse::<f64>()
                .ok()
                .filter(|ms| (0.0..=1_000.0).contains(ms));
            ms.map(|ms| Interval::Hns((ms * 10_000.0).round() as i64))
                .ok_or_else(|| format!("--interval takes rule, default or 0 to 1000 ms\n{USAGE}"))
        }
    }
}

fn device(text: &str) -> Result<Device, String> {
    match text {
        "monitor" => Ok(Device::Monitor),
        "software" => Ok(Device::Software),
        _ => Err(format!("--device takes monitor or software\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Command, String> {
        parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn a_trace_has_defaults_for_all_but_its_target() {
        let config = TraceConfig {
            pick: Pick::Monitor(r"\\?\DISPLAY#X".to_owned()),
            seconds: 60,
            rate: FrameRate::Fps60,
            interval: Interval::Rule,
            device: Device::Monitor,
            trace: None,
            stop_on_stdin_eof: false,
        };
        let parsed = parse_line(r"trace --monitor \\?\DISPLAY#X");
        assert_eq!(parsed, Ok(Command::Trace(config)));
        let all = parse_line(
            "trace --window 132456 --seconds 3600 --fps 120 --interval 8.3333 --device software \
             --trace t.trace --stop-on-stdin-eof",
        );
        let config = TraceConfig {
            pick: Pick::Window(132_456),
            seconds: 3_600,
            rate: FrameRate::Fps120,
            interval: Interval::Hns(83_333),
            device: Device::Software,
            trace: Some(PathBuf::from("t.trace")),
            stop_on_stdin_eof: true,
        };
        assert_eq!(all, Ok(Command::Trace(config)));
    }

    #[test]
    fn the_other_commands() {
        assert_eq!(parse_line("caps"), Ok(Command::Caps));
        for (flag, command) in [
            ("--version", Command::Version),
            ("-V", Command::Version),
            ("--help", Command::Help),
            ("-h", Command::Help),
        ] {
            assert_eq!(parse_line(flag), Ok(command));
        }
    }

    #[test]
    fn intervals() {
        for (text, interval) in [
            ("rule", Interval::Rule),
            ("default", Interval::OsDefault),
            ("0", Interval::Hns(0)),
            ("16", Interval::Hns(160_000)),
            ("1000", Interval::Hns(10_000_000)),
        ] {
            assert_eq!(super::interval(text), Ok(interval));
        }
    }

    /// A refused command line says how to use the program and repeats no value: one can hold a
    /// folder.
    #[test]
    fn a_bad_command_line_shows_the_usage_and_none_of_its_values() {
        for line in [
            "",
            "watch",
            "caps secret",
            "trace",
            "trace --seconds 5",
            "trace --monitor",
            "trace --monitor --window 5",
            "trace --monitor secret --window 5",
            "trace --monitor secret --monitor secret",
            "trace --window 0",
            "trace --window -5",
            "trace --window secret",
            "trace --window 5 --seconds 0",
            "trace --window 5 --seconds 3601",
            "trace --window 5 --seconds 5 --seconds 5",
            "trace --window 5 --fps 144",
            "trace --window 5 --interval secret",
            "trace --window 5 --interval -1",
            "trace --window 5 --interval NaN",
            "trace --window 5 --interval 1001",
            "trace --window 5 --device secret",
            "trace --window 5 --trace",
            "trace --window 5 --trace secret --trace secret",
            "trace --window 5 --stop-on-stdin-eof --stop-on-stdin-eof",
            "trace --window 5 secret",
        ] {
            let error = parse_line(line).unwrap_err();
            assert!(
                error.ends_with(USAGE) && !error.contains("secret"),
                "{line}"
            );
        }
    }

    #[test]
    fn the_help_names_every_exit_code_and_the_consent_prompt() {
        assert!(USAGE.contains("Windows prompt"));
        for (code, says) in [
            (exit::OK, "0 ok"),
            (exit::FROZEN, "1 no new frame"),
            (exit::USAGE, "2 usage"),
            (exit::TARGET, "3 monitor or window"),
            (exit::DEVICE, "4 device"),
        ] {
            assert!(says.starts_with(&code.to_string()) && USAGE.contains(says));
        }
    }
}
