// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-hotkey-probe`'s command line and exit codes, in the testbed's style: a mode first,
//! each flag at most once, a flag that would do nothing refused, and never exit 1, which is
//! `kairo-devrun`'s stop (`kairo_core::job::ABORT_EXIT_CODE`).

use kairo_core::job::MAX_JOB_SECONDS;

/// The usage text.
pub const USAGE: &str = "usage: kairo-hotkey-probe check
       kairo-hotkey-probe watch --seconds N [--stop-on-stdin-eof]
       kairo-hotkey-probe --version | --help
check registers Kairo's default hotkeys (Alt+F8, Alt+Shift+F8 and Alt+F6) on a message-only
window and reports each one's status, reads AMD's hotkeys (HKLM\\SOFTWARE\\AMD\\DVR,
HKCU\\Software\\AMD\\DVR and HKCU\\Software\\AMD\\CN, for reading only) and reports any on a
default chord, then exits. watch does the same, then keeps the hotkeys for N seconds (1 to
86400) and logs every press of them and of the mouse side buttons (polled every 8 ms) with its
QPC time and the foreground window's elevation; with --stop-on-stdin-eof it also ends when its
standard input does. The output is one JSON object per line on standard output, and it names no
window, process, file or person.
Exit codes: 0 ok, 2 usage, 3 a clash (a default chord in use or reserved, or one of AMD's
hotkeys on one), 4 the probe failed (its window, a registration refused otherwise, or its
timer), 5 AMD's hotkeys couldn't be judged (a key unreadable, none holding a hotkey, or a
value in an unknown form).";

/// Exit codes. When several apply, the first in this order wins: failed, clash, AMD unknown.
pub mod exit {
    /// Every default chord registered and none of AMD's hotkeys on one (or none of AMD's keys
    /// there); a watch ran to its end.
    pub const OK: u8 = 0;
    /// A bad command line.
    pub const USAGE: u8 = 2;
    /// A default chord is in use or reserved, or one of AMD's hotkeys is on it.
    pub const CLASH: u8 = 3;
    /// The probe failed: its window, a registration refused for another reason, or the watch's
    /// timer or wait.
    pub const FAILED: u8 = 4;
    /// AMD's hotkeys couldn't be judged: a key couldn't be read, they hold no hotkey, or one
    /// isn't in a form the probe reads, so a clash can't be ruled out.
    pub const AMD_UNKNOWN: u8 = 5;
}

/// The longest watch: a day, `kairo-devrun`'s longest job.
pub const MAX_SECONDS: u32 = MAX_JOB_SECONDS as u32;
const _: () = assert!(MAX_JOB_SECONDS <= u32::MAX as u64);

/// What `watch` was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watch {
    /// How long to keep the hotkeys and log presses.
    pub seconds: u32,
    /// Also stop at EOF on standard input (`kairo-devrun` gives a job a NUL input, which ends
    /// at once, so a job started straight from it leaves this off).
    pub stop_on_stdin_eof: bool,
}

/// What the command line asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// `check`.
    Check,
    /// `watch`.
    Watch(Watch),
    /// `--version`.
    Version,
    /// `--help`.
    Help,
}

