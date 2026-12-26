// SPDX-License-Identifier: GPL-3.0-or-later
//! A made-up game to record (docs/milestones/M3.md, "Proof on GitHub's machine"), since GitHub's
//! machine has no sound device and no screen that shows 60 pictures a second. [`Show`] draws the
//! testbed's pattern, beeps with each flash as `testbed.exe` does, and speaks into a microphone:
//! a marker a quarter of a second after each beep, in a quiet noise. All of it goes by one clock,
//! and [`Show::log`] is the testbed's log of it, by which `kairo-verify` judges a clip.
//!
//! [`Show::pictures`], [`Show::game`] and [`Show::microphone`] give it as it happens, the way
//! Windows would, but nothing is lost if the machine is busy for a moment ([`Painter`],
//! [`SOUND_EARLY_HNS`]).
//! [`Show::painter`] and [`Show::heard`] give any part of it at once.

use std::fs::File;
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::Duration;

use kairo_audio::Event;
use kairo_capture::capture::Received;
use kairo_capture::mailbox::Stamp;
use kairo_capture::report::Ended;
use kairo_core::testbed_log::{
    BeepRecord, FrameRecord, Mode, Pace, TESTBED_LOG_HEADER, TestbedHeader, TestbedLog,
    TestbedRecord,
};
use kairo_core::testsig::{self, Load, Options, Patches, Pattern, Scene, Size, Tone};
use kairo_core::timeline::{HNS_PER_SECOND, SAMPLE_RATE};
use kairo_engine::parts::{OpenPictures, Pictures};
use kairo_gpu::{Gpu, Shape};
use kairo_testbed::draw::{self, Format};
use kairo_testbed::{Canvas, Painting};
use kairo_verify::checks::{Finding, Status};
use kairo_verify::decode::linked::Linked;
use kairo_verify::profile::{Plan, Press, Profile};
use kairo_verify::{Report, check_with, expect};
use kairo_window::platform::now_hns;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// Pictures a second.
const FPS: u32 = 60;
/// How long before its time a picture comes: two pictures. The recorder keeps up to three for
/// later.
const AHEAD_HNS: i64 = 2 * HNS_PER_SECOND / FPS as i64;
/// How long a picture is kept for a recorder that is late. After a second it gives up the ticks
/// that it missed.
const KEPT_HNS: i64 = HNS_PER_SECOND;
/// Frames in a packet of sound: 10 ms, as Windows gives them.
const PACKET: i64 = SAMPLE_RATE / 100;
/// How much earlier than from Windows a packet of sound comes, which is when its last sample has
/// been played. The mixer goes on without what is 200 ms late, and the aligner keeps 1.25 s. In the
/// middle between the two, the source and the mixer can each be held up for 600 ms.
pub const SOUND_EARLY_HNS: i64 = 4 * HNS_PER_SECOND / 10;
/// The microphone's noise, in dBFS (RMS).
const NOISE_DBFS: f64 = -66.0;

/// The made-up game.
#[derive(Debug, Clone, Copy)]
pub struct Show {
    /// When picture 0 is on the screen, and when the first beep begins: QPC time in 100 ns.
    pub start_hns: i64,
    size: Size,
    options: Options,
}

impl Show {
    /// One that begins now, at 1280×720.
    pub fn start() -> Show {
        Show::since(now_hns(), (1_280, 720), 77)
    }

