// SPDX-License-Identifier: GPL-3.0-or-later
//! `compare`, SP1's quick look (docs/PLAN.md, M2; docs/research/17-loadgen-bench/README.md §4.13):
//! how much frame rate recording costs in one of the owner's games. One hidden `\Kairo\Run` job,
//! like `run`, everything in a new folder `C:\kairo\logs\compare-<stamp>\` (the newest 5 kept).
//! The owner is in the game, with no cap on its frame rate, and stands still. After a beep come six
//! runs of 60 s in the order A B B A A B: A is the game alone, B the game while FFmpeg records it
//! as the engine will, on the graphics card from end to end. PresentMon writes down every frame of
//! each. Two beeps end it.
//!
//! A run that something disturbed is void, and is done again in its place, twice at most in all.
//! What would only happen again ends the job.
//!
//! The harness measures and judges nothing. The CSVs stay in the folder, where `pc harness compare`
//! has pm-stats.ps1 and ab-stats.ps1 read them; tools/mac/compare.jq judges their numbers.
//!
//! The game is only looked at from outside: which window is in front, the process it belongs to,
//! and that process's file name in a snapshot of the running programs. Nothing here opens the game,
//! asks for a window's title or sends anything to it (CLAUDE.md). `harness.json` names no graphics
//! card, screen or folder.
//!
//! Everything here is pure and tested everywhere; `compare_run` ties it together on Windows.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use kairo_core::ffmpeg_cli::{
    self, RECOMMENDED_RATES, SETPARAMS_FILTER, UNUSED_OPTION, adapter_device, mapped_to,
    output_video_line,
};
use kairo_core::timeline::HNS_PER_SECOND;
use kairo_display::Rect;
use serde::Serialize;

use crate::outcome::Outcome;
use crate::phases::exit;
use crate::prune::Pruned;
use crate::readback::{Counts, Proof, Row, Status, counts};
use crate::report::{PhaseOutcome, PhaseRecord, Pin, last_line, summary_head, write_report};

/// PresentMon, as tools/pc/bootstrap.ps1 pins and names it.
pub const PRESENTMON: &str = "PresentMon-2.6.0-x64.exe";
/// The trace session's name: Kairo's own, so that no other program's is ever stopped.
const SESSION: &str = "KairoBench";

/// The recording's size and rate: PLAN's Recommended preset.
const SIZE: (u32, u32) = (1920, 1080);
const FPS: u32 = 60;

/// A run's length, and the shortest a rehearsal may ask for.
pub const SECONDS: u32 = 60;
/// See [`SECONDS`].
pub const SECONDS_MIN: u32 = 5;

/// How long the game must have been in front without a break before anything starts.
pub const STEADY_S: u32 = 3;
/// Before each run, how long nothing of ours runs while the game stays in front. Two encoder
/// sessions are never closer than 1 s (M1, Formats).
pub const GAP_S: u32 = 8;
/// How long FFmpeg may take until it delivers pictures.
pub const CAPTURE_UP_S: u32 = 10;
/// Encoded pictures that count as delivering: a second of them.
pub const PICTURES_UP: u64 = FPS as u64;
/// PresentMon's `--delay`: its own start stays out of the recording.
pub const DELAY_S: u32 = 5;
/// How long PresentMon may take beyond its delay and its recording (research 17 §4.4).
const PRESENTMON_GRACE_S: u32 = 25;
/// How long PresentMon may take to end once its session is stopped, and FFmpeg after its `q`.
pub const STOP_S: u32 = 5;
/// How long the game may be away from the front between the runs, in all.
pub const AWAY_S: u32 = 60;
/// How many void runs are done again, in all.
pub const REPEATS_MAX: u32 = 2;
/// A picture count that stands still for this long is a capture that stalled.
const STALL: Duration = Duration::from_secs(3);

/// What a run measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Condition {
    /// The game alone.
    #[serde(rename = "a")]
    Alone,
    /// The game while FFmpeg records it.
    #[serde(rename = "b")]
    Recorded,
}

impl Condition {
    /// Its letter.
    pub fn letter(self) -> char {
        match self {
            Self::Alone => 'a',
            Self::Recorded => 'b',
        }
    }
}

/// The runs, in order.
pub const ORDER: [Condition; 6] = [
    Condition::Alone,
    Condition::Recorded,
    Condition::Recorded,
    Condition::Alone,
    Condition::Alone,
    Condition::Recorded,
];

/// The pairs, by the runs' places in [`ORDER`], from 1: the game alone, then recorded. The two of a
/// pair are neighbours, and in one of the three B comes first, so a game that slowly gets slower or
/// faster doesn't pass for the recording's cost.
pub const PAIRS: [(usize, usize); 3] = [(1, 2), (4, 3), (5, 6)];

/// The name that a run's files start with: its place, its letter and its attempt, from 1.
pub fn stem(n: usize, condition: Condition, attempt: u32) -> String {
    format!("run{n}{}-{attempt}", condition.letter())
}

/// A phase of `compare`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Folder, pruning, disk, the programs, a leftover trace session.
    Setup,
    /// The game comes to the front and stays there.
    Game,
    /// A beep: hands off now.
    Tone,
    /// The six runs, and the void ones' repeats.
    Runs,
    /// Two beeps: done.
    Done,
}

impl Phase {
    /// Every phase, in order.
    pub const ALL: [Phase; 5] = [
        Phase::Setup,
        Phase::Game,
        Phase::Tone,
        Phase::Runs,
        Phase::Done,
    ];

    /// Its name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Game => "game",
            Self::Tone => "tone",
            Self::Runs => "runs",
            Self::Done => "done",
        }
    }

    /// Its limit in seconds for runs of `seconds`. The runs' is the sum of their steps' limits,
    /// each of which is enforced.
    pub fn limit_s(self, seconds: u32) -> u32 {
        match self {
            Self::Setup => 15,
            Self::Game => 120,
            Self::Tone | Self::Done => 8,
            Self::Runs => (ORDER.len() as u32 + REPEATS_MAX) * slot_s(seconds) + AWAY_S,
        }
    }
}

/// How long PresentMon may take for a recording of `seconds`.
pub fn presentmon_limit_s(seconds: u32) -> u32 {
    DELAY_S + seconds + PRESENTMON_GRACE_S
}

/// How long a run of `seconds` may take, its gap and its programs' ends included.
fn slot_s(seconds: u32) -> u32 {
    GAP_S + CAPTURE_UP_S + presentmon_limit_s(seconds) + STOP_S + STOP_S
}

/// The sum of every phase's limit.
pub fn total_limit_s(seconds: u32) -> u32 {
    Phase::ALL.iter().map(|p| p.limit_s(seconds)).sum()
}

/// The job's `max_seconds` that `pc harness compare` gives `kairo-devrun`: every limit, the kills'
/// waits and some slack. tools/mac/pc writes the same number.
pub fn max_seconds(seconds: u32) -> u32 {
    8 * seconds + 720
}

/// Which part of the screen FFmpeg records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The game's window, as the engine does by default (PLAN §2.2).
    Window,
    /// The whole monitor it is on.
    Monitor,
}

impl Target {
    /// Its name on the command line and in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Monitor => "monitor",
        }
    }
}

/// What encodes the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// AMD's own interface, as the engine.
    Amf,
    /// Windows' interface to the graphics card's encoder, PLAN's fallback.
    Mf,
}

