// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-harness`'s command line (docs/research/16-verify-testbed/README.md §7.5, §8.2, §8.7).

use std::path::PathBuf;

use crate::compare::{self, Asked, Encoder, Picture, Target};
use crate::{engine, probe, sweep};

/// The usage text.
pub const USAGE: &str =
    "usage: kairo-harness run --run-id harness-<yyyyMMdd-HHmmss> --monitor <monitorDevicePath>
           --seconds 5..60 --profile capture|smoke [--testbed-fps N] [--mode borderless]
           [--output 1920x1080@60|2560x1440@60] [--capture gfxcapture|ddagrab] [--capture-rate 90]
           [--loglevel debug|verbose] [--finishing h264_metadata] [--voice] [--oled]
       kairo-harness corpus --run-id corpus-<yyyyMMdd-HHmmss> --monitor <monitorDevicePath>
           [--presets 1080p60,1440p60] [--finishing h264_metadata] [--oled]
       kairo-harness probe --run-id probe-<yyyyMMdd-HHmmss> --monitor <monitorDevicePath>
           --seconds 1..600 [--oled] [-- [--fps 30|60|120] [--interval rule|default|MS]
           [--device monitor|software]]
       kairo-harness sweep --run-id sweep-<yyyyMMdd-HHmmss> --monitor <monitorDevicePath>
           --seconds 1..60 [--oled] [-- --device monitor|software]
       kairo-harness compare --run-id compare-<yyyyMMdd-HHmmss> --game NAME.exe
           [--target window|monitor] [--encoder h264_amf|h264_mf] [--seconds 5..60]
           [--picture game|test]
       kairo-harness engine --run-id engine-<yyyyMMdd-HHmmss> --monitor <monitorDevicePath>
           --microphone-agreed [--saves 1..20] [--every 5..60]
           [-- [--encoder amf|mf] [--frames textures|memory] [--device monitor|software]]
       kairo-harness displays --out FILE
       kairo-harness --version | --help
run starts the testbed on the monitor, records it with FFmpeg into AMF and has kairo-verify judge
the clip, all in the folder <logs>\\<run id>. --run-id is the job's own id. Only borderless runs
in this version. corpus has kairo-verify build gate 1's PC corpus with AMF on the adapter that
drives the monitor, then judge it, ffprobe cross-checking its parser, all in <logs>\\<run id>;
it shows nothing on any screen. --oled is refused by both: the OLED shows moving content only.
probe and sweep take it. probe shows the testbed's motion pattern, silently, has
kairo-wgc-probe trace when Windows.Graphics.Capture delivers the frames, replays that trace and
compares it with the probe's own summary, and keeps the probe's capability report, all in
<logs>\\<run id>; with --oled the pattern is gone after 600 s, warm-up included. What follows --
goes to kairo-wgc-probe. Without a steady second of the testbed's frames it traces all the same and
says so. sweep has it take one trace after the other of the same pattern, each at most --seconds
long and all of them within the 600 s, on any monitor: at Kairo's interval rule, at Windows'
default, at the intervals research 08 and 13 name, and of the testbed's window. It judges each by
the plan's gate for SP2 and prints a table and the cheapest interval that passes.
compare measures what recording costs in a game: once NAME.exe's window has been in front for 3 s, a
beep, then six recordings of its frame times by PresentMon, three of the game alone and three while
FFmpeg records it on the graphics card, then two beeps, all in <logs>\\<run id>. A run that is
disturbed is done again, twice at most in all. It refuses games with an anti-cheat. --picture test
records FFmpeg's own test picture, with h264_mf only: a rehearsal, on a PC whose graphics can't record
a game.
engine is M3's gate: it starts the testbed and, once that has run evenly for 30 s, has kairo-engine
record its window, with its sound and the microphone. Once 30 s are there, kairo-cli saves the last
30 s, --saves times (1 unless given), one every --every seconds (20 unless given). Then both programs
end, and kairo-verify --gate m3 judges each clip, all in <logs>\\<run id>. --microphone-agreed says that
the owner has agreed: every clip has the microphone, none leaves the PC, and each is deleted once it is
judged. The gate takes 20 saves at most 29 s apart, and no arguments after --, which go to kairo-engine.
It refuses while another kairo-engine runs.
Exit codes: 0 a report exists (whatever its verdict), 1 a step failed or timed out, 2 usage,
3 the PC refused (monitor, OLED, HDR, rate, disk, another FFmpeg or engine, display off, unsteady frames
in run or engine, a window over the testbed's with ddagrab, a missing program, compare's game not in
front, the PC locked at the end of engine's saves),
4 the encoder's read-back failed, or the testbed or the probe used another adapter than the monitor's,
5 internal.";

/// The verify profile the clip is judged by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Gate 2's: research 16 §6.5's `capture`.
    Capture,
    /// The 10 s smoke (§8.7): small stalls only warn.
    Smoke,
}

impl Profile {
    /// Its name on kairo-verify's command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Smoke => "smoke",
        }
    }
}

/// The clip's size: PLAN's Recommended (1080p60) or High (1440p60) preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// 1920×1080 at 60 fps.
    P1080,
    /// 2560×1440 at 60 fps.
    P1440,
}

impl Output {
    /// Both presets, in order.
    pub const PRESETS: [Output; 2] = [Output::P1080, Output::P1440];

    /// Width and height.
    pub fn size(self) -> (u32, u32) {
        match self {
            Self::P1080 => (1920, 1080),
            Self::P1440 => (2560, 1440),
        }
    }

    /// The output frame rate.
    pub fn fps(self) -> u32 {
        60
    }

    /// Its preset's name, as `kairo-verify corpus build --presets` takes it.
    pub fn preset(self) -> &'static str {
        match self {
            Self::P1080 => "1080p60",
            Self::P1440 => "1440p60",
        }
    }
}