    /// One that began at `start_hns`. If `testbed.exe` shows it, only its sound is made up.
    pub fn since(start_hns: i64, (width, height): (u32, u32), run_tag: u8) -> Show {
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: FPS,
            run_tag,
            load: Load::Scroll,
            patches: Patches::Sdr,
        };
        Show {
            start_hns,
            size: Size::new(width, height).unwrap(),
            options,
        }
    }

    /// When picture `frame` is on the screen.
    pub fn time_of(&self, frame: u64) -> i64 {
        self.start_hns + frame as i64 * HNS_PER_SECOND / i64::from(FPS)
    }

    /// The first picture at `t_hns` or later.
    fn frame_from(&self, t_hns: i64) -> u64 {
        let since = (t_hns - self.start_hns).max(0) * i64::from(FPS);
        (since as u64).div_ceil(HNS_PER_SECOND as u64)
    }

    /// The picture that is on the screen at `t_hns`.
    pub fn frame_at(&self, t_hns: i64) -> u64 {
        let since = (t_hns - self.start_hns).max(0) * i64::from(FPS);
        (since / HNS_PER_SECOND) as u64
    }

    /// Its pictures, from the moment they are opened. They can be opened again.
    pub fn pictures(&self) -> OpenPictures {
        let show = *self;
        Box::new(move |gpu| Ok(Box::new(show.painter(gpu).map_err(Ended::Failed)?)))
    }

    /// Its pictures one by one, on `gpu`.
    pub fn painter(&self, gpu: &Gpu) -> Result<Painter, String> {
        let size = (self.size.width(), self.size.height());
        Ok(Painter {
            show: *self,
            canvas: Canvas::new(gpu.device(), gpu.context(), size, Format::Bgra8)?,
            slots: Vec::new(),
            next: self.frame_from(now_hns()),
        })
    }

    /// What it plays, in stereo, from now on.
    pub fn game(&self) -> Receiver<Event> {
        self.live(Tone::Game, 2)
    }

    /// What the microphone hears from now on, on one channel.
    pub fn microphone(&self) -> Receiver<Event> {
        self.live(Tone::Mic, 1)
    }

    /// `frames` samples of what the game plays ([`Tone::Game`]) or the microphone hears
    /// ([`Tone::Mic`]), from `from_hns` on: the same on every channel.
    pub fn heard(&self, tone: Tone, from_hns: i64, frames: i64) -> Vec<f32> {
        let first = (from_hns - self.start_hns) as f64 / HNS_PER_SECOND as f64;
        let loud = match tone {
            Tone::Mic => 10_f64.powf(NOISE_DBFS / 20.0) * 3_f64.sqrt(),
            Tone::Game | Tone::Voice => 0.0,
        };
        let sample = |frame: i64| {
            let t = first + frame as f64 / SAMPLE_RATE as f64;
            let hiss = loud * noise((t * SAMPLE_RATE as f64).round() as i64);
            (beep(tone, t) + hiss) as f32
        };
        (0..frames).map(sample).collect()
    }

    /// A source of sound, from now on until nobody listens any more.
    fn live(&self, tone: Tone, channels: usize) -> Receiver<Event> {
        let show = *self;
        let (to, from) = sync_channel(256);
        thread::spawn(move || {
            let first_hns = now_hns();
            let time_of = |frame: i64| first_hns + frame * HNS_PER_SECOND / SAMPLE_RATE;
            let mut sent = to.send(Event::Open { channels });
            for packet in 0.. {
                if sent.is_err() {
                    return;
                }
                let ts_hns = time_of(packet * PACKET);
                sleep_until(time_of((packet + 1) * PACKET) - SOUND_EARLY_HNS);
                let samples = show.heard(tone, ts_hns, PACKET);
                sent = to.send(Event::Packet {
                    ts_hns,
                    data: samples.iter().flat_map(|&s| vec![s; channels]).collect(),
                    discontinuity: false,
                    timestamp_error: false,
                    lost_frames: 0,
                });
            }
        });
        from
    }

    /// The testbed's log of it, up to `until_hns`.
    pub fn log(&self, until_hns: i64) -> TestbedLog {
        let header = TestbedHeader {
            pattern: testsig::PATTERN_VERSION,
            run_tag: self.options.run_tag,
            mode: Mode::Borderless,
            pace: Pace::Vsync,
            fps: FPS,
            nominal_fps: FPS,
            width: self.size.width(),
            height: self.size.height(),
            refresh_mhz: u64::from(FPS) * 1_000,
            hdr: false,
            sdr_white_nits: None,
            max_nits: None,
            start_hns: self.start_hns,
        };
        let shown = (0..self.frame_from(until_hns)).map(|frame| {
            let t = self.time_of(frame);
            TestbedRecord::Frame(FrameRecord {
                frame,
                target_hns: t,
                present_hns: t,
                display_hns: Some(t),
            })
        });
        let seconds = 0..self.frame_from(until_hns).div_ceil(u64::from(FPS));
        let played = seconds.filter(|&s| Tone::Game.plays(s as i64)).map(|s| {
            let flash_frame = s * u64::from(FPS);
            let t = self.time_of(flash_frame);
            TestbedRecord::Beep(BeepRecord {
                beep: s,
                flash_frame,
                target_hns: t,
                played_hns: Some(t),
            })
        });
        let lines = shown.chain(played).map(|record| record.line().unwrap());
        let text = format!("{TESTBED_LOG_HEADER}\n{}", header.line().unwrap());
        TestbedLog::parse(&lines.fold(text, |text, line| text + &line)).unwrap()
    }
}