impl Encoder {
    /// FFmpeg's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Amf => "h264_amf",
            Self::Mf => "h264_mf",
        }
    }
}

/// What FFmpeg records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    /// The game, by Windows.Graphics.Capture.
    Game,
    /// A test picture that FFmpeg draws itself, in the PC's memory, for a rehearsal on a PC whose
    /// graphics can't record a game. Its numbers say nothing about recording one.
    Test,
}

impl Picture {
    /// Its name on the command line and in the report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Test => "test",
        }
    }
}

/// One B run's recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    /// The part of the screen.
    pub target: Target,
    /// The game's window.
    pub window: isize,
    /// The monitor it is on.
    pub hmonitor: isize,
    /// The DXGI index of the adapter that drives that monitor, in FFmpeg's process.
    pub adapter_index: u32,
    /// That adapter's vendor:device, which FFmpeg's log must name. It goes nowhere else.
    pub device: String,
    /// How often Windows may deliver a picture, in 100 ns ([`interval_hns`]).
    pub interval_hns: i64,
    /// The encoder.
    pub encoder: Encoder,
    /// What it records.
    pub picture: Picture,
    /// How long each recording is.
    pub seconds: u32,
}

/// How often Windows may deliver a picture, in 100 ns, on a monitor of `refresh_mhz`: the engine's
/// own rule, `interval::rule_hns` in kairo-capture, whose code doesn't ship in the harness. A test
/// compares the two.
pub fn interval_hns(refresh_mhz: Option<u64>) -> i64 {
    let fps = i64::from(FPS);
    let Some(refresh) = refresh_mhz.and_then(|mhz| i64::try_from(mhz).ok()) else {
        return HNS_PER_SECOND / (2 * fps);
    };
    let refresh = refresh.max(1);
    let k = (refresh / (1_200 * fps)).max(1);
    let hns = i128::from(2 * k - 1) * i128::from(HNS_PER_SECOND) * 500 / i128::from(refresh);
    let longest = 10 * HNS_PER_SECOND / (12 * fps);
    i64::try_from(hns).map_or(longest, |hns| hns.min(longest))
}

/// The encoder's options. A game's pictures are textures on the graphics card and stay there.
fn encoder_args(capture: &Capture) -> Vec<String> {
    let (rate, peak) = RECOMMENDED_RATES;
    let gop = FPS.to_string();
    match (capture.encoder, capture.picture) {
        (Encoder::Amf, _) => ffmpeg_cli::amf_h264_d3d11(rate, peak, FPS, 0),
        (Encoder::Mf, picture) => {
            // The card's encoder for a game; Microsoft's, which needs no card, for the rehearsal.
            let (format, hardware) = match picture {
                Picture::Game => ("d3d11", "1"),
                Picture::Test => ("nv12", "0"),
            };
            [
                "-pix_fmt",
                format,
                "-c:v",
                "h264_mf",
                "-hw_encoding",
                hardware,
                "-rate_control",
                "pc_vbr",
                "-scenario",
                "camera_record",
                "-b:v",
                rate,
                "-maxrate",
                peak,
                "-bufsize",
                peak,
                "-g",
                &gop,
                "-bf",
                "0",
                "-profile:v",
                "100",
            ]
            .map(String::from)
            .to_vec()
        }
    }
}

/// FFmpeg's arguments for a B run, without the program: the pictures go from the capture through
/// `fps` and `scale_d3d11` into the encoder on one D3D11 device, and what comes out is counted and
/// dropped. No `-nostdin`: a `q` on its standard input ends it. `-t` does if nobody is left to say
/// so. `verbose` has every line [`proofs`] needs; `debug` would write several for each picture.
pub fn ffmpeg_args(capture: &Capture) -> Vec<String> {
    let (width, height) = SIZE;
    let mut args: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "verbose",
        "-nostats",
        "-progress",
        "pipe:1",
        "-stats_period",
        "1",
    ]
    .map(String::from)
    .to_vec();
    let graph = match capture.picture {
        Picture::Game => {
            let device = format!("d3d11va=kd:{}", capture.adapter_index);
            args.extend(["-init_hw_device", &device, "-filter_hw_device", "kd"].map(String::from));
            // Windows uses only a handle's lower 32 bits, and FFmpeg takes no negative number.
            let source = match capture.target {
                Target::Window => format!("hwnd={}", capture.window as u32),
                Target::Monitor => format!("hmonitor={}", capture.hmonitor as u32),
            };
            format!(
                "gfxcapture={source}:max_framerate={HNS_PER_SECOND}/{}:capture_cursor=0:\
                 display_border=0,fps={FPS},scale_d3d11=width={width}:height={height}:format=nv12,\
                 {SETPARAMS_FILTER}[v]",
                capture.interval_hns
            )
        }
        Picture::Test => format!(
            "testsrc2=size={width}x{height}:rate={FPS},realtime,fps={FPS},format=nv12,\
             {SETPARAMS_FILTER}[v]"
        ),
    };
    let limit = slot_s(capture.seconds).to_string();
    let fps = FPS.to_string();
    args.extend(
        [
            "-filter_complex",
            &graph,
            "-map",
            "[v]",
            "-t",
            &limit,
            "-fps_mode",
            "cfr",
            "-r",
            &fps,
        ]
        .map(String::from),
    );
    args.extend(encoder_args(capture));
    args.extend(["-f", "null", "-"].map(String::from));
    args
}

/// What FFmpeg's `log` must say of a recording, once it delivers: the option that a line proves,
/// the problem's id if it isn't there, and whether it is.
fn proofs(log: &str, capture: &Capture) -> Vec<(String, &'static str, bool)> {
    let encoder = capture.encoder.name();
    let output = output_video_line(log).unwrap_or_default();
    let format = match capture.picture {
        Picture::Game => "d3d11",
        Picture::Test => "nv12",
    };
    let (width, height) = SIZE;
    let size = format!("{width}x{height}");
    let mut proofs = vec![
        (
            format!("-c:v {encoder}"),
            "not_mapped_to_encoder",
            mapped_to(log, encoder),
        ),
        (
            format!("-pix_fmt {format}"),
            "other_pictures",
            output.contains(&format!("{format}(tv, bt709")),
        ),
        (size.clone(), "other_size", output.contains(&size)),
        (
            "no option unused".to_owned(),
            "unused_option",
            !log.contains(UNUSED_OPTION),
        ),
    ];
    if capture.picture == Picture::Test {
        return proofs;
    }
    let selected = format!("Selecting d3d11va adapter {}", capture.adapter_index);
    proofs.extend([
        (
            "-init_hw_device d3d11va".to_owned(),
            "other_adapter",
            log.contains(&selected)
                && adapter_device(log).is_some_and(|d| d.eq_ignore_ascii_case(&capture.device)),
        ),
        (
            "-filter_hw_device kd".to_owned(),
            "capture_device_not_shared",
            log.contains("Using provided hw_device_ctx"),
        ),
    ]);
    // Only AMF says where its pictures come from.
    if capture.encoder == Encoder::Amf {
        proofs.push((
            "AMF on the capture's device".to_owned(),
            "amf_not_on_the_capture_device",
            log.contains("Using input frames context (format d3d11) with h264_amf encoder.")
                && log.contains("AMF via D3D11."),
        ));
    }
    proofs
}