/// `--presets`' value: `1080p60`, `1440p60` or both, separated by a comma, each at most once;
/// returned in order.
pub fn parse_presets(text: &str) -> Result<Vec<Output>, String> {
    let mut presets = Vec::new();
    for name in text.split(',') {
        let preset = Output::PRESETS
            .into_iter()
            .find(|p| p.preset() == name)
            .ok_or("--presets takes 1080p60, 1440p60 or both, separated by a comma")?;
        if presets.contains(&preset) {
            return Err(format!("--presets names {name} twice"));
        }
        presets.push(preset);
    }
    presets.sort_by_key(|p| p.preset());
    Ok(presets)
}

/// How FFmpeg takes the testbed's pictures (house rule 2: WGC or DDA only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    /// `gfxcapture` by the testbed's window handle: Windows.Graphics.Capture.
    Gfx,
    /// `ddagrab`, Desktop Duplication (risk 14's fallback): the testbed's client area, with
    /// whatever lies over it.
    Dda,
}

/// FFmpeg's log level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// The least verbose level that prints AMF's trace (README §8.5 step 3).
    Debug,
    /// Quieter, if debug logging is found to change the capture's cadence.
    Verbose,
}

impl LogLevel {
    /// Its name on FFmpeg's command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Verbose => "verbose",
        }
    }
}

/// What `run` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `harness-<yyyyMMdd-HHmmss>`: the job's id and the run folder's name.
    pub run_id: String,
    /// The monitor's `monitorDevicePath`.
    pub monitor: String,
    /// How long to capture.
    pub seconds: u32,
    /// The verify profile.
    pub profile: Profile,
    /// The testbed's rate; `None`: the monitor's rounded refresh rate.
    pub testbed_fps: Option<u32>,
    /// The clip's size.
    pub output: Output,
    /// How FFmpeg captures.
    pub capture: Capture,
    /// `gfxcapture`'s `max_framerate`: 360 by default, 120 with `--capture-rate 90`.
    pub max_framerate: u32,
    /// FFmpeg's log level.
    pub loglevel: LogLevel,
    /// Apply `h264_metadata`'s BT.709 colour fix after the encoder.
    pub finishing: bool,
    /// Start `kairo-tone` beside the testbed, and have the testbed beep.
    pub voice: bool,
    /// The monitor was given as the OLED: refused before anything runs.
    pub oled: bool,
}

/// What `corpus` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusRequest {
    /// `corpus-<yyyyMMdd-HHmmss>`: the job's id and the run folder's name.
    pub run_id: String,
    /// The monitor whose adapter AMF encodes on, by its `monitorDevicePath`.
    pub monitor: String,
    /// The presets to build, in order, at least one.
    pub presets: Vec<Output>,
    /// Apply `h264_metadata`'s BT.709 colour fix after the encoder (README §7.2).
    pub finishing: bool,
    /// The monitor was given as the OLED: refused before anything runs.
    pub oled: bool,
}

/// What `probe` or `sweep` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    /// `probe-<yyyyMMdd-HHmmss>` or `sweep-<yyyyMMdd-HHmmss>`: the job's id and the run folder's
    /// name.
    pub run_id: String,
    /// The monitor's `monitorDevicePath`.
    pub monitor: String,
    /// How long to trace: at most [`probe::SECONDS_MAX`] on any monitor, so that a forgotten
    /// `--oled` can't wear it. Each of `sweep`'s traces is at most this long.
    pub seconds: u32,
    /// The monitor is the OLED.
    pub oled: bool,
    /// kairo-wgc-probe's own arguments, checked here.
    pub probe_args: Vec<String>,
}

impl ProbeRequest {
    /// Whether the probe captures with Windows' software renderer instead of the monitor's adapter.
    pub fn software(&self) -> bool {
        self.probe_args.iter().any(|a| a == "software")
    }
}

/// What `compare` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareRequest {
    /// `compare-<yyyyMMdd-HHmmss>`: the job's id and the run folder's name.
    pub run_id: String,
    /// The game's file name, such as `game.exe`.
    pub game: String,
    /// The part of the screen that FFmpeg records.
    pub target: Target,
    /// What encodes the recording.
    pub encoder: Encoder,
    /// What FFmpeg records.
    pub picture: Picture,
    /// How long each recording of frame times is.
    pub seconds: u32,
}

impl CompareRequest {
    /// What the report keeps of it.
    pub fn asked(&self) -> Asked {
        Asked {
            game: self.game.clone(),
            target: self.target.name(),
            encoder: self.encoder.name(),
            picture: self.picture.name(),
            seconds: self.seconds,
        }
    }
}

/// What `engine` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRequest {
    /// `engine-<yyyyMMdd-HHmmss>`: the job's id and the run folder's name.
    pub run_id: String,
    /// The monitor's `monitorDevicePath`.
    pub monitor: String,
    /// How many saves.
    pub saves: u32,
    /// The seconds from one press to the next.
    pub every: u32,
    /// kairo-engine's own arguments, checked here.
    pub engine_args: Vec<String>,
}

impl EngineRequest {
    /// What the report keeps of it.
    pub fn asked(&self) -> engine::Asked {
        engine::Asked {
            saves: self.saves,
            every_s: self.every,
            length_s: engine::LENGTH_S,
            engine_args: self.engine_args.clone(),
        }
    }
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Gate 2's capture.
    Run(Request),
    /// Gate 1's PC corpus.
    Corpus(CorpusRequest),
    /// Gate 3's trace.
    Probe(ProbeRequest),
    /// SP2's traces, one interval after the other.
    Sweep(ProbeRequest),
    /// What recording costs in a game.
    Compare(CompareRequest),
    /// M3's gate.
    Engine(EngineRequest),
    /// The displays and adapters, written to a file.
    Displays {
        /// Where.
        out: PathBuf,
    },
    /// The version.
    Version,
    /// The usage text.
    Help,
}

/// Whether `id` is `prefix` and a UTC stamp, `yyyyMMdd-HHmmss`.
fn stamped(id: &str, prefix: &str) -> bool {
    let Some(stamp) = id.strip_prefix(prefix) else {
        return false;
    };
    let bytes = stamp.as_bytes();
    bytes.len() == 15
        && bytes[8] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 8 || b.is_ascii_digit())
}

