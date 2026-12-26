// SPDX-License-Identifier: GPL-3.0-or-later
//! How the harness starts `testbed.exe` (docs/research/16-verify-testbed/README.md §4.10–4.11,
//! §8.3 phase 1): its command line, for `run` and for `probe`. The OLED's two limits are kept here,
//! where every start passes. Pure, and tested against the testbed's own parser; `testbed_run` starts
//! it on Windows.

/// The longest the OLED shows it (CLAUDE.md, M1:43).
pub const OLED_SECONDS_MAX: u32 = 600;

/// What the testbed shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    /// Pattern v1, never on the OLED: its barcodes and flash sit at fixed places.
    Full {
        /// A quiet beep at each flash.
        beep: bool,
    },
    /// Moving content alone, without a sound: the only picture the OLED shows (README §4.11).
    Motion,
}

/// What to start the testbed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start<'a> {
    /// The monitor's `monitorDevicePath`.
    pub monitor: &'a str,
    /// The monitor is the OLED: it gets [`Picture::Motion`] for at most [`OLED_SECONDS_MAX`],
    /// whatever the rest says.
    pub oled: bool,
    /// What it shows.
    pub picture: Picture,
    /// Its frames per second.
    pub fps: u32,
    /// How long it runs, unless it is stopped first.
    pub seconds: u32,
    /// The run's tag, 0 to 127, in its log.
    pub run_tag: u8,
}

/// Its arguments: borderless and topmost, its log and ready file in the folder it starts in, and
/// an end when its standard input closes.
pub fn args(start: &Start<'_>) -> Vec<String> {
    let (pattern, beep) = match start.picture {
        Picture::Full { beep } if !start.oled => ("full", beep),
        _ => ("motion", false),
    };
    let longest = if start.oled {
        OLED_SECONDS_MAX
    } else {
        u32::MAX
    };
    [
        "--monitor",
        start.monitor,
        "--mode",
        "borderless",
        "--topmost",
        "--pattern",
        pattern,
        "--fps",
        &start.fps.to_string(),
        "--seconds",
        &start.seconds.min(longest).to_string(),
        "--stop-on-stdin-eof",
        "--run-tag",
        &start.run_tag.to_string(),
        "--log",
        "testbed.log",
        "--ready",
        "ready.json",
        "--beep",
        if beep { "on" } else { "off" },
    ]
    .map(str::to_owned)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::testbed_log::{Mode, Pace};
    use kairo_core::testsig::{Load, Pattern};
    use kairo_testbed::cli::{Command, Config, Hdr};

    fn start(picture: Picture) -> Start<'static> {
        Start {
            monitor: "\\\\?\\DISPLAY#X 1",
            oled: false,
            picture,
            fps: 180,
            seconds: 720,
            run_tag: 17,
        }
    }

    /// The testbed's own reading of the arguments.
    fn config(start: &Start<'_>) -> Config {
        match kairo_testbed::cli::parse(&args(start)) {
            Ok(Command::Run(config)) => *config,
            other => panic!("the testbed refuses its command line: {other:?}"),
        }
    }

    #[test]
    fn the_testbed_takes_the_command_line() {
        let c = config(&start(Picture::Full { beep: true }));
        assert_eq!(
            c.monitor, "\\\\?\\DISPLAY#X 1",
            "one word, whatever it holds"
        );
        assert_eq!((c.mode, c.pace), (Mode::Borderless, Pace::Vsync));
        assert!(c.topmost && !c.activate && c.stop_on_stdin_eof);
        assert_eq!((c.fps, c.seconds, c.run_tag), (Some(180), 720, Some(17)));
        assert_eq!(
            (c.pattern, c.load, c.beep),
            (Pattern::Full, Load::Scroll, true)
        );
        assert_eq!((c.hdr, c.hdr_patches), (Hdr::Auto, false));
        assert_eq!(c.log.as_deref(), Some("testbed.log".as_ref()));
        assert_eq!(c.ready.as_deref(), Some("ready.json".as_ref()));
        assert!(!config(&start(Picture::Full { beep: false })).beep);
        let c = config(&start(Picture::Motion));
        assert_eq!(
            (c.pattern, c.beep, c.seconds),
            (Pattern::Motion, false, 720)
        );
    }

    /// Moving content for 10 minutes at most: no barcode, no flash, no sound.
    #[test]
    fn the_oled_gets_nothing_but_motion_for_ten_minutes_at_most() {
        for picture in [Picture::Full { beep: true }, Picture::Motion] {
            for seconds in [1, 180, 599, 600, 601, 720, 86_400] {
                let c = config(&Start {
                    oled: true,
                    seconds,
                    ..start(picture)
                });
                assert_eq!((c.pattern, c.beep), (Pattern::Motion, false));
                assert_eq!((c.load, c.hdr_patches), (Load::Scroll, false));
                assert_eq!(c.seconds, seconds.min(600));
            }
        }
    }
}