/// What `log` lacks, by id: with any of them, the run doesn't measure the recording it should.
pub fn problems(log: &str, capture: &Capture) -> Vec<&'static str> {
    proofs(log, capture)
        .into_iter()
        .filter(|(_, _, there)| !there)
        .map(|(_, id, _)| id)
        .collect()
}

/// The read-back table: what `log` proves, and the encoder's options that nothing here can show,
/// since no clip is kept. Gate 2's clip shows them for the same options (`crate::readback`).
pub fn table(log: &str, capture: &Capture) -> Vec<Row> {
    let mut rows: Vec<Row> = proofs(log, capture)
        .into_iter()
        .map(|(option, id, there)| Row {
            option,
            status: if there {
                Status::Verified
            } else {
                Status::Failed
            },
            source: Proof::Log,
            evidence: if there {
                "the log's lines are there".to_owned()
            } else {
                id.to_owned()
            },
        })
        .collect();
    let options = encoder_args(capture);
    let shown = |option: &str| ["-pix_fmt", "-c:v"].contains(&option);
    rows.extend(options.chunks(2).filter(|o| !shown(&o[0])).map(|o| Row {
        option: o.join(" "),
        status: Status::NotReadBack,
        source: Proof::None,
        evidence: "no clip is kept to read it from".to_owned(),
    }));
    rows
}

/// The pictures FFmpeg has encoded, by the last whole report in its `progress` file.
pub fn pictures(progress: &str) -> u64 {
    let whole = progress.rsplit_once('\n').map_or("", |(whole, _)| whole);
    let last = whole.lines().rev().find_map(|l| l.strip_prefix("frame="));
    last.and_then(|n| n.trim().parse().ok()).unwrap_or(0)
}

/// FFmpeg's count of encoded pictures over a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pulse {
    first: (Duration, u64),
    last: (Duration, u64),
}

impl Pulse {
    /// The count was seen to rise to `pictures` at `now`.
    pub fn new(now: Duration, pictures: u64) -> Pulse {
        Pulse {
            first: (now, pictures),
            last: (now, pictures),
        }
    }

    /// Takes the count at `now`: whether it still rises.
    pub fn beats(&mut self, now: Duration, pictures: u64) -> bool {
        if pictures > self.last.1 {
            self.last = (now, pictures);
        }
        now.saturating_sub(self.last.0) < STALL
    }

    /// The pictures encoded a second, between the first time the count rose and the last.
    pub fn per_second(&self) -> Option<f64> {
        let seconds = self.last.0.saturating_sub(self.first.0).as_secs_f64();
        let pictures = self.last.1.saturating_sub(self.first.1) as f64;
        (seconds > 0.0).then(|| cents(pictures / seconds))
    }
}

/// Two decimals.
fn cents(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// What the capture delivered over a whole recording, by the last line of FFmpeg's `fps` filter,
/// which makes 60 pictures a second out of whatever comes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Delivery {
    /// The pictures Windows delivered.
    pub delivered: u64,
    /// The pictures that went to the encoder.
    pub encoded: u64,
    /// Delivered pictures that no 60th of a second needed.
    pub dropped: u64,
    /// Pictures shown again because no new one had come.
    pub duplicated: u64,
    /// The new pictures in a second of the recording: 60, less those shown again.
    pub new_per_second: f64,
}

/// Reads that line in `log`: `F frames in, F frames out; F frames dropped, F frames duplicated.`
pub fn delivery(log: &str) -> Option<Delivery> {
    let line = log
        .lines()
        .rev()
        .find(|l| l.contains(" frames in, ") && l.contains(" frames duplicated."))?;
    let line = line.rsplit_once("] ").map_or(line, |(_, counts)| counts);
    let numbers: Vec<u64> = line
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|word| word.parse().ok())
        .collect();
    let [delivered, encoded, dropped, duplicated] = numbers[..] else {
        return None;
    };
    let new = encoded.checked_sub(duplicated).filter(|_| encoded > 0)?;
    Some(Delivery {
        delivered,
        encoded,
        dropped,
        duplicated,
        new_per_second: cents(f64::from(FPS) * new as f64 / encoded as f64),
    })
}

/// PresentMon's arguments for a recording of process `pid` into `csv`, without the program
/// (research 17 §4.4).
pub fn presentmon_args(pid: u32, csv: &str, seconds: u32) -> Vec<String> {
    [
        "--process_id",
        &pid.to_string(),
        "--output_file",
        csv,
        "--session_name",
        SESSION,
        "--stop_existing_session",
        "--delay",
        &DELAY_S.to_string(),
        "--timed",
        &seconds.to_string(),
        "--terminate_after_timed",
        "--no_console_stats",
        "--qpc_time",
        "--track_frame_type",
        "--track_gpu_video",
        "--no_track_input",
    ]
    .map(String::from)
    .to_vec()
}

/// PresentMon's arguments that stop Kairo's trace session, whoever left it.
pub const STOP_SESSION_ARGS: [&str; 3] =
    ["--session_name", SESSION, "--terminate_existing_session"];

/// What PresentMon's stop of the session came to: whether there was one. Its exit code 7 means
/// "none" and "couldn't", and only its `text` says which (research 17 §4.5).
pub fn session_stopped(code: Option<i32>, text: &str) -> Result<bool, Outcome> {
    match code {
        Some(0) => Ok(true),
        Some(7) if text.contains("no existing sessions found") => Ok(false),
        _ => Err(Outcome::new(
            exit::REFUSED,
            "a leftover KairoBench trace session couldn't be stopped",
        )),
    }
}

/// How PresentMon's recording of a run went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct Recording {
    /// PresentMon's exit code; none if it was killed.
    pub exit_code: Option<i32>,
    /// Whether the harness killed it.
    pub killed: bool,
    /// Whether it said that it started recording, and that it stopped.
    pub said_both: bool,
    /// Whether Windows dropped events, so frames may be missing.
    pub events_lost: bool,
    /// The CSV's size, if there is one: PresentMon makes it at the first frame.
    pub csv_bytes: Option<u64>,
    /// Whether the CSV ends with a whole line.
    pub csv_whole: bool,
    /// The last line of its standard error.
    pub message: Option<String>,
}

impl Recording {
    /// Keeps what PresentMon printed: `out` and `err`.
    pub fn said(&mut self, out: &str, err: &str) {
        self.said_both = out.contains("Started recording.") && out.contains("Stopped recording.");
        self.events_lost = [
            "ETW buffers were lost",
            "ETW events were lost",
            "overflowed present events",
        ]
        .iter()
        .any(|lost| err.contains(lost));
        self.message = last_line(err);
    }

    /// Whether it can count.
    pub fn outcome(&self) -> RunOutcome {
        match self.exit_code {
            // A bad command line, or no session: Windows refused it, or another program has it.
            Some(1 | 6) => RunOutcome::NoTrace,
            Some(0) if self.said_both && self.csv_bytes.is_none() => RunOutcome::NoFrames,
            Some(0) if self.said_both && self.csv_whole => {
                if self.events_lost {
                    RunOutcome::EventsLost
                } else {
                    RunOutcome::Ok
                }
            }
            _ => RunOutcome::NotRecorded,
        }
    }
}