/// The run id's shape: `harness-` and a UTC stamp, `yyyyMMdd-HHmmss`.
pub fn valid_run_id(id: &str) -> bool {
    stamped(id, "harness-")
}

/// The corpus run id's shape: `corpus-` and a UTC stamp, `yyyyMMdd-HHmmss` (README §7.5).
pub fn valid_corpus_id(id: &str) -> bool {
    stamped(id, "corpus-")
}

/// The probe run id's shape: `probe-` and a UTC stamp, `yyyyMMdd-HHmmss`.
pub fn valid_probe_id(id: &str) -> bool {
    stamped(id, "probe-")
}

/// The sweep run id's shape: `sweep-` and a UTC stamp, `yyyyMMdd-HHmmss`.
pub fn valid_sweep_id(id: &str) -> bool {
    stamped(id, "sweep-")
}

/// The compare run id's shape: `compare-` and a UTC stamp, `yyyyMMdd-HHmmss`.
pub fn valid_compare_id(id: &str) -> bool {
    stamped(id, "compare-")
}

/// The engine run id's shape: `engine-` and a UTC stamp, `yyyyMMdd-HHmmss`.
pub fn valid_engine_id(id: &str) -> bool {
    stamped(id, "engine-")
}

/// Whether `name` is a program's file name, as Task Manager shows it: no folder, `.exe` at its end,
/// and only characters that PresentMon's CSV and a script can hold as they are.
fn valid_game(name: &str) -> bool {
    let plain = |c: char| (c == ' ' || c.is_ascii_graphic()) && !r#"\/:*?"<>|,'"#.contains(c);
    (5..=100).contains(&name.len())
        && name.trim() == name
        && name.chars().all(plain)
        && name.to_ascii_lowercase().ends_with(".exe")
}

/// The value after flag `name` at `i`: a missing, empty or `--` value is an error.
fn value<'a>(args: &'a [String], i: usize, name: &str) -> Result<&'a str, String> {
    match args.get(i + 1) {
        Some(v) if !v.is_empty() && !v.starts_with("--") => Ok(v),
        _ => Err(format!("{name} needs a value")),
    }
}

/// Sets `slot` once.
fn once<T>(slot: &mut Option<T>, value: T, name: &str) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{name} given twice"));
    }
    Ok(())
}

/// Parses the arguments, without the program name. An error is the message for standard error.
pub fn parse(args: &[String]) -> Result<Command, String> {
    match args.first().map(String::as_str) {
        Some("run") => parse_run(&args[1..]).map(Command::Run),
        Some("corpus") => parse_corpus(&args[1..]).map(Command::Corpus),
        Some("probe") => parse_traces(&args[1..], "probe-", probe::SECONDS_MAX).map(Command::Probe),
        Some("sweep") => parse_sweep(&args[1..]).map(Command::Sweep),
        Some("compare") => parse_compare(&args[1..]).map(Command::Compare),
        Some("engine") => parse_engine(&args[1..]).map(Command::Engine),
        Some("displays") => match &args[1..] {
            [flag, out] if flag == "--out" && !out.is_empty() => Ok(Command::Displays {
                out: PathBuf::from(out),
            }),
            _ => Err(USAGE.to_owned()),
        },
        Some("--version" | "-V") if args.len() == 1 => Ok(Command::Version),
        Some("--help" | "-h") if args.len() == 1 => Ok(Command::Help),
        _ => Err(USAGE.to_owned()),
    }
}

fn parse_run(args: &[String]) -> Result<Request, String> {
    let (mut run_id, mut monitor, mut seconds, mut profile) = (None, None, None, None);
    let (mut fps, mut mode, mut output, mut capture) = (None, None, None, None);
    let (mut rate, mut loglevel, mut finishing) = (None, None, None);
    let (mut voice, mut oled) = (false, false);
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut takes = true;
        match flag {
            "--run-id" => once(&mut run_id, value(args, i, flag)?.to_owned(), flag)?,
            "--monitor" => once(&mut monitor, value(args, i, flag)?.to_owned(), flag)?,
            "--seconds" => {
                let s: u32 = value(args, i, flag)?
                    .parse()
                    .map_err(|_| "--seconds takes a whole number".to_owned())?;
                once(&mut seconds, s, flag)?;
            }
            "--profile" => {
                let p = match value(args, i, flag)? {
                    "capture" => Profile::Capture,
                    "smoke" => Profile::Smoke,
                    _ => return Err("--profile takes capture or smoke".to_owned()),
                };
                once(&mut profile, p, flag)?;
            }
            "--testbed-fps" => {
                let f: u32 = value(args, i, flag)?
                    .parse()
                    .ok()
                    .filter(|f| (1..=1_000).contains(f))
                    .ok_or("--testbed-fps takes a rate of 1 to 1000")?;
                once(&mut fps, f, flag)?;
            }
            "--mode" => once(&mut mode, value(args, i, flag)?.to_owned(), flag)?,
            "--output" => {
                let o = match value(args, i, flag)? {
                    "1920x1080@60" => Output::P1080,
                    "2560x1440@60" => Output::P1440,
                    _ => return Err("--output takes 1920x1080@60 or 2560x1440@60".to_owned()),
                };
                once(&mut output, o, flag)?;
            }
            "--capture" => {
                let c = match value(args, i, flag)? {
                    "gfxcapture" => Capture::Gfx,
                    "ddagrab" => Capture::Dda,
                    _ => return Err("--capture takes gfxcapture or ddagrab".to_owned()),
                };
                once(&mut capture, c, flag)?;
            }
            "--capture-rate" => {
                if value(args, i, flag)? != "90" {
                    return Err("--capture-rate takes 90 (max_framerate=120)".to_owned());
                }
                once(&mut rate, 120, flag)?;
            }
            "--loglevel" => {
                let l = match value(args, i, flag)? {
                    "debug" => LogLevel::Debug,
                    "verbose" => LogLevel::Verbose,
                    _ => return Err("--loglevel takes debug or verbose".to_owned()),
                };
                once(&mut loglevel, l, flag)?;
            }
            "--finishing" => {
                if value(args, i, flag)? != "h264_metadata" {
                    return Err("--finishing takes h264_metadata".to_owned());
                }
                once(&mut finishing, true, flag)?;
            }
            "--voice" | "--oled" => {
                let set = if flag == "--voice" {
                    &mut voice
                } else {
                    &mut oled
                };
                if std::mem::replace(set, true) {
                    return Err(format!("{flag} given twice"));
                }
                takes = false;
            }
            _ => return Err(format!("unknown argument: {flag}\n{USAGE}")),
        }
        i += if takes { 2 } else { 1 };
    }
    let run_id = run_id.ok_or("--run-id is required")?;
    if !valid_run_id(&run_id) {
        return Err("--run-id takes harness-<yyyyMMdd-HHmmss>, the job's id".to_owned());
    }
    let seconds = seconds.ok_or("--seconds is required")?;
    if !(5..=60).contains(&seconds) {
        return Err("--seconds takes 5 to 60".to_owned());
    }
    match mode.as_deref() {
        None | Some("borderless") => {}
        Some("windowed" | "exclusive") => {
            return Err(
                "--mode: only borderless runs in this version (exclusive needs a foreground wait of minutes; a windowed capture of the frame is unverified)"
                    .to_owned(),
            );
        }
        Some(_) => return Err("--mode takes borderless".to_owned()),
    }
    let capture = capture.unwrap_or(Capture::Gfx);
    if rate.is_some() && capture == Capture::Dda {
        return Err("--capture-rate is gfxcapture's max_framerate: not with ddagrab".to_owned());
    }
    Ok(Request {
        run_id,
        monitor: monitor.ok_or("--monitor is required")?,
        seconds,
        profile: profile.ok_or("--profile is required")?,
        testbed_fps: fps,
        output: output.unwrap_or(Output::P1080),
        capture,
        max_framerate: rate.unwrap_or(360),
        loglevel: loglevel.unwrap_or(LogLevel::Debug),
        finishing: finishing.unwrap_or(false),
        voice,
        oled,
    })
}