/// The checks of `--gate m3` (docs/milestones/M3.md, "Proof on GitHub's machine").
pub const GATE: [&str; 16] = [
    "container.structure",
    "container.faststart",
    "container.no_editlist",
    "video.colr",
    "tracks.layout",
    "duration",
    "video.cfr",
    "video.idr_start",
    "video.no_reorder",
    "decode.clean",
    "content.barcode",
    "content.bars",
    "av.offset",
    "audio.routing",
    "cadence.drops_dups",
    "content.window",
];

/// How good the bars of a short clip have to be, in dB. The gate wants 40. Windows' own encoder
/// reached 39.5 in the first seconds of a session, on GitHub's machine.
const BARS_DB: f64 = 38.0;

/// Which of the [`GATE`]'s checks `report` didn't pass, with what it says of them.
pub fn failed(report: &Report) -> Vec<(&'static str, String)> {
    let passed = |check: &Finding| {
        let bars_db = check.value["min_db"].as_f64();
        let short = report.gate.is_none() && check.id == "content.bars";
        check.status == Status::Pass || short && bars_db.is_some_and(|db| db >= BARS_DB)
    };
    let failed =
        GATE.into_iter().filter_map(
            |id| match report.checks.iter().find(|check| check.id == id) {
                Some(check) if passed(check) => None,
                Some(check) => Some((id, format!("{:?}: {}", check.status, check.detail))),
                None => Some((id, "there is no such check".to_owned())),
            },
        );
    failed.collect()
}

/// What `kairo-verify` says of a 30-second clip of `show`: the M3 gate, with each sound on its own
/// track. The clip answers a press at `pressed_hns`, and the show has gone on until `until_hns`.
pub fn judged(show: &Show, clip: &Path, pressed_hns: i64, until_hns: i64) -> Report {
    let press = Press {
        at_hns: pressed_hns,
        seconds: 30,
        shortened: false,
    };
    judged_by(show, clip, press, show.log(until_hns))
}

/// The same for a clip of any length, by the log of the testbed that has shown it. The gate itself
/// takes only 30 seconds, but its checks are there without it too.
pub fn judged_by(show: &Show, clip: &Path, press: Press, log: TestbedLog) -> Report {
    let here = |tone: Tone, title: &str| match (tone, title) {
        (Tone::Game, "Mix" | "Game") | (Tone::Mic, "Mix" | "Mic") => expect::Tone::Present,
        _ => expect::Tone::Absent,
    };
    let track = |(title, channels): (&str, u16)| expect::Track {
        title: title.to_owned(),
        channels,
        default: title == "Mix",
        tones: [
            ("game", Tone::Game),
            ("voice", Tone::Voice),
            ("mic", Tone::Mic),
        ]
        .map(|(name, tone)| (name.to_owned(), here(tone, title)))
        .into(),
    };
    let expect = expect::Expect {
        kairo_expect: expect::VERSION,
        pattern: Some(1),
        size: Some([show.size.width(), show.size.height()]),
        fps: FPS,
        source_hz: Some(FPS),
        seconds: press.seconds,
        run_tag: Some(show.options.run_tag.into()),
        hdr: None,
        trim: None,
        cabac: None,
        tracks: [("Mix", 2), ("Game", 2), ("Mic", 1)].map(track).into(),
    };
    let plan = Plan::new(Profile::Engine, press.seconds == 30, Some(expect));
    let mut plan = plan.and_then(|plan| plan.with_press(press)).unwrap();
    plan.testbed_log = Some(log);
    let mut decoder = Linked::new(clip);
    let mut file = File::open(clip).unwrap();
    check_with(&mut file, "clip.mp4", &plan, Some(&mut decoder))
}