/// How a run went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// Measured.
    Ok,
    /// Void: the game wasn't in front all the time.
    NotInFront,
    /// Void: FFmpeg ended before the run did.
    CaptureEnded,
    /// Void: FFmpeg's picture count stood still.
    CaptureStalled,
    /// Void: FFmpeg didn't end as told, so its counts are missing.
    CaptureStuck,
    /// Void: PresentMon's recording is missing or cut short.
    NotRecorded,
    /// Void: Windows dropped some of the events that PresentMon counts.
    EventsLost,
    /// The game ended.
    GameEnded,
    /// FFmpeg delivered nothing from the start.
    NoCapture,
    /// FFmpeg didn't record as it was told.
    OtherCapture,
    /// PresentMon couldn't start its trace session.
    NoTrace,
    /// PresentMon recorded, but Windows told it of no frame of the game that reached the screen.
    NoFrames,
}

/// What the job does after a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The next run.
    Go,
    /// This one again.
    Repeat,
    /// Nothing more: why.
    Stop(Outcome),
}

/// What the job does after a run that went like `outcome`, with `repeats` done so far. A void run is
/// done again in its place, so the pairs stay neighbours. What would only happen again ends the job
/// at once, and so does a third void run: its pair would be missing, and without it nothing can be
/// judged.
pub fn next(outcome: RunOutcome, repeats: u32) -> Next {
    let fail = |reason| Next::Stop(Outcome::new(exit::FAILED, reason));
    let void = match outcome {
        RunOutcome::Ok => return Next::Go,
        RunOutcome::GameEnded => return fail("the game ended during the comparison"),
        RunOutcome::NoCapture => return fail("FFmpeg delivered no pictures: its log says why"),
        RunOutcome::OtherCapture => {
            return Next::Stop(Outcome::new(
                exit::READBACK,
                "FFmpeg didn't record as it was told: nothing of it counts",
            ));
        }
        RunOutcome::NoTrace => return fail("PresentMon couldn't start its trace session"),
        RunOutcome::NoFrames => return fail("PresentMon saw no frame of the game"),
        RunOutcome::NotInFront => "the game wasn't in front all the time",
        RunOutcome::CaptureEnded => "FFmpeg ended in the middle",
        RunOutcome::CaptureStalled => "FFmpeg's picture count stood still for 3 s",
        RunOutcome::CaptureStuck => "FFmpeg didn't end as it was told",
        RunOutcome::NotRecorded => "PresentMon's recording is missing or cut short",
        RunOutcome::EventsLost => "Windows dropped some of the events that PresentMon counts",
    };
    if repeats < REPEATS_MAX {
        return Next::Repeat;
    }
    Next::Stop(Outcome::new(exit::FAILED, "a third run was void").with(void.to_owned()))
}

/// Whether the game has left the front: two looks in a row say so. One alone may fall between two
/// of the game's own windows, when Windows names none.
#[derive(Debug, Clone, Copy, Default)]
pub struct Watch {
    away: u32,
}

impl Watch {
    /// Takes a look: whether the game has left the front.
    pub fn left(&mut self, in_front: bool) -> bool {
        self.away = if in_front { 0 } else { self.away + 1 };
        self.away >= 2
    }
}

/// Waits until the game has been in front for a while without a break.
#[derive(Debug, Clone, Copy)]
pub struct Settle {
    long: Duration,
    since: Option<Duration>,
}

impl Settle {
    /// A wait for `long`.
    pub fn new(long: Duration) -> Settle {
        Settle { long, since: None }
    }

    /// Takes a look at `now`: whether it has been long enough.
    pub fn look(&mut self, in_front: bool, now: Duration) -> bool {
        if !in_front {
            self.since = None;
            return false;
        }
        now.saturating_sub(*self.since.get_or_insert(now)) >= self.long
    }
}

/// Which of the `screens` the `window` is on: the one that holds the most of it.
pub fn screen_of(window: Rect, screens: &[Rect]) -> Option<usize> {
    let shared = |screen: &Rect| {
        let part = Rect {
            left: window.left.max(screen.left),
            top: window.top.max(screen.top),
            right: window.right.min(screen.right),
            bottom: window.bottom.min(screen.bottom),
        };
        u64::from(part.width()) * u64::from(part.height())
    };
    let areas = screens.iter().map(shared).enumerate();
    let (index, area) = areas.max_by_key(|(_, area)| *area)?;
    (area > 0).then_some(index)
}

/// What was asked. The game's file name is what the owner typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asked {
    /// The game's file name.
    pub game: String,
    /// `window` or `monitor`.
    pub target: &'static str,
    /// `h264_amf` or `h264_mf`.
    pub encoder: &'static str,
    /// `game`, or `test` for a rehearsal.
    pub picture: &'static str,
    /// How long each recording is.
    pub seconds: u32,
}

/// The plan of the runs, for whoever reads the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// The runs in order, `a` or `b`.
    pub order: String,
    /// The pairs, as places in `order` from 1: A's run, then B's.
    pub pairs: [(usize, usize); 3],
    /// Before each run, how long nothing of ours runs.
    pub gap_s: u32,
    /// PresentMon's delay.
    pub delay_s: u32,
    /// How many void runs may be done again.
    pub repeats_max: u32,
    /// The recording: `1920x1080@60`.
    pub output: String,
    /// Its average rate.
    pub rate: &'static str,
    /// Its peak.
    pub peak: &'static str,
}

impl Plan {
    fn new() -> Plan {
        let ((width, height), (rate, peak)) = (SIZE, RECOMMENDED_RATES);
        Plan {
            order: ORDER.iter().map(|c| c.letter()).collect(),
            pairs: PAIRS,
            gap_s: GAP_S,
            delay_s: DELAY_S,
            repeats_max: REPEATS_MAX,
            output: format!("{width}x{height}@{FPS}"),
            rate,
            peak,
        }
    }
}

/// The game's window and the screen it is on, as the runs began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Scene {
    /// The window's size.
    pub window: (u32, u32),
    /// The screen's refresh rate, in mHz.
    pub refresh_mhz: Option<u64>,
    /// Whether the screen is in HDR: FFmpeg then records its SDR version, and the engine will have
    /// more to do.
    pub hdr: bool,
    /// How often Windows may deliver a picture, in 100 ns.
    pub interval_hns: i64,
}

/// A B run's recording.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct CaptureFacts {
    /// FFmpeg's exit code; none if it was killed.
    pub exit_code: Option<i32>,
    /// Whether the harness killed it.
    pub killed: bool,
    /// What its log lacks.
    pub problems: Vec<&'static str>,
    /// The pictures encoded a second while PresentMon ran.
    pub encoded_per_second: Option<f64>,
    /// What the capture delivered.
    pub delivery: Option<Delivery>,
    /// Whether Windows kept its yellow border around the game.
    pub border: bool,
    /// The last line of its log, when it went wrong.
    pub message: Option<String>,
}

/// One run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunFacts {
    /// Its place in the order, from 1.
    pub n: usize,
    /// What it measures.
    pub condition: Condition,
    /// 1, or more for a repeat.
    pub attempt: u32,
    /// How it went.
    pub outcome: RunOutcome,
    /// How long it took, without its gap.
    pub seconds: f64,
    /// The name its files start with.
    pub files: String,
    /// PresentMon's part.
    pub recording: Option<Recording>,
    /// FFmpeg's, in B.
    pub capture: Option<CaptureFacts>,
}