fn parse_corpus(args: &[String]) -> Result<CorpusRequest, String> {
    let (mut run_id, mut monitor, mut presets, mut finishing) = (None, None, None, None);
    let mut oled = false;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--run-id" => once(&mut run_id, value(args, i, flag)?.to_owned(), flag)?,
            "--monitor" => once(&mut monitor, value(args, i, flag)?.to_owned(), flag)?,
            "--presets" => once(&mut presets, parse_presets(value(args, i, flag)?)?, flag)?,
            "--finishing" => {
                if value(args, i, flag)? != "h264_metadata" {
                    return Err("--finishing takes h264_metadata".to_owned());
                }
                once(&mut finishing, true, flag)?;
            }
            "--oled" => {
                if std::mem::replace(&mut oled, true) {
                    return Err("--oled given twice".to_owned());
                }
                i += 1;
                continue;
            }
            _ => return Err(format!("unknown argument: {flag}\n{USAGE}")),
        }
        i += 2;
    }
    let run_id = run_id.ok_or("--run-id is required")?;
    if !valid_corpus_id(&run_id) {
        return Err("--run-id takes corpus-<yyyyMMdd-HHmmss>, the job's id".to_owned());
    }
    Ok(CorpusRequest {
        run_id,
        monitor: monitor.ok_or("--monitor is required: AMF encodes on its adapter")?,
        presets: presets.unwrap_or_else(|| Output::PRESETS.to_vec()),
        finishing: finishing.unwrap_or(false),
        oled,
    })
}

/// `sweep`'s command line: `probe`'s, with the rate and the intervals left to it.
fn parse_sweep(args: &[String]) -> Result<ProbeRequest, String> {
    let request = parse_traces(args, "sweep-", sweep::SECONDS_MAX)?;
    let own = |arg: &String| arg == "--fps" || arg == "--interval";
    if request.probe_args.iter().any(own) {
        return Err("sweep picks --fps and --interval itself".to_owned());
    }
    Ok(request)
}

/// The command line of a verb whose run ids start with `prefix`, for traces of at most `longest`
/// seconds.
fn parse_traces(args: &[String], prefix: &str, longest: u32) -> Result<ProbeRequest, String> {
    let own = args.split(|a| a == "--").next().unwrap_or_default();
    let probe_args = parse_probe_args(args.get(own.len() + 1..).unwrap_or_default())?;
    let (mut run_id, mut monitor, mut seconds, mut oled) = (None, None, None, None);
    let mut i = 0;
    while i < own.len() {
        let flag = own[i].as_str();
        match flag {
            "--run-id" => once(&mut run_id, value(own, i, flag)?.to_owned(), flag)?,
            "--monitor" => once(&mut monitor, value(own, i, flag)?.to_owned(), flag)?,
            "--seconds" => {
                let given = value(own, i, flag)?.parse().ok();
                let s = given.filter(|s| (1..=longest).contains(s));
                let s = s.ok_or_else(|| {
                    format!("--seconds takes 1 to {longest}: no OLED shows it for over 600")
                })?;
                once(&mut seconds, s, flag)?;
            }
            "--oled" => {
                once(&mut oled, true, flag)?;
                i += 1;
                continue;
            }
            _ => return Err(format!("unknown argument: {flag}\n{USAGE}")),
        }
        i += 2;
    }
    let run_id = run_id.ok_or("--run-id is required")?;
    if !stamped(&run_id, prefix) {
        return Err(format!(
            "--run-id takes {prefix}<yyyyMMdd-HHmmss>, the job's id"
        ));
    }
    Ok(ProbeRequest {
        run_id,
        monitor: monitor.ok_or("--monitor is required")?,
        seconds: seconds.ok_or("--seconds is required")?,
        oled: oled.unwrap_or(false),
        probe_args,
    })
}