/// `tone`'s beep `t` seconds after the first picture.
fn beep(tone: Tone, t: f64) -> f64 {
    let t = t - f64::from(tone.offset_ms()) / 1_000.0;
    let second = t.floor();
    let sounds = second >= 0.0 && tone.plays(second as i64);
    let hz = f64::from(tone.hz());
    let value = || testsig::tone_burst_at(hz, testsig::BEEP_MS, t - second);
    if sounds { value() } else { 0.0 }
}

/// White noise between −1 and 1, the same for the same `sample`.
fn noise(sample: i64) -> f64 {
    // SplitMix64's steps.
    let mut x = (sample as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    x as f64 / u64::MAX as f64 * 2.0 - 1.0
}

fn sleep_until(t_hns: i64) {
    while let left @ 1.. = t_hns - now_hns() {
        thread::sleep(Duration::from_nanos(left as u64 * 100));
    }
}

/// The show's pictures. It has no thread: it paints when it is asked.
///
/// **A busy machine loses no picture.** Each one says that it came when it was due, as with the real
/// capture, where a thread of Windows' own stamps it, and it is there for a second. Windows only
/// keeps the newest one. So what a clip of the show has doesn't depend on whether GitHub's machine
/// had to stop for a tenth of a second, and it doesn't show what such a stop costs on a PC. What the
/// recorder makes of late pictures and late threads is in the tests of `video.rs` and in
/// `video_loop.rs`.
pub struct Painter {
    show: Show,
    canvas: Canvas,
    slots: Vec<Painting>,
    next: u64,
}

impl Painter {
    /// Paints picture `frame` into slot `slot`, which exists or is the next new one.
    pub fn paint(&mut self, frame: u64, slot: usize) -> Result<(), String> {
        if slot == self.slots.len() {
            self.slots.push(self.canvas.blank()?);
        }
        let scene = Scene::new(self.show.size, frame, &self.show.options);
        let scene = scene.map_err(|e| e.to_string())?;
        let plan = draw::plan(&scene, Format::Bgra8).map_err(|e| e.to_string())?;
        self.canvas.paint(&plan, &self.slots[slot]);
        Ok(())
    }
}

impl Pictures for Painter {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        let due_hns = |frame| self.show.time_of(frame) - AHEAD_HNS;
        sleep_until(due_hns(self.next).min(until_hns));
        let now_hns = now_hns();
        if now_hns < due_hns(self.next) {
            return Ok(None);
        }
        let frame = self.show.frame_from(now_hns - KEPT_HNS).max(self.next);
        let stamp = |frame| Stamp {
            ts_hns: self.show.time_of(frame),
            arr_hns: due_hns(frame),
        };
        let replaced = (self.next..frame).map(stamp).collect();
        self.next = frame + 1;

        let received = Received {
            replaced,
            stamp: stamp(frame),
            slot: (0..).find(|&slot| !held(slot)),
        };
        if let Some(slot) = received.slot {
            self.paint(frame, slot as usize).map_err(Ended::Failed)?;
        }
        Ok(Some(received))
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.slots.get(slot as usize).map(Painting::texture)
    }

    fn shape(&self) -> Shape {
        Shape {
            width: self.show.size.width(),
            height: self.show.size.height(),
            hdr: false,
        }
    }
}