/// `harness.json` of a `compare` run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompareReport {
    /// The format's version: 1.
    pub kairo_harness: u32,
    /// The verb that wrote it: `compare`.
    pub verb: &'static str,
    /// This program's version.
    pub tool: &'static str,
    /// The run's id.
    pub run_id: String,
    /// When it started, UTC.
    pub started_utc: String,
    /// When it ended, UTC.
    pub ended_utc: String,
    /// The exit code.
    pub exit_code: u8,
    /// Why, with no PC detail.
    pub reason: String,
    /// What was asked.
    pub request: Asked,
    /// The runs' plan.
    pub plan: Plan,
    /// The game's window and screen.
    pub scene: Option<Scene>,
    /// FFmpeg's build.
    pub ffmpeg: Pin,
    /// Whether an earlier job had left its trace session running.
    pub leftover_session: bool,
    /// kairo-tone's exit codes: one beep before the runs, two after. 4 is a PC without sound.
    pub tones: Vec<Option<i32>>,
    /// Each phase.
    pub phases: Vec<PhaseRecord>,
    /// Every run, void ones included, in the order they happened.
    pub runs: Vec<RunFacts>,
    /// How many of them are repeats.
    pub repeats: u32,
    /// The read-back table of the first B run.
    pub readback: Vec<Row>,
    /// Its counts.
    pub readback_counts: Counts,
    /// What pruning did.
    pub prune: Pruned,
    /// The files in the run folder.
    pub files: Vec<String>,
}

impl CompareReport {
    /// A report of a run that has just started.
    pub fn new(run_id: &str, started_utc: String, request: Asked) -> CompareReport {
        CompareReport {
            kairo_harness: 1,
            verb: "compare",
            tool: env!("CARGO_PKG_VERSION"),
            run_id: run_id.to_owned(),
            started_utc,
            ended_utc: String::new(),
            exit_code: exit::INTERNAL,
            reason: String::new(),
            request,
            plan: Plan::new(),
            scene: None,
            ffmpeg: Pin::default(),
            leftover_session: false,
            tones: Vec::new(),
            phases: Vec::new(),
            runs: Vec::new(),
            repeats: 0,
            readback: Vec::new(),
            readback_counts: Counts::default(),
            prune: Pruned::default(),
            files: Vec::new(),
        }
    }

    /// Records `phase`: how long it took and how it went.
    pub fn phase(&mut self, phase: Phase, seconds: f64, outcome: PhaseOutcome) {
        self.phases.push(PhaseRecord {
            name: phase.name(),
            limit_s: phase.limit_s(self.request.seconds),
            seconds: (seconds * 1_000.0).round() / 1_000.0,
            outcome,
        });
    }

    /// Adds the phases that never ran, each in its place: the last beeps come after runs that
    /// failed, too.
    pub fn skip_the_rest(&mut self) {
        let ran = std::mem::take(&mut self.phases);
        for phase in Phase::ALL {
            match ran.iter().find(|p| p.name == phase.name()) {
                Some(record) => self.phases.push(record.clone()),
                None => self.phase(phase, 0.0, PhaseOutcome::Skipped),
            }
        }
    }

    /// Keeps the read-back table of the first recording that got as far as delivering.
    pub fn read_back(&mut self, rows: Vec<Row>) {
        if self.readback.is_empty() {
            self.readback_counts = counts(&rows);
            self.readback = rows;
        }
    }