/// Parses the arguments, without the program name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let rest = match args {
        [flag] if flag == "--version" || flag == "-V" => return Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => return Ok(Command::Help),
        [mode, rest @ ..] if mode == "check" => {
            return match rest {
                [] => Ok(Command::Check),
                _ => Err(format!("check takes no arguments\n{USAGE}")),
            };
        }
        [mode, rest @ ..] if mode == "watch" => rest,
        _ => return Err(format!("the mode comes first: check or watch\n{USAGE}")),
    };
    let mut seconds = None;
    let mut stop_on_stdin_eof = false;
    let mut words = rest.iter();
    while let Some(flag) = words.next() {
        match flag.as_str() {
            "--seconds" => {
                if seconds.is_some() {
                    return Err(format!("{flag} is given twice\n{USAGE}"));
                }
                let value = words
                    .next()
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
                let n = value
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_SECONDS).contains(n))
                    .ok_or_else(|| {
                        format!("{flag} takes a whole number from 1 to {MAX_SECONDS}\n{USAGE}")
                    })?;
                seconds = Some(n);
            }
            "--stop-on-stdin-eof" => {
                if stop_on_stdin_eof {
                    return Err(format!("{flag} is given twice\n{USAGE}"));
                }
                stop_on_stdin_eof = true;
            }
            _ => return Err(format!("unknown argument\n{USAGE}")),
        }
    }
    let Some(seconds) = seconds else {
        return Err(format!("watch needs --seconds N\n{USAGE}"));
    };
    Ok(Command::Watch(Watch {
        seconds,
        stop_on_stdin_eof,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn modes_and_flags() {
        assert_eq!(parse(&args("check")), Ok(Command::Check));
        assert_eq!(
            parse(&args("watch --seconds 600")),
            Ok(Command::Watch(Watch {
                seconds: 600,
                stop_on_stdin_eof: false,
            }))
        );
        assert_eq!(
            parse(&args("watch --stop-on-stdin-eof --seconds 1")),
            Ok(Command::Watch(Watch {
                seconds: 1,
                stop_on_stdin_eof: true,
            }))
        );
        assert_eq!(
            parse(&args("watch --seconds 86400")),
            Ok(Command::Watch(Watch {
                seconds: MAX_SECONDS,
                stop_on_stdin_eof: false,
            }))
        );
        assert_eq!(u64::from(MAX_SECONDS), MAX_JOB_SECONDS);
        for (line, command) in [
            ("--version", Command::Version),
            ("-V", Command::Version),
            ("--help", Command::Help),
            ("-h", Command::Help),
        ] {
            assert_eq!(parse(&args(line)), Ok(command), "{line}");
        }
    }

    /// `pc run hotkey-check` and `pc run hotkey-watch`.
    #[test]
    fn the_job_presets_start_a_check_and_ten_minutes_of_watching() {
        let preset = |text: &str| {
            let job = kairo_core::job::parse_job(text.as_bytes()).unwrap();
            let command = parse(&job.cmd[1..]).unwrap();
            assert_eq!(
                job.cmd[0],
                "C:\\kairo\\bin\\current\\kairo-hotkey-probe.exe"
            );
            (job, command)
        };
        let (check, command) = preset(include_str!("../../../../tools/mac/jobs/hotkey-check.json"));
        assert_eq!(command, Command::Check);
        assert!(check.abort_on_input && !check.game_stops_off_owner_present);
        // SP5's presses are the owner's, in a game. The probe ends before the job's time does.
        let (watch, command) = preset(include_str!("../../../../tools/mac/jobs/hotkey-watch.json"));
        let seconds = 600;
        let stop_on_stdin_eof = false;
        assert_eq!(
            command,
            Command::Watch(Watch {
                seconds,
                stop_on_stdin_eof
            })
        );
        assert!(!watch.abort_on_input && watch.game_stops_off_owner_present);
        assert!(watch.max_seconds > u64::from(seconds));
    }

    #[test]
    fn refuses_what_it_cant_do() {
        for line in [
            "",
            "listen",
            "Check",
            "--seconds 5 watch",
            "--version --help",
            "check --seconds 5",
            "check --stop-on-stdin-eof",
            "check extra",
            "watch",
            "watch --stop-on-stdin-eof",
            "watch --seconds",
            "watch --seconds --stop-on-stdin-eof",
            "watch --seconds 0",
            "watch --seconds 86401",
            "watch --seconds -1",
            "watch --seconds 1.5",
            "watch --seconds ten",
            "watch --seconds 5 --seconds 6",
            "watch --seconds 5 --stop-on-stdin-eof --stop-on-stdin-eof",
            "watch --seconds 5 --log x.log",
            "watch --seconds 5 extra",
        ] {
            let message = parse(&args(line)).unwrap_err();
            assert!(
                message.contains("usage: kairo-hotkey-probe"),
                "{line}: {message}"
            );
        }
    }

    #[test]
    fn exit_codes_never_use_devruns_stop() {
        let codes = [
            exit::OK,
            exit::USAGE,
            exit::CLASH,
            exit::FAILED,
            exit::AMD_UNKNOWN,
        ];
        assert!(
            !codes
                .iter()
                .any(|&c| u32::from(c) == kairo_core::job::ABORT_EXIT_CODE)
        );
        for (i, code) in codes.iter().enumerate() {
            assert!(!codes[i + 1..].contains(code));
            assert!(USAGE.contains(&format!("{code} ")), "{code}");
        }
    }
}
