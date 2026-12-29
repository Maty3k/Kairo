// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe`'s command line, in `kairo-wgc-probe.exe`'s style. It stands in for the
//! settings, which come later (docs/PLAN.md, M4 to M6).

use std::path::PathBuf;

use kairo_core::layout::Layout;
use kairo_core::ring::MAX_CLIP_SECONDS;
use kairo_encode::settings::{Encoder, Frames};

pub use kairo_capture::cli::Device;

/// The usage text.
pub const USAGE: &str =
    "usage: kairo-engine [--window <HWND> | --monitor <monitorDevicePath> | --front] [--keep S]
                    [--out FOLDER] [--encoder amf|mf] [--frames textures|memory]
                    [--device monitor|software]
       kairo-engine --probe [--out FOLDER] [--encoder amf|mf] [--frames textures|memory]
                    [--device monitor|software]
       kairo-engine --version | --help
Records a window or a monitor, with the game's sound and the microphone, and keeps the last S
seconds in memory (1 to 300, default 120). Alt+F8 saves the last 30 as a clip, and kairo-cli save as
many as it is asked for, in FOLDER (default C:\\kairo\\logs\\clips). --front, the default, takes the
window that fills its screen. --monitor takes the monitor's device path (pc harness displays lists
them). --encoder is AMD's (amf, the default) or Windows' own (mf). --frames says whether the
pictures stay on the graphics card (textures, the default) or go through memory. --device software
uses Windows' software renderer instead of the monitor's graphics card; it is never used unasked.
--probe records nothing: it prints what this PC can do with these settings, as JSON, and writes ten
seconds of the test pattern to FOLDER.
Exit codes: 0 ok, 1 failed, 2 usage, 3 window or monitor not found, 4 graphics card or encoder.";

/// Exit codes, `kairo-wgc-probe.exe`'s where they mean the same.
pub mod exit {
    /// Ran to the end.
    pub const OK: u8 = 0;
    /// Something else failed.
    pub const FAILED: u8 = 1;
    /// A bad command line.
    pub const USAGE: u8 = 2;
    /// The window or monitor isn't there.
    pub const TARGET: u8 = 3;
    /// The graphics card or the encoder can't be used.
    pub const DEVICE: u8 = 4;
}

/// The longest clip without `--keep`: the longer of the two default keys' (docs/PLAN.md §2.8).
const KEEP_SECONDS: u32 = 120;

/// What to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The window with this handle.
    Window(isize),
    /// The monitor with this `monitorDevicePath`.
    Monitor(String),
    /// The window that fills its screen and stays in front.
    Front,
}

/// What recording and `--probe` share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    /// The folder for the clips.
    pub out: PathBuf,
    /// The picture's encoder.
    pub encoder: Encoder,
    /// Where its pictures are.
    pub frames: Frames,
    /// The graphics card.
    pub device: Device,
}

/// What recording was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordConfig {
    /// The window or monitor.
    pub target: Target,
    /// The longest clip that can be saved.
    pub keep_seconds: u32,
    /// The rest.
    pub setup: Setup,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Record.
    Record(RecordConfig),
    /// `--probe`.
    Probe(Setup),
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
        [flag, rest @ ..] if flag == "--probe" => match options(rest)? {
            (None, None, setup) => Ok(Command::Probe(setup)),
            _ => Err(format!("--probe records nothing\n{USAGE}")),
        },
        _ => {
            let (target, keep_seconds, setup) = options(args)?;
            Ok(Command::Record(RecordConfig {
                target: target.unwrap_or(Target::Front),
                keep_seconds: keep_seconds.unwrap_or(KEEP_SECONDS),
                setup,
            }))
        }
    }
}