/// kairo-wgc-probe's arguments that both verbs pass on, each with a value it takes. The monitor, the
/// length and the trace's file are the harness's own to give.
fn parse_probe_args(words: &[String]) -> Result<Vec<String>, String> {
    let ms = |v: &str| v.parse().is_ok_and(|ms| (0.0..=1_000.0).contains(&ms));
    let flags = ["--fps", "--interval", "--device"];
    parse_passed_on(words, flags, |flag, v| match flag {
        "--fps" => ["30", "60", "120"].contains(&v),
        "--interval" => ["rule", "default"].contains(&v) || ms(v),
        _ => ["monitor", "software"].contains(&v),
    })
}

/// The `words` after `--`, for the program that a verb starts: these flags only, each at most once,
/// and with a value that it `takes`.
fn parse_passed_on(
    words: &[String],
    flags: [&str; 3],
    takes: impl Fn(&str, &str) -> bool,
) -> Result<Vec<String>, String> {
    for (i, pair) in words.chunks(2).enumerate() {
        let flag = pair[0].as_str();
        if !flags.contains(&flag) {
            return Err(format!("only {} go after --", flags.join(", ")));
        }
        if !takes(flag, value(pair, 0, flag)?) {
            return Err(format!("{flag} doesn't take that\n{USAGE}"));
        }
        if words.chunks(2).take(i).any(|before| before[0] == flag) {
            return Err(format!("{flag} given twice"));
        }
    }
    Ok(words.to_vec())
}

/// What `engine` says without the owner's yes.
const NOT_AGREED: &str = "--microphone-agreed is required, and only the owner can say it: every clip has the microphone, \
     none leaves the PC, and each is deleted once it is judged";

fn parse_engine(args: &[String]) -> Result<EngineRequest, String> {
    let own = args.split(|a| a == "--").next().unwrap_or_default();
    // The window and the clips' folder are the harness's to give, and how much is kept the engine's.
    let flags = ["--encoder", "--frames", "--device"];
    let engine_args = args.get(own.len() + 1..).unwrap_or_default();
    let engine_args = parse_passed_on(engine_args, flags, |flag, v| match flag {
        "--encoder" => ["amf", "mf"].contains(&v),
        "--frames" => ["textures", "memory"].contains(&v),
        _ => ["monitor", "software"].contains(&v),
    })?;
    let (mut run_id, mut monitor, mut saves, mut every) = (None, None, None, None);
    let mut agreed = false;
    let mut i = 0;
    while i < own.len() {
        let flag = own[i].as_str();
        let number = |least: u32, most: u32| {
            let given = value(own, i, flag)?.parse().ok();
            let given = given.filter(|n| (least..=most).contains(n));
            given.ok_or_else(|| format!("{flag} takes {least} to {most}"))
        };
        match flag {
            "--run-id" => once(&mut run_id, value(own, i, flag)?.to_owned(), flag)?,
            "--monitor" => once(&mut monitor, value(own, i, flag)?.to_owned(), flag)?,
            "--saves" => once(&mut saves, number(1, engine::GATE_SAVES)?, flag)?,
            "--every" => once(&mut every, number(5, 60)?, flag)?,
            "--microphone-agreed" => {
                if std::mem::replace(&mut agreed, true) {
                    return Err(format!("{flag} given twice"));
                }
                i += 1;
                continue;
            }
            _ => return Err(format!("unknown argument: {flag}\n{USAGE}")),
        }
        i += 2;
    }
    let run_id = run_id.ok_or("--run-id is required")?;
    if !valid_engine_id(&run_id) {
        return Err("--run-id takes engine-<yyyyMMdd-HHmmss>, the job's id".to_owned());
    }
    if !agreed {
        return Err(NOT_AGREED.to_owned());
    }
    Ok(EngineRequest {
        run_id,
        monitor: monitor.ok_or("--monitor is required")?,
        saves: saves.unwrap_or(1),
        every: every.unwrap_or(engine::EVERY_S),
        engine_args,
    })
}