    /// The JSON text.
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// Writes the report into `folder`, whole or not at all.
    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        write_report(folder, &self.json())
    }

    /// The summary for standard output: no game, screen, size or message.
    pub fn summary(&self) -> String {
        let mut text = summary_head(&self.run_id, self.exit_code, &self.reason, &self.phases);
        for run in &self.runs {
            let how = serde_json::to_value(run.outcome).unwrap_or_default();
            let how = how.as_str().unwrap_or_default().replace('_', " ");
            let letter = run.condition.letter().to_ascii_uppercase();
            let _ = write!(text, "run {} {letter}: {how}", run.n);
            let delivery = run.capture.as_ref().and_then(|c| c.delivery);
            if let Some(d) = delivery {
                let _ = write!(text, ", {:.1} new pictures a second", d.new_per_second);
            }
            text.push('\n');
        }
        let _ = writeln!(text, "files: {}", self.files.join(", "));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{self, Command};
    use crate::report::REPORT;

    const fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn the_order_is_abbaab_and_the_pairs_are_neighbours() {
        let order: String = ORDER.iter().map(|c| c.letter()).collect();
        assert_eq!(order, "abbaab");
        let mut used = Vec::new();
        for (a, b) in PAIRS {
            assert_eq!(ORDER[a - 1], Condition::Alone, "run {a}");
            assert_eq!(ORDER[b - 1], Condition::Recorded, "run {b}");
            assert_eq!(a.abs_diff(b), 1, "runs {a} and {b}");
            used.extend([a, b]);
        }
        used.sort_unstable();
        assert_eq!(used, [1, 2, 3, 4, 5, 6], "each run is in one pair");
        // Neither side always comes first.
        assert!(PAIRS.iter().any(|(a, b)| a < b) && PAIRS.iter().any(|(a, b)| b < a));
    }

    #[test]
    fn the_limits_fit_the_job_and_the_job_fits_20_minutes() {
        // pc gives kairo-devrun this number; change both together.
        let pc = include_str!("../../../tools/mac/pc");
        assert!(pc.contains("max=$((8 * seconds + 720))"), "tools/mac/pc");
        for seconds in SECONDS_MIN..=SECONDS {
            assert_eq!(max_seconds(seconds), 8 * seconds + 720);
            // A kill waits up to 2 s more. In a run there may be three (PresentMon, the one that
            // stops its session, FFmpeg), but each makes it void, and a third void run is the last.
            // Then the tones', the setup's and the end's, which stops the session once more.
            let kills = 3 * (REPEATS_MAX + 1) + 4;
            assert!(total_limit_s(seconds) + 2 * kills + STOP_S < max_seconds(seconds));
        }
        assert_eq!(max_seconds(SECONDS), 20 * 60);
        // Without a repeat or a wait, about 8 minutes: 448 s on GitHub's Windows machine, where
        // FFmpeg was up within 3 s.
        let usual = ORDER.len() as u32 * (GAP_S + DELAY_S + SECONDS + 2);
        assert!((420..=480).contains(&usual), "{usual}");
        let names = ["setup", "game", "tone", "runs", "done"];
        assert_eq!(Phase::ALL.map(Phase::name), names);
    }

    fn capture() -> Capture {
        Capture {
            target: Target::Window,
            window: 263_330,
            hmonitor: 65_539,
            adapter_index: 1,
            device: "abcd:1234".to_owned(),
            interval_hns: 83_333,
            encoder: Encoder::Amf,
            picture: Picture::Game,
            seconds: 60,
        }
    }

    #[test]
    fn a_game_is_recorded_on_the_graphics_card_word_for_word() {
        let line = ffmpeg_args(&capture()).join(" ");
        assert_eq!(
            line,
            "-hide_banner -loglevel verbose -nostats -progress pipe:1 -stats_period 1 \
             -init_hw_device d3d11va=kd:1 -filter_hw_device kd -filter_complex \
             gfxcapture=hwnd=263330:max_framerate=10000000/83333:capture_cursor=0:\
             display_border=0,fps=60,scale_d3d11=width=1920:height=1080:format=nv12,\
             setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv[v] \
             -map [v] -t 118 -fps_mode cfr -r 60 -pix_fmt d3d11 \
             -c:v h264_amf -usage transcoding -quality balanced -rc vbr_peak -b:v 25M \
             -maxrate 40M -bufsize 40M -rc_init_occupancy 30000000 -g 60 -vbaq 1 -preanalysis 0 \
             -high_motion_quality_boost_enable 0 -preencode 0 -bf 0 -max_b_frames 0 \
             -frame_skipping 0 -filler_data 0 -coder cabac -profile:v high -header_spacing 60 \
             -async_depth 4 -f null -"
        );
        // Nothing takes the pictures through the PC's memory, and a q can end it.
        for word in [
            "hwdownload",
            "hwupload",
            "format=bgra",
            "scale=",
            "-nostdin",
        ] {
            assert!(!line.contains(word), "{word}");
        }
    }

    #[test]
    fn the_other_target_encoder_and_picture_change_only_their_part() {
        let amf = ffmpeg_args(&capture()).join(" ");
        let with = |change: &dyn Fn(&mut Capture)| {
            let mut c = capture();
            change(&mut c);
            ffmpeg_args(&c).join(" ")
        };
        let monitor = with(&|c| c.target = Target::Monitor);
        assert_eq!(monitor, amf.replace("hwnd=263330", "hmonitor=65539"));
        let (head, _) = amf.split_once("-pix_fmt").unwrap();
        let mf = with(&|c| c.encoder = Encoder::Mf);
        assert_eq!(
            mf.strip_prefix(head).unwrap(),
            "-pix_fmt d3d11 -c:v h264_mf -hw_encoding 1 -rate_control pc_vbr \
             -scenario camera_record -b:v 25M -maxrate 40M -bufsize 40M -g 60 -bf 0 \
             -profile:v 100 -f null -"
        );
        let test = with(&|c| (c.encoder, c.picture) = (Encoder::Mf, Picture::Test));
        assert!(test.contains(
            "-filter_complex testsrc2=size=1920x1080:rate=60,realtime,fps=60,format=nv12,setparams="
        ));
        assert!(test.contains("-pix_fmt nv12 -c:v h264_mf -hw_encoding 0 "));
        assert!(!test.contains("d3d11"), "{test}");
    }

    /// Windows sign-extends a handle, and FFmpeg refuses a negative number.
    #[test]
    fn a_handle_is_given_as_its_lower_32_bits() {
        let mut c = capture();
        (c.window, c.hmonitor) = (-1_598_550_212, -2);
        assert!(ffmpeg_args(&c).join(" ").contains("=hwnd=2696417084:"));
        c.target = Target::Monitor;
        assert!(ffmpeg_args(&c).join(" ").contains("=hmonitor=4294967294:"));
    }

    /// FFmpeg outlives every step of its run by its own limit, so it never ends one early.
    #[test]
    fn ffmpegs_own_limit_is_past_the_run() {
        for seconds in [SECONDS_MIN, SECONDS] {
            let mut c = capture();
            c.seconds = seconds;
            let args = ffmpeg_args(&c);
            let at = args.iter().position(|a| a == "-t").unwrap();
            let limit: u32 = args[at + 1].parse().unwrap();
            assert!(limit > CAPTURE_UP_S + presentmon_limit_s(seconds) + STOP_S);
        }
    }

    /// The engine sets how often Windows may deliver by this rule, so the comparison must too.
    #[test]
    fn the_capture_runs_as_often_as_the_engines() {
        use kairo_capture::interval::rule_hns;
        use kairo_core::timeline::FrameRate;
        let rates = (0..=1_000_000).step_by(997);
        for mhz in rates.chain([1, 59_940, 60_000, 179_960, 359_979, u64::MAX]) {
            let engine = rule_hns(Some(mhz), FrameRate::Fps60);
            assert_eq!(interval_hns(Some(mhz)), engine, "{mhz} mHz");
        }
        assert_eq!(interval_hns(None), rule_hns(None, FrameRate::Fps60));
    }

    #[test]
    fn presentmon_records_the_games_process_only() {
        assert_eq!(
            presentmon_args(4_321, "run1a-1.csv", 60).join(" "),
            "--process_id 4321 --output_file run1a-1.csv --session_name KairoBench \
             --stop_existing_session --delay 5 --timed 60 --terminate_after_timed \
             --no_console_stats --qpc_time --track_frame_type --track_gpu_video --no_track_input"
        );
        assert_eq!(
            STOP_SESSION_ARGS.join(" "),
            "--session_name KairoBench --terminate_existing_session"
        );
        // The bootstrap installs the file of this name.
        let bootstrap = include_str!("../../../tools/pc/bootstrap.ps1");
        assert!(
            bootstrap.contains(&format!("'{PRESENTMON}'")),
            "{PRESENTMON}"
        );
    }

    /// A recording's log with every line it must have, made-up ids throughout.
    const LOG: &str = "\
[AVHWDeviceContext @ 0x10] Selecting d3d11va adapter 1
[AVHWDeviceContext @ 0x10] Using device abcd:1234 (Test GPU).
[Parsed_gfxcapture_0 @ 0x20] Using provided hw_device_ctx
Stream mapping:
  setparams:default -> Stream #0:0 (h264_amf)
[enc:h264_amf @ 0x30] Using input frames context (format d3d11) with h264_amf encoder.
[h264_amf @ 0x30] AMF via D3D11.
Output #0, null, to 'pipe:':
  Stream #0:0: Video: h264 (High), d3d11(tv, bt709, progressive), 1920x1080, q=2-31, 25000 kb/s
";

    #[test]
    fn a_recording_as_told_has_no_problem() {
        assert_eq!(problems(LOG, &capture()), Vec::<&str>::new());
        // Windows' own encoder doesn't say where its pictures come from.
        let mut mf = capture();
        mf.encoder = Encoder::Mf;
        let log = LOG.replace("h264_amf", "h264_mf").replace("AMF via", "");
        assert_eq!(problems(&log, &mf), Vec::<&str>::new());
        // The rehearsal's picture never sees the graphics card.
        mf.picture = Picture::Test;
        let log = "Stream mapping:\n  setparams:default -> Stream #0:0 (h264_mf)\n\
                   Output #0, null, to 'pipe:':\n  Stream #0:0: Video: h264 (High), \
                   nv12(tv, bt709, progressive), 1920x1080, q=2-31\n";
        assert_eq!(problems(log, &mf), Vec::<&str>::new());
        assert_eq!(problems(log, &capture()).len(), 5);
    }

    #[test]
    fn each_missing_line_is_its_own_problem() {
        for (from, to, problem) in [
            ("adapter 1", "adapter 0", "other_adapter"),
            ("abcd:1234", "abcd:9999", "other_adapter"),
            (
                "Using provided hw_device_ctx",
                "Created internal hw_device_ctx",
                "capture_device_not_shared",
            ),
            (
                "(format d3d11)",
                "(format cuda)",
                "amf_not_on_the_capture_device",
            ),
            (
                "AMF via D3D11.",
                "AMF via D3D12.",
                "amf_not_on_the_capture_device",
            ),
            (
                "Stream #0:0 (h264_amf)",
                "Stream #0:0 (h264_mf)",
                "not_mapped_to_encoder",
            ),
            // Through the PC's memory after all.
            ("d3d11(tv, bt709", "nv12(tv, bt709", "other_pictures"),
            ("d3d11(tv, bt709", "d3d11(pc, gbr", "other_pictures"),
            ("1920x1080", "2560x1440", "other_size"),
            (
                "Stream mapping:",
                "Codec AVOption coder has not been used for any stream\nStream mapping:",
                "unused_option",
            ),
        ] {
            let log = LOG.replace(from, to);
            assert_ne!(log, LOG, "{from}");
            assert_eq!(problems(&log, &capture()), [problem], "{to}");
        }
        assert_eq!(problems("", &capture()).len(), 6);
    }

    #[test]
    fn the_table_shows_every_option_and_what_proves_it() {
        let rows = table(LOG, &capture());
        let c = counts(&rows);
        assert_eq!((c.verified, c.failed, c.unknown), (7, 0, 0));
        // Every option of the encoder's is in it once, as its command line gives it.
        let args = encoder_args(&capture());
        for option in args.chunks(2) {
            let option = option.join(" ");
            let found = rows.iter().filter(|r| r.option == option).count();
            assert_eq!(found, 1, "{option}");
        }
        assert_eq!(c.not_read_back, args.len() / 2 - 2);
        let failed = table(&LOG.replace("1920x1080", "1280x720"), &capture());
        let failed: Vec<_> = failed
            .iter()
            .filter(|r| r.status == Status::Failed)
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].evidence, "other_size");
        // Nothing in it names the graphics card.
        let text = serde_json::to_string(&rows).unwrap();
        assert!(
            !text.contains("abcd") && !text.contains("Test GPU"),
            "{text}"
        );
    }

    #[test]
    fn the_picture_count_comes_from_the_last_whole_report() {
        let block = |n: u32, end: &str| format!("frame={n}\nfps=60.0\nprogress={end}\n");
        assert_eq!(pictures(""), 0);
        assert_eq!(pictures(&block(61, "continue")), 61);
        let two = block(61, "continue") + &block(121, "end");
        assert_eq!(pictures(&two), 121);
        // Read while FFmpeg writes: a number that is cut isn't one.
        assert_eq!(pictures(&(two.clone() + "frame=18")), 121);
        assert_eq!(pictures(&(two + "frame=181\n")), 181);
        assert_eq!(pictures("frame=N/A\n"), 0);
    }

    #[test]
    fn a_capture_that_stands_still_for_3_s_has_stalled() {
        let mut pulse = Pulse::new(secs(2), 60);
        assert!(pulse.beats(secs(3), 120));
        assert!(pulse.beats(secs(5), 120), "2 s: a slow report");
        assert!(!pulse.beats(secs(6), 120), "3 s");
        // It rises again: alive.
        assert!(pulse.beats(secs(6), 121));
        assert!(!pulse.beats(secs(9), 100), "never backwards");
    }

    #[test]
    fn the_encoded_rate_is_taken_between_two_rises() {
        let mut pulse = Pulse::new(secs(2), 60);
        assert_eq!(pulse.per_second(), None);
        for s in 3..=12 {
            assert!(pulse.beats(secs(s), 60 + (s - 2) * 48));
        }
        assert_eq!(pulse.per_second(), Some(48.0));
        // Looks without a new count change nothing.
        assert!(pulse.beats(secs(14), 540));
        assert_eq!(pulse.per_second(), Some(48.0));
    }

    #[test]
    fn what_was_delivered_is_in_the_filters_last_line() {
        let line = |counts: &str| format!("[Parsed_fps_1 @ 0x1f2e3d4c] {counts}\n[out] x\n");
        let of = |counts: &str| delivery(&line(counts));
        let fast = "9120 frames in, 4560 frames out; 4560 frames dropped, 0 frames duplicated.";
        assert_eq!(
            of(fast),
            Some(Delivery {
                delivered: 9_120,
                encoded: 4_560,
                dropped: 4_560,
                duplicated: 0,
                new_per_second: 60.0,
            })
        );
        // A game at 45 fps: every fourth picture is one shown again.
        let slow = "3420 frames in, 4560 frames out; 0 frames dropped, 1140 frames duplicated.";
        assert_eq!(of(slow).unwrap().new_per_second, 45.0);
        // The last such line counts, and one that isn't whole doesn't.
        let both = line(slow) + &line(fast);
        assert_eq!(delivery(&both), of(fast));
        for bad in [
            "",
            "0 frames in, 0 frames out; 0 frames dropped, 0 frames duplicated.",
            "1 frames in, 2 frames out; 0 frames dropped, 3 frames duplicated.",
            "3420 frames in, 4560 frames out; 0 frames dropped",
        ] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }

    fn recorded() -> Recording {
        let mut r = Recording {
            exit_code: Some(0),
            csv_bytes: Some(2_000_000),
            csv_whole: true,
            ..Recording::default()
        };
        let warning =
            "warning: PresentMon requires elevated privilege in order to query processes\n";
        r.said("Started recording.\r\nStopped recording.\r\n", warning);
        r
    }

    #[test]
    fn a_recording_counts_only_when_it_is_whole() {
        // The warning about privileges is expected (research 17 §4.4).
        assert_eq!(recorded().outcome(), RunOutcome::Ok);
        let with = |change: &dyn Fn(&mut Recording)| {
            let mut r = recorded();
            change(&mut r);
            r.outcome()
        };
        // PresentMon's 0 also ends a run without a frame, and no frame means no file.
        let empty = |r: &mut Recording| (r.csv_bytes, r.csv_whole) = (None, false);
        assert_eq!(with(&empty), RunOutcome::NoFrames);
        let cut_short = |r: &mut Recording| {
            empty(r);
            r.said("Started recording.\n", "");
        };
        assert_eq!(with(&cut_short), RunOutcome::NotRecorded);
        assert_eq!(with(&|r| r.csv_whole = false), RunOutcome::NotRecorded);
        assert_eq!(
            with(&|r| r.said("Started recording.\n", "")),
            RunOutcome::NotRecorded
        );
        assert_eq!(
            with(&|r| (r.exit_code, r.killed) = (None, true)),
            RunOutcome::NotRecorded
        );
        for lost in [
            "warning: 12 ETW buffers were lost.",
            "warning: 3 ETW events were lost.",
            "warning: 1 overflowed present events",
        ] {
            let both = "Started recording.\nStopped recording.\n";
            assert_eq!(with(&|r| r.said(both, lost)), RunOutcome::EventsLost);
        }
        for code in [1, 6] {
            assert_eq!(with(&|r| r.exit_code = Some(code)), RunOutcome::NoTrace);
        }
    }

    #[test]
    fn a_void_run_is_done_again_twice_in_all() {
        for void in [
            RunOutcome::NotInFront,
            RunOutcome::CaptureEnded,
            RunOutcome::CaptureStalled,
            RunOutcome::CaptureStuck,
            RunOutcome::NotRecorded,
            RunOutcome::EventsLost,
        ] {
            assert_eq!(next(void, 0), Next::Repeat, "{void:?}");
            assert_eq!(next(void, 1), Next::Repeat, "{void:?}");
            let Next::Stop(o) = next(void, 2) else {
                panic!("{void:?}: a third repeat");
            };
            assert_eq!(o.code, exit::FAILED);
            assert!(o.text().starts_with("a third run was void: "), "{o:?}");
        }
        // A measured run needs none, however many there were.
        assert_eq!(next(RunOutcome::Ok, 0), Next::Go);
        assert_eq!(next(RunOutcome::Ok, 2), Next::Go);
    }

    #[test]
    fn what_would_only_happen_again_ends_the_job_at_once() {
        for (outcome, code) in [
            (RunOutcome::GameEnded, exit::FAILED),
            (RunOutcome::NoCapture, exit::FAILED),
            (RunOutcome::NoTrace, exit::FAILED),
            (RunOutcome::NoFrames, exit::FAILED),
            (RunOutcome::OtherCapture, exit::READBACK),
        ] {
            let Next::Stop(o) = next(outcome, 0) else {
                panic!("{outcome:?} is tried again");
            };
            assert_eq!((o.code, o.figures), (code, None), "{outcome:?}");
        }
    }

    #[test]
    fn a_leftover_session_is_stopped_or_the_job_refuses() {
        assert_eq!(session_stopped(Some(0), ""), Ok(true));
        let none = "error: no existing sessions found: KairoBench";
        assert_eq!(session_stopped(Some(7), none), Ok(false));
        for (code, text) in [
            (Some(7), "error: failed to terminate existing session"),
            (Some(7), ""),
            (Some(6), none),
            (None, none),
        ] {
            let o = session_stopped(code, text).unwrap_err();
            assert_eq!(o.code, exit::REFUSED, "{code:?} {text}");
        }
    }

    #[test]
    fn the_game_has_left_the_front_after_two_looks() {
        let mut watch = Watch::default();
        assert!(!watch.left(true) && !watch.left(false) && !watch.left(true));
        assert!(!watch.left(false));
        assert!(watch.left(false), "two in a row");
        assert!(watch.left(false) && !watch.left(true));
    }

    #[test]
    fn the_game_must_stay_in_front_without_a_break() {
        let mut settle = Settle::new(secs(3));
        assert!(!settle.look(true, secs(10)));
        assert!(!settle.look(true, secs(12)));
        assert!(settle.look(true, secs(13)));
        // Away for one look: from the start again.
        assert!(!settle.look(false, secs(14)));
        assert!(!settle.look(true, secs(15)));
        assert!(!settle.look(true, secs(17)));
        assert!(settle.look(true, secs(18)));
    }

    #[test]
    fn the_screen_is_the_one_that_holds_most_of_the_window() {
        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        let screens = [rect(0, 0, 2560, 1440), rect(2560, 0, 5120, 1440)];
        assert_eq!(screen_of(rect(0, 0, 2560, 1440), &screens), Some(0));
        assert_eq!(screen_of(rect(2560, 0, 5120, 1440), &screens), Some(1));
        // A maximised window reaches over the edge.
        assert_eq!(screen_of(rect(2552, -8, 5128, 1448), &screens), Some(1));
        assert_eq!(screen_of(rect(1000, 0, 2700, 900), &screens), Some(0));
        assert_eq!(
            screen_of(rect(-32_000, -32_000, -31_840, -31_972), &screens),
            None
        );
        assert_eq!(screen_of(rect(0, 0, 100, 100), &[]), None);
    }

    fn run(n: usize, attempt: u32, outcome: RunOutcome) -> RunFacts {
        let condition = ORDER[n - 1];
        let mut recording = recorded();
        recording.message = Some("a detail of the PC".to_owned());
        RunFacts {
            n,
            condition,
            attempt,
            outcome,
            seconds: 68.4,
            files: stem(n, condition, attempt),
            recording: Some(recording),
            capture: (condition == Condition::Recorded).then(|| CaptureFacts {
                exit_code: Some(0),
                encoded_per_second: Some(60.0),
                delivery: delivery(
                    "[f] 9120 frames in, 4560 frames out; 4560 frames dropped, 0 frames duplicated.",
                ),
                message: Some("a detail of the PC".to_owned()),
                ..CaptureFacts::default()
            }),
        }
    }

    fn report() -> CompareReport {
        let line = "compare --run-id compare-20261227-201500 --game MyGame-Win64-Shipping.exe";
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let Ok(Command::Compare(request)) = cli::parse(&words) else {
            panic!("{line}");
        };
        let started = "2026-12-27T20:15:00.000Z".to_owned();
        let mut r = CompareReport::new(&request.run_id, started, request.asked());
        r.exit_code = exit::OK;
        r.reason = "six runs were measured".to_owned();
        r.scene = Some(Scene {
            window: (2_560, 1_440),
            refresh_mhz: Some(179_960),
            hdr: true,
            interval_hns: 83_333,
        });
        for phase in Phase::ALL {
            r.phase(phase, 1.25, PhaseOutcome::Ok);
        }
        for n in 1..=6 {
            if n == 2 {
                r.runs.push(run(n, 1, RunOutcome::NotInFront));
                r.repeats = 1;
            }
            r.runs
                .push(run(n, if n == 2 { 2 } else { 1 }, RunOutcome::Ok));
        }
        r.tones = vec![Some(0), Some(0)];
        r.files = vec!["run1a-1.csv".to_owned()];
        r
    }

    #[test]
    fn the_summary_names_nothing_of_the_pc() {
        let text = report().summary();
        assert!(text.starts_with("compare-20261227-201500: exit 0 (six runs were measured)\n"));
        assert!(
            text.contains("\nrun 1 A: ok\nrun 2 B: not in front"),
            "{text}"
        );
        assert!(text.contains("\nrun 6 B: ok, 60.0 new pictures a second\n"));
        assert!(text.ends_with("files: run1a-1.csv\n"));
        for detail in ["MyGame", "2560", "1440", "179", "hdr", "detail"] {
            assert!(!text.contains(detail), "{detail}: {text}");
        }
    }

    /// tools/ci/test_compare.py gives this file to what judges the comparison on the Mac, so the report
    /// can't change on one side only. After a change that is meant, this test's message holds the new text.
    #[test]
    fn the_report_is_the_one_that_the_mac_reads() {
        let mut r = report();
        r.tool = "0.1.0";
        r.read_back(table(LOG, &capture()));
        // Git may have given the file Windows' line ends.
        let file = include_str!("../tests/compare-report.json").replace('\r', "");
        assert_eq!(r.json(), file);
    }

    #[test]
    fn a_report_is_written_whole_with_the_phases_that_never_ran() {
        let mut r = report();
        r.phases.retain(|p| p.name != "runs");
        r.skip_the_rest();
        let names: Vec<&str> = r.phases.iter().map(|p| p.name).collect();
        assert_eq!(names, Phase::ALL.map(Phase::name));
        assert_eq!(r.phases[3].outcome, PhaseOutcome::Skipped);
        let dir = std::env::temp_dir().join(format!("kairo-harness-cmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        r.write(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(REPORT)).unwrap(), r.json());
        assert!(!dir.join("harness.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_first_recordings_table_is_kept() {
        let mut r = report();
        r.read_back(table(LOG, &capture()));
        r.read_back(table("", &capture()));
        assert_eq!(
            (r.readback_counts.verified, r.readback_counts.failed),
            (7, 0)
        );
        assert_eq!(counts(&r.readback), r.readback_counts);
    }
}