/// The target and the length, if they are given, and the rest.
fn options(args: &[String]) -> Result<(Option<Target>, Option<u32>, Setup), String> {
    let (mut target, mut keep, mut out) = (None, None, None);
    let (mut encoder, mut frames, mut device) = (None, None, None);
    let mut words = args.iter();
    while let Some(flag) = words.next() {
        let mut value = |seen: bool| {
            if seen {
                return Err(format!("{flag} is given twice\n{USAGE}"));
            }
            let value = words
                .next()
                .filter(|v| !v.is_empty() && !v.starts_with("--"));
            value.ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        let takes = |what: &str| format!("{flag} takes {what}\n{USAGE}");
        match flag.as_str() {
            "--window" | "--monitor" | "--front" if target.is_some() => {
                return Err(format!(
                    "give one of --window, --monitor and --front\n{USAGE}"
                ));
            }
            "--window" => {
                let hwnd = value(false)?.parse().ok().filter(|hwnd| *hwnd > 0);
                let hwnd = hwnd.ok_or_else(|| takes("a window handle, as a number"))?;
                target = Some(Target::Window(hwnd));
            }
            "--monitor" => target = Some(Target::Monitor(value(false)?.clone())),
            "--front" => target = Some(Target::Front),
            "--keep" => {
                let seconds = value(keep.is_some())?.parse().ok();
                let seconds = seconds.filter(|s| (1..=MAX_CLIP_SECONDS).contains(s));
                keep = Some(seconds.ok_or_else(|| takes("1 to 300"))?);
            }
            "--out" => out = Some(PathBuf::from(value(out.is_some())?)),
            "--encoder" => {
                encoder = Some(match value(encoder.is_some())?.as_str() {
                    "amf" => Encoder::Amf,
                    "mf" => Encoder::MediaFoundation,
                    _ => return Err(takes("amf or mf")),
                });
            }
            "--frames" => {
                frames = Some(match value(frames.is_some())?.as_str() {
                    "textures" => Frames::Textures,
                    "memory" => Frames::Memory,
                    _ => return Err(takes("textures or memory")),
                });
            }
            "--device" => {
                device = Some(match value(device.is_some())?.as_str() {
                    "monitor" => Device::Monitor,
                    "software" => Device::Software,
                    _ => return Err(takes("monitor or software")),
                });
            }
            _ => return Err(format!("unknown argument\n{USAGE}")),
        }
    }
    let setup = Setup {
        out: out.unwrap_or_else(clips_folder),
        encoder: encoder.unwrap_or(Encoder::Amf),
        frames: frames.unwrap_or(Frames::Textures),
        device: device.unwrap_or(Device::Monitor),
    };
    Ok((target, keep, setup))
}

/// The clips' folder without `--out`. It is in `logs` because the account that runs the engine may
/// write there and not beside it (`Initialize-KairoTree` in tools/pc/bootstrap.ps1).
fn clips_folder() -> PathBuf {
    PathBuf::from(format!(r"{}\clips", Layout::default().logs_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Command, String> {
        parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>())
    }

    fn defaults() -> Setup {
        Setup {
            out: PathBuf::from(r"C:\kairo\logs\clips"),
            encoder: Encoder::Amf,
            frames: Frames::Textures,
            device: Device::Monitor,
        }
    }

    #[test]
    fn everything_has_a_default() {
        let config = RecordConfig {
            target: Target::Front,
            keep_seconds: 120,
            setup: defaults(),
        };
        assert_eq!(parse(&[]), Ok(Command::Record(config)));
        assert_eq!(parse_line("--probe"), Ok(Command::Probe(defaults())));
        assert!(USAGE.contains(r"(default C:\kairo\logs\clips)"));
    }

    #[test]
    fn everything_can_be_given() {
        let setup = Setup {
            out: PathBuf::from("clips"),
            encoder: Encoder::MediaFoundation,
            frames: Frames::Memory,
            device: Device::Software,
        };
        let rest = "--out clips --encoder mf --frames memory --device software";
        for (flags, target) in [
            ("--window 132456", Target::Window(132_456)),
            (
                r"--monitor \\?\DISPLAY#X",
                Target::Monitor(r"\\?\DISPLAY#X".to_owned()),
            ),
            ("--front", Target::Front),
        ] {
            let config = RecordConfig {
                target,
                keep_seconds: 300,
                setup: setup.clone(),
            };
            let parsed = parse_line(&format!("{flags} --keep 300 {rest}"));
            assert_eq!(parsed, Ok(Command::Record(config)));
        }
        let parsed = parse_line(&format!("--probe {rest}"));
        assert_eq!(parsed, Ok(Command::Probe(setup)));
        let same = parse_line("--encoder amf --frames textures --device monitor");
        assert_eq!(same, parse(&[]));
    }

    #[test]
    fn the_other_commands() {
        for (flag, command) in [
            ("--version", Command::Version),
            ("-V", Command::Version),
            ("--help", Command::Help),
            ("-h", Command::Help),
        ] {
            assert_eq!(parse_line(flag), Ok(command));
        }
    }

    /// `pc run record`, for the owner's own try in a game.
    #[test]
    fn the_owner_s_try_records_what_is_in_front_and_nothing_they_do_stops_it() {
        let job = include_str!("../../../tools/mac/jobs/record.json");
        let job = kairo_core::job::parse_job(job.as_bytes()).unwrap();
        assert_eq!(job.id, "record");
        assert_eq!(job.cmd[0], r"C:\kairo\bin\current\kairo-engine.exe");
        assert_eq!(parse(&job.cmd[1..]), parse(&[]));
        assert!(!job.abort_on_input && job.game_stops_off_owner_present);
        // An evening without a second start: the Mac that would give it may be asleep by then.
        assert_eq!(job.max_seconds, 6 * 3_600);
    }

    /// A refused command line says how to use the program and repeats no value: one can hold a
    /// folder.
    #[test]
    fn a_bad_command_line_shows_the_usage_and_none_of_its_values() {
        for line in [
            "",
            "record",
            "--window",
            "--window 0",
            "--window -5",
            "--window secret",
            "--window --front",
            "--window 5 --window 5",
            "--window 5 --monitor secret",
            "--monitor",
            "--front --front",
            "--keep",
            "--keep 0",
            "--keep 301",
            "--keep secret",
            "--keep 30 --keep 30",
            "--out",
            "--out secret --out secret",
            "--encoder secret",
            "--encoder mf --encoder mf",
            "--frames secret",
            "--device secret",
            "--front secret",
            "--front --probe",
            "--probe --front",
            "--probe --keep 30",
            "--probe --probe",
            "--version secret",
        ] {
            let error = parse_line(line).unwrap_err();
            assert!(
                error.ends_with(USAGE) && !error.contains("secret"),
                "{line}"
            );
        }
    }

    #[test]
    fn the_help_names_every_exit_code() {
        for (code, says) in [
            (exit::OK, "0 ok"),
            (exit::FAILED, "1 failed"),
            (exit::USAGE, "2 usage"),
            (exit::TARGET, "3 window or monitor"),
            (exit::DEVICE, "4 graphics card"),
        ] {
            assert!(says.starts_with(&code.to_string()) && USAGE.contains(says));
        }
    }
}