fn parse_compare(args: &[String]) -> Result<CompareRequest, String> {
    let (mut run_id, mut game, mut seconds) = (None, None, None);
    let (mut target, mut encoder, mut picture) = (None, None, None);
    for i in (0..args.len()).step_by(2) {
        let flag = args[i].as_str();
        match flag {
            "--run-id" => once(&mut run_id, value(args, i, flag)?.to_owned(), flag)?,
            "--game" => once(&mut game, value(args, i, flag)?.to_owned(), flag)?,
            "--target" => {
                let t = match value(args, i, flag)? {
                    "window" => Target::Window,
                    "monitor" => Target::Monitor,
                    _ => return Err("--target takes window or monitor".to_owned()),
                };
                once(&mut target, t, flag)?;
            }
            "--encoder" => {
                let e = match value(args, i, flag)? {
                    "h264_amf" => Encoder::Amf,
                    "h264_mf" => Encoder::Mf,
                    _ => return Err("--encoder takes h264_amf or h264_mf".to_owned()),
                };
                once(&mut encoder, e, flag)?;
            }
            "--picture" => {
                let p = match value(args, i, flag)? {
                    "game" => Picture::Game,
                    "test" => Picture::Test,
                    _ => return Err("--picture takes game or test".to_owned()),
                };
                once(&mut picture, p, flag)?;
            }
            "--seconds" => {
                let given = value(args, i, flag)?.parse().ok();
                let takes = compare::SECONDS_MIN..=compare::SECONDS;
                let s = given.filter(|s| takes.contains(s));
                once(&mut seconds, s.ok_or("--seconds takes 5 to 60")?, flag)?;
            }
            _ => return Err(format!("unknown argument: {flag}\n{USAGE}")),
        }
    }
    let run_id = run_id.ok_or("--run-id is required")?;
    if !valid_compare_id(&run_id) {
        return Err("--run-id takes compare-<yyyyMMdd-HHmmss>, the job's id".to_owned());
    }
    let game = game.ok_or("--game is required: the game's file name, such as game.exe")?;
    if !valid_game(&game) {
        return Err("--game takes a program's file name, without a folder: game.exe".to_owned());
    }
    if kairo_core::stops::has_anti_cheat(&game) {
        return Err(format!(
            "{game} runs with an anti-cheat, and a comparison is no first run for one: use a single-player game"
        ));
    }
    let encoder = encoder.unwrap_or(Encoder::Amf);
    let picture = picture.unwrap_or(Picture::Game);
    if picture == Picture::Test && encoder != Encoder::Mf {
        return Err(
            "--picture test goes with --encoder h264_mf: a rehearsal needs no AMD card".to_owned(),
        );
    }
    Ok(CompareRequest {
        run_id,
        game,
        target: target.unwrap_or(Target::Window),
        encoder,
        picture,
        seconds: seconds.unwrap_or(compare::SECONDS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    const BASE: &str = "run --run-id harness-20261111-203000 --monitor \\\\?\\DISPLAY#X --seconds 30 --profile capture";

    #[test]
    fn a_run_with_its_defaults() {
        let Ok(Command::Run(r)) = parse(&args(BASE)) else {
            panic!("{:?}", parse(&args(BASE)));
        };
        assert_eq!(r.run_id, "harness-20261111-203000");
        assert_eq!(r.monitor, "\\\\?\\DISPLAY#X");
        assert_eq!((r.seconds, r.profile), (30, Profile::Capture));
        assert_eq!(
            (r.testbed_fps, r.output, r.capture),
            (None, Output::P1080, Capture::Gfx)
        );
        assert_eq!((r.max_framerate, r.loglevel), (360, LogLevel::Debug));
        assert!(!r.finishing && !r.voice && !r.oled);
    }

    #[test]
    fn every_flag() {
        let line = format!(
            "{BASE} --testbed-fps 180 --mode borderless --output 2560x1440@60 --capture-rate 90 \
             --loglevel verbose --finishing h264_metadata --voice --oled"
        );
        let Ok(Command::Run(r)) = parse(&args(&line)) else {
            panic!("{line}");
        };
        assert_eq!((r.testbed_fps, r.output), (Some(180), Output::P1440));
        assert_eq!((r.max_framerate, r.loglevel), (120, LogLevel::Verbose));
        assert!(r.finishing && r.voice && r.oled);
        let dda = format!("{BASE} --capture ddagrab --profile smoke");
        assert!(parse(&args(&dda)).is_err(), "--profile twice");
        let dda = BASE.replace("capture", "smoke") + " --capture ddagrab";
        let Ok(Command::Run(r)) = parse(&args(&dda)) else {
            panic!("{dda}");
        };
        assert_eq!((r.capture, r.profile), (Capture::Dda, Profile::Smoke));
        assert_eq!(
            parse(&args("displays --out d.json")),
            Ok(Command::Displays {
                out: PathBuf::from("d.json")
            })
        );
        assert_eq!(parse(&args("--version")), Ok(Command::Version));
        assert_eq!(parse(&args("-h")), Ok(Command::Help));
    }

    #[test]
    fn refusals() {
        let missing = |flag: &str| {
            let words: Vec<&str> = BASE.split_whitespace().collect();
            let at = words.iter().position(|w| *w == flag).unwrap();
            let mut kept = words.clone();
            kept.drain(at..at + 2);
            kept.join(" ")
        };
        let mut bad = vec![
            missing("--run-id"),
            missing("--monitor"),
            missing("--seconds"),
            missing("--profile"),
        ];
        for extra in [
            "--seconds 30",
            "--voice --voice",
            "--testbed-fps 0",
            "--output 1280x720@60",
            "--mode windowed",
            "--mode exclusive",
            "--mode fullscreen",
            "--capture dshow",
            "--capture-rate 60",
            "--capture ddagrab --capture-rate 90",
            "--finishing h264_mp4toannexb",
            "--loglevel trace",
            "--monitor",
            "--wat",
        ] {
            bad.push(format!("{BASE} {extra}"));
        }
        for seconds in ["4", "61", "x"] {
            bad.push(BASE.replace("--seconds 30", &format!("--seconds {seconds}")));
        }
        for id in [
            "harness-displays",
            "harness-2026111-203000",
            "build-20261111-203000",
        ] {
            bad.push(BASE.replace("harness-20261111-203000", id));
        }
        bad.push(BASE.replace("--monitor \\\\?\\DISPLAY#X", "--monitor --seconds"));
        bad.extend(["", "displays", "displays --out", "capture", "run"].map(str::to_owned));
        for line in bad {
            assert!(parse(&args(&line)).is_err(), "{line}");
        }
    }

    const CORPUS: &str = "corpus --run-id corpus-20261124-101500 --monitor \\\\?\\DISPLAY#X";

    #[test]
    fn a_corpus_with_its_defaults() {
        let Ok(Command::Corpus(r)) = parse(&args(CORPUS)) else {
            panic!("{:?}", parse(&args(CORPUS)));
        };
        assert_eq!(r.run_id, "corpus-20261124-101500");
        assert_eq!(r.monitor, "\\\\?\\DISPLAY#X");
        assert_eq!(r.presets, [Output::P1080, Output::P1440]);
        assert!(!r.finishing && !r.oled);
    }

    #[test]
    fn every_corpus_flag() {
        let line = format!("{CORPUS} --presets 1440p60 --finishing h264_metadata --oled");
        let Ok(Command::Corpus(r)) = parse(&args(&line)) else {
            panic!("{line}");
        };
        assert_eq!(r.presets, [Output::P1440]);
        assert!(r.finishing && r.oled);
        // In any order, each once: back in order.
        let line = format!("{CORPUS} --presets 1440p60,1080p60");
        let Ok(Command::Corpus(r)) = parse(&args(&line)) else {
            panic!("{line}");
        };
        assert_eq!(r.presets, [Output::P1080, Output::P1440]);
        assert_eq!(
            r.presets.iter().map(|p| p.preset()).collect::<Vec<_>>(),
            ["1080p60", "1440p60"]
        );
    }

    #[test]
    fn corpus_refusals() {
        let mut bad: Vec<String> = [
            "corpus",
            "corpus --run-id corpus-20261124-101500",
            "corpus --monitor \\\\?\\DISPLAY#X",
        ]
        .map(str::to_owned)
        .to_vec();
        for extra in [
            "--presets",
            "--presets 720p60",
            "--presets 1080p60,1080p60",
            "--presets 1080p60,",
            "--presets 1080p60 --presets 1440p60",
            "--finishing h264_mp4toannexb",
            "--finishing",
            "--oled --oled",
            "--seconds 30",
            "--profile capture",
            "--monitor x",
            "--run-id corpus-20261124-101501",
        ] {
            bad.push(format!("{CORPUS} {extra}"));
        }
        // A capture's id, or none of the right shape.
        for id in [
            "harness-20261124-101500",
            "corpus-2026112-101500",
            "corpus-displays",
        ] {
            bad.push(CORPUS.replace("corpus-20261124-101500", id));
        }
        for line in bad {
            assert!(parse(&args(&line)).is_err(), "{line}");
        }
        // run doesn't take a corpus id either.
        assert!(
            parse(&args(
                &BASE.replace("harness-20261111-203000", "corpus-20261111-203000")
            ))
            .is_err()
        );
    }

    const PROBE: &str =
        "probe --run-id probe-20261226-201500 --monitor \\\\?\\DISPLAY#X --seconds 60";

    #[test]
    fn a_probe_with_its_defaults_and_with_everything() {
        let probe = |line: &str| match parse(&args(line)) {
            Ok(Command::Probe(r)) => r,
            other => panic!("{line}: {other:?}"),
        };
        let r = probe(PROBE);
        assert_eq!(r.run_id, "probe-20261226-201500");
        assert_eq!((r.monitor.as_str(), r.seconds), ("\\\\?\\DISPLAY#X", 60));
        assert!(!r.oled && !r.software() && r.probe_args.is_empty());
        assert_eq!(probe(&format!("{PROBE} --")), r, "nothing after --");
        let extra = "--fps 120 --interval 2.7 --device software";
        let r = probe(&format!("{PROBE} --oled -- {extra}"));
        assert!(r.oled && r.software());
        assert_eq!(r.probe_args, args(extra));
        for extra in [
            "--fps 30",
            "--device monitor",
            "--interval rule",
            "--interval default",
            "--interval 0",
            "--interval 1000",
        ] {
            let r = probe(&format!("{PROBE} -- {extra}"));
            assert!(!r.software() && r.probe_args == args(extra));
        }
        for seconds in [1, 600] {
            let line = PROBE.replace("--seconds 60", &format!("--seconds {seconds}"));
            assert_eq!(probe(&line).seconds, seconds);
        }
    }

    #[test]
    fn probe_refusals() {
        let mut bad = vec!["probe".to_owned()];
        for flag in ["--run-id", "--monitor", "--seconds"] {
            let mut words = args(PROBE);
            let at = words.iter().position(|w| w == flag).unwrap();
            words.drain(at..at + 2);
            bad.push(words.join(" "));
        }
        // Longer than an OLED may show it, whichever monitor it is said to be.
        for seconds in ["0", "601", "3600", "x", "-1", "60.5"] {
            let line = PROBE.replace("--seconds 60", &format!("--seconds {seconds}"));
            bad.extend([format!("{line} --oled"), line]);
        }
        for extra in [
            "--oled --oled",
            "--seconds 30",
            "--pattern full",
            "--pattern motion",
            "--voice",
            "--fps 60",
            // What the harness gives kairo-wgc-probe itself, and what would undo it.
            "-- --monitor x",
            "-- --window 1234",
            "-- --seconds 3600",
            "-- --trace C:\\x",
            "-- --stop-on-stdin-eof",
            "-- --pattern full",
            "-- caps",
            "-- -- --fps 60",
            // A value it doesn't take, none, or two.
            "-- --fps 50",
            "-- --fps",
            "-- --fps --device software",
            "-- --interval 1000.1",
            "-- --interval -1",
            "-- --interval NaN",
            "-- --interval fast",
            "-- --device warp",
            "-- --device software --device monitor",
        ] {
            bad.push(format!("{PROBE} {extra}"));
        }
        for id in ["harness-20261226-201500", "probe-2026122-201500", "probe-x"] {
            bad.push(PROBE.replace("probe-20261226-201500", id));
        }
        for line in bad {
            assert!(parse(&args(&line)).is_err(), "{line}");
        }
    }

    const COMPARE: &str = "compare --run-id compare-20261227-201500 --game MyGame.exe";

    fn compared(line: &str) -> CompareRequest {
        match parse(&args(line)) {
            Ok(Command::Compare(r)) => r,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn a_comparison_with_its_defaults_and_with_everything() {
        let r = compared(COMPARE);
        assert_eq!(r.run_id, "compare-20261227-201500");
        assert_eq!((r.game.as_str(), r.seconds), ("MyGame.exe", 60));
        // The plan's default target and encoder (PLAN §2.2), and the game itself.
        assert_eq!((r.target, r.encoder), (Target::Window, Encoder::Amf));
        assert_eq!(r.picture, Picture::Game);
        let r = compared(&format!(
            "{COMPARE} --target monitor --encoder h264_mf --picture test --seconds 10"
        ));
        assert_eq!((r.target, r.encoder), (Target::Monitor, Encoder::Mf));
        assert_eq!((r.picture, r.seconds), (Picture::Test, 10));
        // The card's own encoder through Windows records the game too.
        assert_eq!(
            compared(&format!("{COMPARE} --encoder h264_mf")).picture,
            Picture::Game
        );
        // A file name may hold a space.
        let mut words = args(COMPARE);
        *words.last_mut().unwrap() = "Some Game (x64)!.EXE".to_owned();
        assert!(parse(&words).is_ok());
    }

    #[test]
    fn a_game_with_an_anti_cheat_is_refused_whatever_its_case() {
        for game in ["VALORANT-Win64-Shipping.exe", "CS2.exe", "r5apex_DX12.EXE"] {
            let message = parse(&args(&COMPARE.replace("MyGame.exe", game))).unwrap_err();
            assert!(message.contains("single-player"), "{message}");
        }
    }

    #[test]
    fn comparison_refusals() {
        let mut bad: Vec<String> = [
            "compare",
            "compare --game MyGame.exe",
            "compare --run-id compare-20261227-201500",
        ]
        .map(str::to_owned)
        .to_vec();
        for extra in [
            "--target",
            "--target desktop",
            "--target window --target window",
            "--encoder libx264",
            "--picture desktop",
            // A rehearsal's picture says nothing about AMF.
            "--picture test",
            "--picture test --encoder h264_amf",
            "--seconds 4",
            "--seconds 61",
            "--seconds x",
            "--game Other.exe",
            "--monitor x",
            "--oled",
        ] {
            bad.push(format!("{COMPARE} {extra}"));
        }
        for game in [
            "MyGame",
            ".exe",
            "C:\\Games\\MyGame.exe",
            "Games/MyGame.exe",
            "My,Game.exe",
            "My'Game.exe",
            "J\u{e9}u.exe",
            "%a|b.exe",
        ] {
            bad.push(COMPARE.replace("MyGame.exe", game));
        }
        for id in [
            "harness-20261227-201500",
            "compare-2026122-201500",
            "compare-x",
        ] {
            bad.push(COMPARE.replace("compare-20261227-201500", id));
        }
        for line in bad {
            assert!(parse(&args(&line)).is_err(), "{line}");
        }
    }

    #[test]
    fn a_sweep_takes_what_a_probe_does_and_picks_the_rest() {
        const SWEEP: &str =
            "sweep --run-id sweep-20261226-201500 --monitor \\\\?\\DISPLAY#X --seconds 60";
        let line = format!("{SWEEP} --oled -- --device software");
        let Ok(Command::Sweep(r)) = parse(&args(&line)) else {
            panic!("{line}");
        };
        assert!(r.oled && r.software() && r.seconds == 60);
        assert_eq!(r.run_id, "sweep-20261226-201500");
        for bad in [
            SWEEP.replace("--seconds 60", ""),
            SWEEP.replace("--seconds 60", "--seconds 0"),
            SWEEP.replace("--seconds 60", "--seconds 61"),
            SWEEP.replace("sweep-2", "probe-2"),
            format!("{SWEEP} -- --interval rule"),
            format!("{SWEEP} -- --device software --fps 60"),
            format!("{SWEEP} -- --device warp"),
        ] {
            assert!(parse(&args(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_engine_run_with_its_defaults_and_with_everything() {
        const ENGINE: &str = "engine --run-id engine-20270105-201500 --microphone-agreed \
                              --monitor \\\\?\\DISPLAY#X";
        let engine = |line: &str| match parse(&args(line)) {
            Ok(Command::Engine(r)) => r,
            other => panic!("{line}: {other:?}"),
        };
        let r = engine(ENGINE);
        assert_eq!(r.run_id, "engine-20270105-201500");
        assert_eq!(r.monitor, "\\\\?\\DISPLAY#X");
        assert_eq!((r.saves, r.every), (1, 20));
        assert_eq!(engine(&format!("{ENGINE} --")), r, "nothing after --");
        let own = "--encoder mf --frames memory --device software";
        let r = engine(&format!("{ENGINE} --saves 20 --every 30 -- {own}"));
        assert_eq!((r.saves, r.every, &r.engine_args), (20, 30, &args(own)));
        assert_eq!(r.asked().length_s, 30);
        // The owner's microphone is in the clips: nothing runs without their yes, and it says why.
        let without = parse(&args(&ENGINE.replace("--microphone-agreed", ""))).unwrap_err();
        for part in ["only the owner", "every clip", "leaves the PC", "deleted"] {
            assert!(without.contains(part), "{without}");
        }
        let mut bad = vec!["engine".to_owned(), ENGINE.replace("engine-2", "probe-2")];
        for flag in [
            "--run-id engine-20270105-201500",
            "--monitor \\\\?\\DISPLAY#X",
        ] {
            bad.push(ENGINE.replace(flag, ""));
        }
        for extra in [
            "--saves 0",
            "--saves 21",
            "--saves x",
            "--saves",
            "--every 4",
            "--every 61",
            "--every 20 --every 20",
            "--microphone-agreed",
            // Its pattern is never for the OLED, and the gate's clips are 30 s long.
            "--oled",
            "--length 60",
            // What the harness gives the engine itself.
            "-- --window 1234",
            "-- --out C:\\x",
            "-- --keep 300",
            "-- --front",
            "-- --encoder x264",
            "-- --encoder",
            "-- --encoder mf --encoder amf",
            "-- --device warp",
        ] {
            bad.push(format!("{ENGINE} {extra}"));
        }
        for line in bad {
            assert!(parse(&args(&line)).is_err(), "{line}");
        }
    }

    #[test]
    fn run_ids_are_stamps() {
        assert!(valid_compare_id("compare-20261227-201500"));
        assert!(!valid_compare_id("probe-20261227-201500"));
        assert!(!valid_run_id("compare-20261227-201500"));
        assert!(valid_probe_id("probe-20261226-201500"));
        assert!(!valid_probe_id("harness-20261226-201500"));
        assert!(!valid_run_id("probe-20261226-201500"));
        assert!(valid_corpus_id("corpus-20261124-101500"));
        assert!(!valid_corpus_id("harness-20261124-101500"));
        assert!(!valid_run_id("corpus-20261124-101500"));
        assert!(valid_run_id("harness-20261111-203000"));
        for bad in [
            "harness-20261111203000",
            "harness-2026111a-203000",
            "harness-20261111-20300",
            "harness-20261111-2030001",
            "harness--20261111-20300",
            "harness-displays",
        ] {
            assert!(!valid_run_id(bad), "{bad}");
        }
    }
}
