// SPDX-License-Identifier: GPL-3.0-or-later
//! The video loop on Windows (docs/milestones/M3.md, PR 8): made-up pictures and a real window, the
//! real converter, and Windows' own encoder in software. The packets go into the recorder's ring,
//! which refuses what no clip could be made of, and the clips are decoded to see which picture each
//! tick shows. One test runs at a time, since FFmpeg starts and ends Media Foundation for the whole
//! process.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

#[expect(dead_code, reason = "nothing here has sound")]
mod kit;

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use kairo_capture::capture::{self, Received, Source, Target, request_borderless};
use kairo_capture::interval::rule_hns;
use kairo_capture::mailbox::Stamp;
use kairo_capture::report::Ended;
use kairo_core::ring::{HOLE_SECONDS, Ring, STALL_SECONDS};
use kairo_core::testsig::{
    Curve, Load, Options, Part, Patches, Pattern, Scene, Size, hdr_patch_nits, sdr_luma,
};
use kairo_core::timeline::{self, FrameRate, HNS_PER_SECOND};
use kairo_encode::hw::Frame;
use kairo_encode::mux::{Track, write_clip};
use kairo_encode::packet::{Packet, Params, Pkt};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_engine::encoder::{Encode, OpenEncoder, PLACES, open_encoder};
use kairo_engine::parts::{OpenPictures, Pictures, Store};
use kairo_engine::video::{Counts, End, Outside, Setup, Told, Video};
use kairo_gpu::{Gpu, Shape};
use kairo_testbed::draw::{self, Format};
use kairo_testbed::{Canvas, Painting};
use kairo_verify::analyze::{self, Geometry};
use kairo_verify::decode::linked::Linked;
use kairo_verify::decode::{Decoder, Planes};
use kairo_window::platform;
use kit::Show;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// How long one wait may take.
const LIMIT: Duration = Duration::from_secs(10);
/// How long one test may take.
const TEST_LIMIT: Duration = Duration::from_secs(60);
const RATE: FrameRate = FrameRate::Fps60;
/// The made-up game's size.
const GAME: (u32, u32) = (1_280, 720);
/// The size of the pictures that a test makes itself.
const SMALL: (u32, u32) = (640, 360);
/// White in programs without HDR on the monitor that shows a test's own HDR pictures, in nits.
const HDR_WHITE: f64 = 240.0;
/// How late a packet may be: a save waits this long for its last one.
const IN_TIME_HNS: i64 = STALL_SECONDS * HNS_PER_SECOND;
/// The number of the first encoder session, so that it isn't just the usual 0.
const EPOCH: u32 = 3;

/// One test at a time, and none for longer than a minute.
struct Alone {
    _running: Sender<()>,
    _one: MutexGuard<'static, ()>,
}

fn alone() -> Alone {
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    AHEAD_HNS.store(0, Ordering::Relaxed);
    let (running, over) = channel::<()>();
    thread::spawn(move || {
        if over.recv_timeout(TEST_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a test of the video loop hangs");
            std::process::exit(101);
        }
    });
    Alone {
        _running: running,
        _one: one,
    }
}

fn settings(size: (u32, u32)) -> VideoSettings {
    VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size,
        rate: RATE,
        bit_rate: 8_000_000,
        peak: 12_000_000,
    }
}

fn ms(hns: i64) -> f64 {
    hns as f64 / 10_000.0
}

/// How far the tests' clock is ahead of the real one.
static AHEAD_HNS: AtomicI64 = AtomicI64::new(0);

/// The tests' clock, which is the recording's too. A test can move it ahead.
fn now_hns() -> i64 {
    if thread::current().name() == Some("video") {
        stand(Place::Clock);
    }
    platform::now_hns() + AHEAD_HNS.load(Ordering::Relaxed)
}

/// Where a test can make the video thread stand still, as sleep does: when it asks for the next
/// picture, and when it looks at the clock after that.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    Pictures,
    Clock,
}

/// What a test asks of the video thread: to say when it is at `place`, and to stand there until
/// nobody holds the other end of `goes_on` any more.
struct Stand {
    place: Place,
    is_there: Sender<()>,
    goes_on: Receiver<()>,
}

static STAND: Mutex<Option<Stand>> = Mutex::new(None);

/// The video thread is at `place`.
fn stand(place: Place) {
    let asked = STAND.lock().unwrap().take_if(|asked| asked.place == place);
    if let Some(asked) = asked {
        asked.is_there.send(()).unwrap();
        let _ = asked.goes_on.recv_timeout(LIMIT);
    }
}

/// Does `meanwhile` while the video thread stands still at `place`, and the encoder has nothing to
/// do any more.
fn while_it_stands(place: Place, meanwhile: impl FnOnce()) {
    let (is_there, stands) = channel();
    let (_go_on, goes_on) = channel();
    *STAND.lock().unwrap() = Some(Stand {
        place,
        is_there,
        goes_on,
    });
    stands.recv_timeout(LIMIT).unwrap();
    thread::sleep(Duration::from_millis(100));
    meanwhile();
}

fn sleep_until(t_hns: i64) {
    while let left @ 1.. = t_hns - now_hns() {
        thread::sleep(Duration::from_nanos(left as u64 * 100));
    }
}

/// Where the packets go: the recorder's ring.
struct Shelf(Mutex<Kept>);

struct Kept {
    ring: Ring<Packet>,
    params: Vec<(u32, Params)>,
    pictures: Vec<Came>,
}

/// A packet that came.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Came {
    epoch: u32,
    tick: i64,
    key: bool,
}

impl Store for Shelf {
    fn begin(&self, epoch: u32, params: Params) {
        let kept = &mut *self.0.lock().unwrap();
        assert!(kept.params.iter().all(|(earlier, _)| *earlier < epoch));
        kept.params.push((epoch, params));
    }

    fn picture(&self, epoch: u32, packet: Pkt) {
        let kept = &mut *self.0.lock().unwrap();
        assert_eq!(kept.params.last().map(|(epoch, _)| *epoch), Some(epoch));
        kept.pictures.push(Came {
            epoch,
            tick: packet.pts,
            key: packet.key,
        });
        kept.ring.push_video(epoch, packet).unwrap();
    }

    fn sound(&self, _: usize, _: Pkt) {
        panic!("the video has no sound");
    }
}

impl Shelf {
    fn new() -> Arc<Shelf> {
        let ring = Ring::new(RATE, Vec::new(), 60 * RATE.hz(), usize::MAX).unwrap();
        Arc::new(Shelf(Mutex::new(Kept {
            ring,
            params: Vec::new(),
            pictures: Vec::new(),
        })))
    }

    fn pictures(&self) -> Vec<Came> {
        self.0.lock().unwrap().pictures.clone()
    }

    fn ticks(&self) -> Vec<i64> {
        self.pictures().iter().map(|came| came.tick).collect()
    }

    /// The longest clip that ends at tick `last`: each tick, and the number of the picture it
    /// shows, unless its barcodes can't be read.
    fn shown(&self, size: (u32, u32), last: i64) -> Vec<(i64, Option<u32>)> {
        let geometry = Geometry::new(size.0, size.1).unwrap();
        let mut shown = Vec::new();
        self.decode(last, |tick, planes| {
            let code = analyze::read(&geometry, planes).code;
            shown.push((tick, code.map(|code| code.frame24)));
        });
        shown
    }

    /// Decodes the longest clip that ends at tick `last`. `look` gets each tick and its picture.
    fn decode(&self, last: i64, mut look: impl FnMut(i64, &Planes<'_>)) {
        let kept = self.0.lock().unwrap();
        let plan = kept.ring.plan_cut(last, 1 << 40, 0).unwrap();
        let clip = kept.ring.snapshot(&plan).unwrap();
        let mut params = kept.params.iter();
        let (_, params) = params.find(|(epoch, _)| *epoch == clip.epoch).unwrap();
        let folder = Folder::new("clip");
        let file = folder.0.join("clip.mp4");
        let track = Track {
            title: "Video",
            params,
        };
        write_clip(&file, &[track], &clip, "a test").unwrap();
        let decoded = Linked::new(&file).video(&mut |at, planes| {
            look(plan.start_pts + clip.video[at].pts, planes);
            ControlFlow::Continue(())
        });
        let decoded = decoded.unwrap();
        assert_eq!((decoded.frames, decoded.errors), (clip.video.len(), 0));
    }
}

/// A folder for one test, gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let name = format!("kairo-video-loop-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir(&folder).unwrap();
        Folder(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A recording.
struct Run {
    video: Video,
    shelf: Arc<Shelf>,
    told: Receiver<Told>,
    start_hns: i64,
}

/// The recorder's threads share the video. This doesn't compile if they can't.
fn shared<T: Send + Sync>(video: T) -> T {
    video
}

impl Run {
    fn start(size: (u32, u32), open: OpenEncoder, pictures: OpenPictures) -> Run {
        let (shelf, start_hns) = (Shelf::new(), now_hns());
        let (tell, told) = channel();
        let setup = Setup {
            gpu: Gpu::software().unwrap(),
            video: settings(size),
            start_hns,
            epoch: EPOCH,
        };
        let store = Arc::clone(&shelf) as Arc<dyn Store>;
        let tell = move |what| tell.send(what).unwrap_or(());
        let outside = Outside {
            open_encoder: open,
            now_hns,
        };
        let video = Video::start_with(outside, setup, pictures, store, tell).unwrap();
        Run {
            video: shared(video),
            shelf,
            told,
            start_hns,
        }
    }

    /// The next thing that it tells.
    fn told(&self) -> Told {
        self.told.recv_timeout(LIMIT).unwrap()
    }

    /// The tick nearest to `t_hns`, as a key pressed then asks for it.
    fn tick_at(&self, t_hns: i64) -> i64 {
        timeline::nearest_tick(t_hns, self.start_hns, RATE)
    }

    /// [`Run::end`], after which every tick has to be somewhere in the numbers.
    fn stop(self, end: End, limit: Duration) -> (Counts, Arc<Shelf>) {
        let (counts, shelf) = self.end(end, limit);
        let without_packet = counts.empty + counts.left_out + counts.skipped;
        assert_eq!(counts.ticks, without_packet + counts.packets, "{counts:?}");
        assert_eq!(counts.packets, shelf.pictures().len() as u64);
        (counts, shelf)
    }

    /// Stops it, which has to take less than `limit`, and which `end` has to be the reason for.
    fn end(self, end: End, limit: Duration) -> (Counts, Arc<Shelf>) {
        let stopping = now_hns();
        let counts = self.video.stop();
        let took = now_hns() - stopping;
        eprintln!("NUMBERS stopped after {:.0} ms", ms(took));
        assert!(took < limit.as_nanos() as i64 / 100, "{} ms", ms(took));
        // Nothing comes after the end.
        let last: Vec<Told> = self.told.try_iter().collect();
        assert_eq!(last.last(), Some(&Told::Ended(end)), "{last:?}");
        (counts, self.shelf)
    }
}

/// Every tick from the first to the last, all of one session, and a keyframe every second.
fn check_whole(pictures: &[Came]) {
    let first = pictures.first().unwrap();
    assert!(first.key);
    for (at, came) in (0..).zip(pictures) {
        assert_eq!((came.epoch, came.tick), (EPOCH, first.tick + at));
        assert_eq!(came.key, at % RATE.hz() == 0, "tick {}", came.tick);
    }
}

fn print(what: &str, counts: &Counts) {
    eprintln!(
        "NUMBERS {what}: {counts:?}, mean delay {:.1} ms, longest {:.1} ms",
        ms(counts.delay_hns) / counts.packets.max(1) as f64,
        ms(counts.longest_delay_hns)
    );
}

/// Windows' own encoder, with something that happens after each picture. It gets the packets that
/// the encoder has given for it.
struct After<F> {
    encoder: Box<dyn Encode>,
    happens: F,
}

impl<F: FnMut(&[Pkt]) -> Result<(), String>> Encode for After<F> {
    fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.encoder.encode(frame, tick, out)?;
        (self.happens)(out)
    }

    fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.encoder.finish(out)
    }

    fn params(&self) -> Option<Params> {
        self.encoder.params()
    }

    fn left_out(&self) -> usize {
        self.encoder.left_out()
    }
}

fn after(
    happens: impl FnMut(&[Pkt]) -> Result<(), String> + Clone + Send + Sync + 'static,
) -> OpenEncoder {
    Arc::new(move |gpu, lock, settings| {
        let (pool, encoder) = open_encoder()(gpu, lock, settings)?;
        let happens = happens.clone();
        Ok((pool, Box::new(After { encoder, happens })))
    })
}

/// Pictures with something that happens whenever the next one is asked for. It gets the time when
/// the next tick is due.
struct Asked<F> {
    pictures: Box<dyn Pictures>,
    happens: F,
}

impl<F: FnMut(i64) -> Result<(), Ended>> Pictures for Asked<F> {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        (self.happens)(until_hns)?;
        self.pictures.next(until_hns, held)
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.pictures.texture(slot)
    }

    fn shape(&self) -> Shape {
        self.pictures.shape()
    }
}

fn asked(
    mut open: OpenPictures,
    happens: impl FnMut(i64) -> Result<(), Ended> + Clone + Send + 'static,
) -> OpenPictures {
    Box::new(move |gpu| {
        let (pictures, happens) = (open(gpu)?, happens.clone());
        Ok(Box::new(Asked { pictures, happens }))
    })
}

/// The times of the pictures that have come, by the tests' clock.
type Arrivals = Arc<Mutex<Vec<Stamp>>>;

/// The made-up game's pictures by the tests' clock.
struct ByClock {
    pictures: Box<dyn Pictures>,
    came: Arrivals,
}

impl Pictures for ByClock {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        stand(Place::Pictures);
        let ahead = AHEAD_HNS.load(Ordering::Relaxed);
        let mut next = self.pictures.next(until_hns - ahead, held)?;
        if let Some(Received { stamp, .. }) = &mut next {
            stamp.ts_hns += ahead;
            stamp.arr_hns += ahead;
            self.came.lock().unwrap().push(*stamp);
        }
        Ok(next)
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.pictures.texture(slot)
    }

    fn shape(&self) -> Shape {
        self.pictures.shape()
    }
}

fn by_clock(mut open: OpenPictures, came: &Arrivals) -> OpenPictures {
    let came = Arc::clone(came);
    Box::new(move |gpu| {
        let (pictures, came) = (open(gpu)?, Arc::clone(&came));
        Ok(Box::new(ByClock { pictures, came }))
    })
}

/// Holds the made-up game's clip against what `came` of it: each tick shows the newest picture that
/// was there by then. On a busy machine that isn't always the one of its time, since the game paints
/// late. A tick may only show an older one if the encoder had no place (`filled`), or after the last
/// picture, which may have come together with the stop.
fn check_shown(
    shown: &[(i64, Option<u32>)],
    show: &Show,
    came: &Arrivals,
    start: i64,
    filled: u64,
) {
    let ahead = AHEAD_HNS.load(Ordering::Relaxed);
    let time_of = |number| show.time_of(number) + ahead;
    let came = came.lock().unwrap();
    let (mut late, mut older) = (0, 0);
    for &(tick, number) in shown {
        let number = u64::from(number.unwrap());
        let by_then = |hns| timeline::at_or_before(hns, tick, start, RATE);
        let there = came
            .iter()
            .filter(|at| by_then(at.ts_hns) && by_then(at.arr_hns));
        let newest_hns = there.map(|at| at.ts_hns).max().unwrap();
        assert!(
            time_of(number) <= newest_hns,
            "tick {tick} shows picture {number}, too early"
        );
        late += u32::from(by_then(time_of(number + 1)));
        let over = by_then(came[came.len() - 1].arr_hns);
        older += u64::from(time_of(number) < newest_hns && !over);
    }
    let all = shown.len();
    eprintln!("NUMBERS {late} of {all} ticks show an older picture than that of their time");
    assert!(older <= filled, "{older}, {filled}");
}

/// A picture that a test makes itself: it comes this many ticks after the pictures were opened, is
/// for a time this much later, and shows the test pattern's picture `number`.
#[derive(Clone, Copy)]
struct Slide {
    comes: f64,
    ahead: f64,
    number: u64,
    size: (u32, u32),
    hdr: bool,
    /// It is said to be larger than it is, so it can't be converted.
    unusable: bool,
}

impl Slide {
    fn new(comes: f64, number: u64) -> Slide {
        Slide {
            comes,
            ahead: 0.0,
            number,
            size: SMALL,
            hdr: false,
            unusable: false,
        }
    }

    /// What it shows, and what its texture holds.
    fn scene(&self) -> (Scene, Format) {
        let sdr_white_nits = HDR_WHITE;
        let (format, patches) = match self.hdr {
            true => (
                Format::Fp16 { sdr_white_nits },
                Patches::Hdr {
                    sdr_white_nits,
                    bright: true,
                },
            ),
            false => (Format::Bgra8, Patches::Sdr),
        };
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: 60,
            run_tag: 78,
            load: Load::None,
            patches,
        };
        let size = Size::new(self.size.0, self.size.1).unwrap();
        (Scene::new(size, self.number, &options).unwrap(), format)
    }
}

/// These pictures, each with a texture of its own. After the last one nothing changes any more.
struct Slides {
    coming: VecDeque<(Stamp, Shape, Painting)>,
    here: Vec<Painting>,
    shape: Shape,
}

/// `seen` gets the times and the number of each picture, when they are opened.
fn slides(slides: Vec<Slide>, seen: Arc<Mutex<Vec<(Stamp, u32)>>>) -> OpenPictures {
    Box::new(move |gpu| {
        let paint = |slide: &Slide| -> Result<Painting, String> {
            let (scene, format) = slide.scene();
            let canvas = Canvas::new(gpu.device(), gpu.context(), slide.size, format)?;
            let painting = canvas.blank()?;
            canvas.paint(&draw::plan(&scene, format).unwrap(), &painting);
            Ok(painting)
        };
        let paintings: Result<Vec<Painting>, String> = slides.iter().map(paint).collect();
        let (opened_hns, tick) = (now_hns(), HNS_PER_SECOND as f64 / 60.0);
        let coming = slides.iter().zip(paintings.map_err(Ended::Failed)?);
        let coming = coming.map(|(slide, painting)| {
            let arr_hns = opened_hns + (slide.comes * tick) as i64;
            let ts_hns = arr_hns + (slide.ahead * tick) as i64;
            let stamp = Stamp { ts_hns, arr_hns };
            seen.lock().unwrap().push((stamp, slide.number as u32));
            let shape = Shape {
                width: slide.size.0 + if slide.unusable { 2 } else { 0 },
                height: slide.size.1,
                hdr: slide.hdr,
            };
            (stamp, shape, painting)
        });
        Ok(Box::new(Slides {
            coming: coming.collect(),
            here: Vec::new(),
            shape: Shape {
                width: 0,
                height: 0,
                hdr: false,
            },
        }))
    })
}

impl Pictures for Slides {
    fn next(&mut self, until_hns: i64, _: &dyn Fn(u32) -> bool) -> Result<Option<Received>, Ended> {
        let comes_hns = self.coming.front().map_or(i64::MAX, |next| next.0.arr_hns);
        sleep_until(comes_hns.min(until_hns));
        if comes_hns > until_hns {
            return Ok(None);
        }
        let Some((stamp, shape, painting)) = self.coming.pop_front() else {
            return Ok(None);
        };
        self.shape = shape;
        self.here.push(painting);
        Ok(Some(Received {
            replaced: Vec::new(),
            stamp,
            slot: Some(self.here.len() as u32 - 1),
        }))
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.here.get(slot as usize).map(Painting::texture)
    }

    fn shape(&self) -> Shape {
        self.shape
    }
}

/// A few seconds of the made-up game: every tick has its packet, in time, and shows the picture that
/// was on the screen then.
#[test]
fn every_tick_of_a_game_gets_its_packet_in_time_with_the_right_picture() {
    let _alone = alone();
    let (show, came) = (Show::start(), Arrivals::default());
    let pictures = by_clock(show.pictures(), &came);
    let run = Run::start(GAME, open_encoder(), pictures);
    assert_eq!(run.told(), Told::Records);
    let first_hns = now_hns() - run.start_hns;
    thread::sleep(Duration::from_secs(3));
    let (start_hns, pressed) = (run.start_hns, run.tick_at(now_hns()));
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));

    print("made-up game", &counts);
    let pictures = shelf.pictures();
    check_whole(&pictures);
    let (first, last) = (pictures[0].tick, pictures[pictures.len() - 1].tick);
    eprintln!(
        "NUMBERS records after {:.0} ms, from tick {first} on",
        ms(first_hns)
    );
    assert!(last >= pressed, "{last}, {pressed}");
    assert_eq!((counts.epoch, counts.left_out), (EPOCH, 0));
    assert!(counts.longest_delay_hns < IN_TIME_HNS);
    let shown = shelf.shown(GAME, last);
    check_shown(&shown, &show, &came, start_hns, counts.filled);
}

/// The display that shows the tests' windows, on GitHub's machine only.
fn desktop() -> Option<kairo_display::DisplayTarget> {
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    kairo_display::make_dpi_aware();
    let mut targets = kairo_display::targets().unwrap().into_iter();
    targets.find(|target| target.primary)
}

/// The testbed's window, captured and encoded for real: with a pause that starts a new segment, and
/// until the window closes.
#[test]
fn a_real_window_is_recorded_with_a_pause_until_it_closes() {
    let _alone = alone();
    let Some(display) = desktop() else {
        return;
    };
    let folder = Folder::new("testbed");
    let (log, ready) = (folder.0.join("testbed.txt"), folder.0.join("ready.json"));
    let args = [
        "--monitor",
        &display.device_path,
        "--topmost",
        "--pace",
        "timer",
        "--fps",
        "60",
        "--seconds",
        "9",
        "--load",
        "none",
        "--beep",
        "off",
        "--run-tag",
        "42",
        "--log",
        log.to_str().unwrap(),
        "--ready",
        ready.to_str().unwrap(),
    ];
    let args = args.map(str::to_owned);
    let Ok(kairo_testbed::cli::Command::Run(testbed)) = kairo_testbed::cli::parse(&args) else {
        panic!("the testbed's command line changed");
    };
    // Asked once for the process, before the testbed's 9 s begin.
    request_borderless(LIMIT);
    let testbed = thread::spawn(move || kairo_testbed::run::run(&testbed));
    let began = now_hns();
    while !ready.exists() {
        assert!(now_hns() - began < 10 * HNS_PER_SECOND && !testbed.is_finished());
        thread::sleep(Duration::from_millis(20));
    }
    let text = std::fs::read_to_string(&ready).unwrap();
    let text: serde_json::Value = serde_json::from_str(&text).unwrap();
    let settings = capture::Settings {
        target: Target::Window(text["hwnd"].as_i64().unwrap() as isize),
        interval_hns: Some(rule_hns(display.refresh.millihertz(), RATE)),
        cursor: false,
    };
    let size = (display.rect.width(), display.rect.height());
    let pictures: OpenPictures = Box::new(move |gpu| {
        let mut source = Source::open(gpu, &display, &settings)?;
        source.start()?;
        Ok(Box::new(source))
    });

    let run = Run::start(size, open_encoder(), pictures);
    assert_eq!(run.told(), Told::Records);
    let first_hns = now_hns() - run.start_hns;
    thread::sleep(Duration::from_secs(2));
    // The PC is locked, for longer than a clip may have a hole.
    run.video.hold(true);
    let locked = run.tick_at(now_hns());
    thread::sleep(Duration::from_millis(2_300));
    let (unlocked_hns, unlocked) = (now_hns(), run.tick_at(now_hns()));
    run.video.hold(false);
    assert_eq!(run.told(), Told::Records);
    let again_hns = now_hns() - unlocked_hns;
    // The testbed's time is over.
    assert_eq!(run.told(), Told::Ended(End::Closed));
    let closed = run.tick_at(now_hns());
    let (counts, shelf) = (run.video.stop(), run.shelf);
    assert_eq!(testbed.join().unwrap(), 0);

    print("real window", &counts);
    // The pictures that the encoder kept meanwhile don't count as late.
    assert!(counts.longest_delay_hns < HOLE_SECONDS * HNS_PER_SECOND);
    let pictures = shelf.pictures();
    let middle = i64::midpoint(locked, unlocked);
    let (before, after): (Vec<Came>, Vec<Came>) =
        pictures.iter().partition(|came| came.tick < middle);
    check_whole(&before);
    let (resumed, last) = (after[0].tick, after[after.len() - 1].tick);
    assert!(before[before.len() - 1].tick >= locked);
    assert!(resumed >= unlocked, "{resumed}, {unlocked}");
    assert!(after.iter().map(|came| came.tick).eq(resumed..=last));
    let key = after.iter().find(|came| came.key).unwrap().tick;
    eprintln!(
        "NUMBERS records after {:.0} ms; after the pause: told {:.0} ms, first tick {} and first \
         keyframe {} ticks later",
        ms(first_hns),
        ms(again_hns),
        resumed - unlocked,
        key - unlocked
    );
    assert!(key - resumed < RATE.hz());
    // It ended with the window, not later.
    assert!((last - closed).abs() < 30, "{last}, {closed}");
    assert_eq!(counts.left_out, 0);

    // A clip from before the pause and one from after it, each of its own pictures only.
    for (from, to) in [(before[0].tick, locked), (key, last)] {
        let shown = shelf.shown(size, to);
        assert_eq!((shown[0].0, shown[shown.len() - 1].0), (from, to));
        let numbers: Vec<u32> = shown.iter().filter_map(|(_, number)| *number).collect();
        assert!(numbers.len() * 10 >= shown.len() * 9, "{shown:?}");
        assert!(numbers.is_sorted(), "{numbers:?}");
        let mut new = numbers.clone();
        new.dedup();
        eprintln!("NUMBERS {} ticks show {} pictures", shown.len(), new.len());
        // GitHub's machine gives about 40 to 60 a second.
        assert!(new.len() * 6 > shown.len(), "{numbers:?}");
    }
}

/// An encoder that stops for 0.3 s now and then costs a few pictures, but no tick and no time.
#[test]
fn a_slow_encoder_holds_nobody_up_and_every_tick_still_gets_its_packet() {
    let _alone = alone();
    let mut pictures_in = 0;
    let slow = after(move |_| {
        pictures_in += 1;
        if pictures_in % 45 == 0 {
            thread::sleep(Duration::from_millis(300));
        }
        Ok(())
    });
    let asked_at = Arc::new(Mutex::new(Vec::new()));
    let times = Arc::clone(&asked_at);
    let game = asked(Show::start().pictures(), move |_| {
        times.lock().unwrap().push(now_hns());
        Ok(())
    });
    let run = Run::start(GAME, slow, game);
    assert_eq!(run.told(), Told::Records);
    thread::sleep(Duration::from_secs(3));
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_millis(1_500));
    print("slow encoder", &counts);
    check_whole(&shelf.pictures());
    assert_eq!((counts.left_out, counts.fullest), (0, PLACES));
    assert!(counts.filled > 20, "{}", counts.filled);
    let asked_at = asked_at.lock().unwrap();
    let waits: Vec<i64> = asked_at.windows(2).map(|two| two[1] - two[0]).collect();
    let longest = waits.iter().max().unwrap();
    eprintln!("NUMBERS the capture waited {:.0} ms at most", ms(*longest));
    // It stopped at least three times. The machine itself may do so once.
    let long = waits.iter().filter(|wait| **wait > 2_000_000).count();
    assert!(long <= 1, "{long} waits of more than 200 ms");
}

/// An encoder that hangs: the capture goes on, stopping takes a second, and what the encoder gives
/// when it wakes up goes nowhere.
#[test]
fn a_hanging_encoder_is_left_behind() {
    let _alone = alone();
    let (wake, asleep) = channel::<()>();
    let asleep = Arc::new(Mutex::new(asleep));
    let (alive, over) = channel::<()>();
    let alive = Arc::new(Mutex::new(alive));
    let mut pictures_in = 0;
    let hangs = after(move |_| {
        // This closure is dropped with the encoder, on its thread.
        let _alive = &alive;
        pictures_in += 1;
        if pictures_in == 30 {
            let _ = asleep.lock().unwrap().recv_timeout(LIMIT);
        }
        Ok(())
    });
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let game = asked(Show::start().pictures(), move |_| {
        *counted.lock().unwrap() += 1;
        Ok(())
    });
    let run = Run::start(GAME, hangs, game);
    assert_eq!(run.told(), Told::Records);
    // Longer than ticks can wait for the encoder.
    thread::sleep(Duration::from_secs(HOLE_SECONDS as u64 + 1));
    let first = *calls.lock().unwrap();
    thread::sleep(Duration::from_millis(500));
    let more = *calls.lock().unwrap() - first;
    assert!(
        more >= 25,
        "the capture was asked {more} times in half a second"
    );
    let packets = run.shelf.pictures().len();
    assert!(packets < 30);
    let (counts, shelf) = run.end(End::Stopped, Duration::from_millis(1_500));
    print("hanging encoder", &counts);
    assert!(counts.left_out > 10 && counts.fullest == PLACES);

    wake.send(()).unwrap();
    assert_eq!(
        over.recv_timeout(LIMIT),
        Err(RecvTimeoutError::Disconnected)
    );
    assert_eq!(shelf.pictures().len(), packets);
}

/// Short holds, one from the start on, and an end while on hold.
#[test]
fn a_hold_leaves_a_hole_in_the_ticks_and_nothing_else() {
    let _alone = alone();
    let run = Run::start(GAME, open_encoder(), Show::start().pictures());
    // It may come before there is anything to record.
    run.video.hold(true);
    thread::sleep(Duration::from_millis(600));
    assert!(run.shelf.pictures().is_empty());
    let mut holes = Vec::new();
    for _ in 0..2 {
        run.video.hold(false);
        let resumed = run.tick_at(now_hns());
        assert_eq!(run.told(), Told::Records);
        thread::sleep(Duration::from_millis(800));
        let on_hold = run.tick_at(now_hns());
        run.video.hold(true);
        holes.push((resumed, on_hold, run.tick_at(now_hns())));
        thread::sleep(Duration::from_secs(1));
    }
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("two holds", &counts);
    // The encoder kept its last pictures during both holds, and they don't count as late.
    assert!(counts.longest_delay_hns < HNS_PER_SECOND);
    let ticks = shelf.ticks();
    let steps = ticks.windows(2).filter(|two| two[1] != two[0] + 1);
    let steps: Vec<&[i64]> = steps.collect();
    assert_eq!(steps.len(), 1, "{steps:?}");
    // The last tick before the hold, and the first one after it.
    assert!(steps[0][0] >= holes[0].1 && steps[0][0] <= holes[0].2 + 5);
    assert!(steps[0][1] >= holes[1].0, "{steps:?}, {holes:?}");
    assert!(ticks[0] >= holes[0].0 && ticks[ticks.len() - 1] >= holes[1].1);
    let pictures = shelf.pictures();
    assert!(pictures.iter().all(|came| came.epoch == EPOCH));
    // The encoder counts pictures and not ticks for its keyframes.
    let keys = pictures.iter().enumerate().filter(|(_, came)| came.key);
    assert!(keys.map(|(at, _)| at as i64 % RATE.hz()).all(|at| at == 0));
    // A hole of a second is still one clip.
    let shown = shelf.shown(GAME, ticks[ticks.len() - 1]);
    assert_eq!(shown.len(), ticks.len());
}

/// Also after one that is over before the video thread looks: whoever ordered it waits for that.
#[test]
fn after_every_hold_it_says_again_that_it_records() {
    let _alone = alone();
    let run = Run::start(GAME, open_encoder(), Show::start().pictures());
    assert_eq!(run.told(), Told::Records);
    for _ in 0..5 {
        run.video.hold(true);
        run.video.hold(false);
        assert_eq!(run.told(), Told::Records);
    }
    let (counts, _) = run.stop(End::Stopped, Duration::from_secs(1));
    print("five short holds", &counts);
}

/// Pictures in a burst, ahead of their time, of another size, and none at all.
#[test]
fn each_tick_shows_the_picture_of_its_time_whatever_comes() {
    let _alone = alone();
    let large = |slide: Slide| Slide {
        size: (1_280, 720),
        ..slide
    };
    let mut made = vec![Slide::new(0.0, 1)];
    // Ten at once that were held up, a third of a tick apart.
    made.extend((0..10).map(|n| Slide {
        ahead: f64::from(n - 9) / 3.0,
        ..Slide::new(40.0 + f64::from(n) / 100.0, 10 + n as u64)
    }));
    // Two for later ticks. When the first of them is shown, the window has another size already.
    made.push(Slide {
        ahead: 2.0,
        ..Slide::new(60.0, 30)
    });
    made.push(large(Slide {
        ahead: 4.0,
        ..Slide::new(60.1, 31)
    }));
    made.push(large(Slide::new(80.0, 32)));
    made.push(Slide::new(90.0, 33));
    let times = Arc::new(Mutex::new(Vec::new()));
    let run = Run::start(SMALL, open_encoder(), slides(made, Arc::clone(&times)));
    assert_eq!(run.told(), Told::Records);
    thread::sleep(Duration::from_secs(2));
    // Nothing has changed for half a second, and packets still come in time.
    let (still, began) = (run.video.counts(), run.tick_at(now_hns()));
    thread::sleep(Duration::from_millis(500));
    let (more, over) = (run.video.counts(), run.tick_at(now_hns()));
    let (more, ticks) = ((more.packets - still.packets) as i64, over - began);
    assert!((more - ticks).abs() <= 5, "{more} packets in {ticks} ticks");
    let start_hns = run.start_hns;
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("slides", &counts);

    let pictures = shelf.pictures();
    check_whole(&pictures);
    assert!(counts.longest_delay_hns < IN_TIME_HNS);
    let times = times.lock().unwrap();
    let mut seen = Vec::new();
    for (tick, number) in shelf.shown(SMALL, pictures[pictures.len() - 1].tick) {
        // The newest of those that had come by then.
        let by_then = |hns| timeline::at_or_before(hns, tick, start_hns, RATE);
        let there = times.iter();
        let there = there.filter(|(at, _)| by_then(at.ts_hns) && by_then(at.arr_hns));
        let (_, want) = there.max_by_key(|(at, _)| at.ts_hns).unwrap();
        assert_eq!(number, Some(*want), "tick {tick}");
        seen.push(*want);
    }
    seen.dedup();
    eprintln!("NUMBERS slides seen: {seen:?}");
    assert!(
        [1, 19, 30, 31, 32, 33]
            .iter()
            .all(|number| seen.contains(number))
    );
}

/// Each HDR picture comes out by the numbers that were known when it came: the first one by those
/// from before it, and one that stands still isn't drawn again for new ones.
#[test]
fn hdr_pictures_come_out_by_the_monitors_brightness() {
    let _alone = alone();
    let hdr = |comes, number| Slide {
        hdr: true,
        ..Slide::new(comes, number)
    };
    let made = vec![hdr(0.0, 1), hdr(40.0, 2), hdr(80.0, 3)];
    let times = Arc::new(Mutex::new(Vec::new()));
    let run = Run::start(
        SMALL,
        open_encoder(),
        slides(made.clone(), Arc::clone(&times)),
    );
    run.video.set_hdr_levels(HDR_WHITE, 1_000.0);
    assert_eq!(run.told(), Told::Hdr(true));
    assert_eq!(run.told(), Told::Records);
    let third_hns = times.lock().unwrap()[2].0.arr_hns;
    // The second one has been there for a while.
    sleep_until(third_hns - HNS_PER_SECOND / 3);
    run.video.set_hdr_levels(400.0, 600.0);
    // Windows doesn't always know them.
    run.video.set_hdr_levels(0.0, f64::NAN);
    sleep_until(third_hns + HNS_PER_SECOND / 3);
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("HDR", &counts);

    let geometry = Geometry::new(SMALL.0, SMALL.1).unwrap();
    let last = *shelf.ticks().last().unwrap();
    let (mut seen, mut worst) = (Vec::new(), 0.0_f64);
    shelf.decode(last, |tick, planes| {
        let number = analyze::read(&geometry, planes).code.unwrap().frame24;
        let shown = made.iter().find(|slide| slide.number == u64::from(number));
        let (white, peak) = match number {
            3 => (400.0, 600.0),
            _ => (HDR_WHITE, 1_000.0),
        };
        let (scene, _) = shown.unwrap().scene();
        let mut patches = 0;
        for rect in scene.rects() {
            let Part::Patch(patch) = rect.part else {
                continue;
            };
            // Its middle, where the encoder leaves it as it is.
            let (x, y) = ((rect.x1 - rect.x0) / 4, (rect.y1 - rect.y0) / 4);
            let (from, to) = ((rect.x0 + x, rect.y0 + y), (rect.x1 - x, rect.y1 - y));
            let code = planes.luma_mean(from, to).unwrap();
            let nits = hdr_patch_nits(patch, HDR_WHITE);
            let wanted = sdr_luma(nits, Curve::Natural, peak, white).unwrap();
            let off = (code - wanted).abs();
            assert!(
                off < 2.0,
                "picture {number} at tick {tick}: {nits} nits are {code:.1}, not {wanted:.1}"
            );
            worst = worst.max(off);
            patches += 1;
        }
        assert_eq!(patches, 12);
        seen.push(number);
    });
    assert!(seen.is_sorted());
    let ticks = |number| seen.iter().filter(|seen| **seen == number).count();
    let ticks = [1, 2, 3].map(ticks);
    eprintln!("NUMBERS HDR: ticks per picture {ticks:?}, at most {worst:.2} codes off");
    assert!(ticks.iter().all(|ticks| *ticks > 10));
}

/// It is told once whenever it comes or goes, and a hold is no reason to tell it again.
#[test]
fn hdr_is_told_when_it_comes_and_when_it_goes() {
    let _alone = alone();
    let hdr = [true, true, false, false, true, true];
    let made = (0..).zip(hdr).map(|(n, hdr)| Slide {
        hdr,
        ..Slide::new(10.0 * n as f64, 1 + n)
    });
    let times = Arc::new(Mutex::new(Vec::new()));
    let run = Run::start(SMALL, open_encoder(), slides(made.collect(), times));
    // `Records` comes in between, as soon as the encoder is open.
    let next = || loop {
        match run.told() {
            Told::Hdr(hdr) => break hdr,
            told => assert_eq!(told, Told::Records),
        }
    };
    assert_eq!([next(), next(), next()], [true, false, true]);
    run.video.hold(true);
    run.video.hold(false);
    // The same pictures once more, and the first one is in HDR as the last one was.
    assert_eq!([next(), next()], [false, true]);
    thread::sleep(Duration::from_millis(500));
    let more: Vec<Told> = run.told.try_iter().collect();
    assert!(more.iter().all(|told| *told == Told::Records), "{more:?}");
    let (counts, _) = run.stop(End::Stopped, Duration::from_secs(1));
    print("HDR on and off", &counts);
}

/// What can't be converted is told once, nothing is recorded, and it goes on by itself.
#[test]
fn unusable_pictures_leave_a_hole_and_are_told_once() {
    let _alone = alone();
    let mut made = vec![Slide::new(0.0, 1)];
    made.extend((0..20).map(|n| Slide {
        unusable: true,
        ..Slide::new(30.0 + f64::from(n), 100 + n as u64)
    }));
    made.push(Slide::new(70.0, 2));
    let times = Arc::new(Mutex::new(Vec::new()));
    let run = Run::start(SMALL, open_encoder(), slides(made, Arc::clone(&times)));
    assert_eq!(run.told(), Told::Records);
    let Told::Unusable(why) = run.told() else {
        panic!("a picture of another size than its texture was converted");
    };
    eprintln!("NUMBERS unusable: {why}");
    assert_eq!(run.told(), Told::Records);
    let start_hns = run.start_hns;
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    let ticks = shelf.ticks();
    let hole = ticks.windows(2).find(|two| two[1] != two[0] + 1).unwrap();
    let times = times.lock().unwrap();
    let first_at = |at: usize| timeline::tick_at_or_after(times[at].0.arr_hns, start_hns, RATE);
    assert_eq!((hole[0] + 1, hole[1]), (first_at(1), first_at(21)));
    assert!(counts.empty >= (hole[1] - hole[0] - 1) as u64, "{counts:?}");
}

/// Each way to end has its own message, and the pictures from before are in the store by then.
#[test]
fn every_end_is_told_for_what_it_is() {
    let _alone = alone();
    let ends = [
        (Ended::Closed, End::Closed),
        (
            Ended::DeviceLost("gone".to_owned()),
            End::DeviceLost("gone".to_owned()),
        ),
        (
            Ended::Failed("no".to_owned()),
            End::Pictures("no".to_owned()),
        ),
    ];
    for (ended, end) in ends {
        let (began, why) = (now_hns(), ended.clone());
        let last_due = Arc::new(Mutex::new(0));
        let due = Arc::clone(&last_due);
        let game = asked(Show::start().pictures(), move |due_hns| {
            if now_hns() - began < HNS_PER_SECOND {
                return Ok(());
            }
            // 3 ms before a tick, which a key that is pressed now asks for.
            sleep_until(due_hns - 30_000);
            *due.lock().unwrap() = due_hns;
            Err(why.clone())
        });
        let run = Run::start(GAME, open_encoder(), game);
        assert_eq!(run.told(), Told::Records);
        assert_eq!(run.told(), Told::Ended(end.clone()));
        let packets = run.shelf.pictures().len();
        assert!(packets > 20, "{packets}");
        // An encoder on a lost card isn't asked for the pictures that it kept.
        if !matches!(end, End::DeviceLost(_)) {
            let (counts, ticks) = (run.video.counts(), run.shelf.ticks());
            assert_eq!(counts.ticks, counts.empty + counts.packets);
            assert!(ticks[ticks.len() - 1] >= run.tick_at(*last_due.lock().unwrap()));
            check_whole(&run.shelf.pictures());
        }
        // There is nothing left to stop, and nothing more to tell.
        let Run {
            video, told, shelf, ..
        } = run;
        video.stop();
        assert_eq!(told.try_iter().count(), 0);
        assert_eq!(shelf.pictures().len(), packets);

        // The same if they can't even be opened.
        let run = Run::start(GAME, open_encoder(), Box::new(move |_| Err(ended.clone())));
        assert_eq!(run.told(), Told::Ended(end));
    }
}

/// An encoder that can't be opened, one that fails, and bugs on either thread.
#[test]
fn what_fails_is_told_and_takes_nothing_down() {
    let _alone = alone();
    let game = || Show::start().pictures();
    let encoder = |why: &str| Told::Ended(End::Encoder(why.to_owned()));

    let none: OpenEncoder = Arc::new(|_, _, _| Err("no encoder".to_owned()));
    assert_eq!(Run::start(GAME, none, game()).told(), encoder("no encoder"));

    let (began, given) = (now_hns(), Arc::new(Mutex::new(0)));
    let counted = Arc::clone(&given);
    let fails = after(move |packets| {
        *counted.lock().unwrap() += packets.len();
        match now_hns() - began > HNS_PER_SECOND {
            true => Err("it broke".to_owned()),
            false => Ok(()),
        }
    });
    let run = Run::start(GAME, fails, game());
    assert_eq!(run.told(), Told::Records);
    assert_eq!(run.told(), encoder("it broke"));
    // Also the last ones that it gave.
    assert_eq!(run.shelf.pictures().len(), *given.lock().unwrap());

    let panics = after(|_| panic!("on purpose, on the encoder's thread"));
    let run = Run::start(GAME, panics, game());
    assert_eq!(run.told(), encoder("a bug in the encoder's thread"));

    let panics = asked(game(), |_| panic!("on purpose, on the video thread"));
    let run = Run::start(GAME, open_encoder(), panics);
    let bug = End::Pictures("a bug in the video thread".to_owned());
    assert_eq!(run.told(), Told::Ended(bug));
}

/// Windows' own encoder, which never gets every tenth picture. As the real one, it is only certain
/// about the last of them at the end, which is then an error, after the last packets.
struct Swallows {
    encoder: Box<dyn Encode>,
    pictures: usize,
    at_the_end: bool,
}

impl Encode for Swallows {
    fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.pictures += 1;
        match self.pictures % 10 {
            0 => Ok(()),
            _ => self.encoder.encode(frame, tick, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.encoder.finish(out)?;
        self.at_the_end = true;
        Err("a picture never came out".to_owned())
    }

    fn params(&self) -> Option<Params> {
        self.encoder.params()
    }

    fn left_out(&self) -> usize {
        let swallowed = self.pictures / 10;
        swallowed.saturating_sub(usize::from(!self.at_the_end))
    }
}

/// Those ticks are counted, and all the others have their packets, also the ones from the end.
#[test]
fn a_picture_that_never_comes_out_of_the_encoder_is_counted() {
    let _alone = alone();
    let swallows: OpenEncoder = Arc::new(|gpu, lock, settings| {
        let (pool, encoder) = open_encoder()(gpu, lock, settings)?;
        let swallows = Swallows {
            encoder,
            pictures: 0,
            at_the_end: false,
        };
        Ok((pool, Box::new(swallows)))
    });
    let run = Run::start(GAME, swallows, Show::start().pictures());
    assert_eq!(run.told(), Told::Records);
    thread::sleep(Duration::from_secs(1));
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("an encoder that swallows pictures", &counts);
    let ticks = shelf.ticks();
    let missing: Vec<i64> = ticks.windows(2).map(|two| two[1] - two[0] - 1).collect();
    assert!(missing.iter().all(|missing| (0..=1).contains(missing)));
    let missing = missing.iter().sum::<i64>() as u64;
    // Unless it was the very last tick.
    assert!(missing > 4 && (missing..=missing + 1).contains(&counts.skipped));
}

/// The PC sleeps for three hours. The hold comes just before that and ends just after it, and the
/// video thread runs again only when both are over.
#[test]
fn hours_of_sleep_are_a_hole_wherever_the_video_thread_was() {
    let _alone = alone();
    let (show, came) = (Show::start(), Arrivals::default());
    let pictures = by_clock(show.pictures(), &came);
    let run = Run::start(GAME, open_encoder(), pictures);
    assert_eq!(run.told(), Told::Records);
    let mut sleeps = Vec::new();
    for place in [Place::Pictures, Place::Clock] {
        thread::sleep(Duration::from_millis(500));
        while_it_stands(place, || {
            run.video.hold(true);
            let asleep = run.tick_at(now_hns());
            AHEAD_HNS.fetch_add(3 * 3_600 * HNS_PER_SECOND, Ordering::Relaxed);
            sleeps.push((asleep, run.tick_at(now_hns())));
            run.video.hold(false);
        });
        assert_eq!(run.told(), Told::Records);
    }
    // Until there is a keyframe.
    thread::sleep(Duration::from_millis(1_500));
    let start_hns = run.start_hns;
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("two sleeps of three hours", &counts);
    // What the encoder kept meanwhile isn't three hours late.
    assert!(counts.longest_delay_hns < IN_TIME_HNS);

    let pictures = shelf.pictures();
    let holes = pictures.windows(2);
    let holes: Vec<&[Came]> = holes.filter(|two| two[1].tick != two[0].tick + 1).collect();
    assert_eq!(holes.len(), sleeps.len(), "{holes:?}");
    for (hole, (asleep, awake)) in holes.iter().zip(sleeps) {
        // Nothing was made up for the time in between, and the ticks have the right numbers. Those
        // since the thread's last round can be missing, and a busy machine takes long for one.
        let (last, first) = (hole[0].tick, hole[1].tick);
        eprintln!(
            "NUMBERS sleep: last tick {}, first tick {}",
            last - asleep,
            first - awake
        );
        assert!((asleep - RATE.hz()..=asleep + 1).contains(&last));
        assert!((awake..awake + RATE.hz()).contains(&first));
        assert_eq!(hole[1].epoch, EPOCH);
    }
    let resumed = holes[1][1].tick;
    let mut keys = pictures.iter().filter(|came| came.key);
    let key = keys.find(|came| came.tick >= resumed).unwrap().tick;
    assert!(key - resumed < RATE.hz(), "{key}, {resumed}");
    // A clip from after it, with the right pictures.
    let shown = shelf.shown(GAME, pictures[pictures.len() - 1].tick);
    assert_eq!(shown[0].0, key);
    check_shown(&shown, &show, &came, start_hns, counts.filled);
}

/// Without a hold, as when a debugger stops the thread or the PC is too busy: it makes up for a
/// second at most.
#[test]
fn what_a_late_thread_missed_is_left_out_beyond_a_second() {
    let _alone = alone();
    let pictures = by_clock(Show::start().pictures(), &Arrivals::default());
    let run = Run::start(GAME, open_encoder(), pictures);
    assert_eq!(run.told(), Told::Records);
    for late_ms in [500, 1_500, 3 * 3_600_000] {
        thread::sleep(Duration::from_millis(400));
        while_it_stands(Place::Pictures, || {
            AHEAD_HNS.fetch_add(late_ms * 10_000, Ordering::Relaxed);
        });
    }
    thread::sleep(Duration::from_millis(400));
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("a late thread", &counts);
    // The encoder wasn't late.
    assert!(counts.longest_delay_hns < IN_TIME_HNS);
    let ticks = shelf.ticks();
    let missing = ticks.windows(2).map(|two| two[1] - two[0] - 1);
    let missing: Vec<i64> = missing.filter(|missing| *missing > 0).collect();
    eprintln!("NUMBERS ticks left out: {missing:?}");
    assert_eq!(missing.len(), 2);
    for (missing, late_ms) in missing.iter().zip([1_500, 3 * 3_600_000]) {
        assert!((missing - late_ms * RATE.hz() / 1_000).abs() < 10);
    }
    assert_eq!(counts.left_out, missing.iter().sum::<i64>() as u64);
}

/// Windows' own encoder, which keeps every picture for up to 90 ticks, so that the pool has none
/// left. AMD's may do that.
struct Hoards {
    encoder: Box<dyn Encode>,
    pictures: Vec<Frame>,
}

impl Encode for Hoards {
    fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.pictures.push(frame.again());
        if self.pictures.len() == 90 {
            self.pictures.clear();
        }
        self.encoder.encode(frame, tick, out)
    }

    fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.encoder.finish(out)
    }

    fn params(&self) -> Option<Params> {
        self.encoder.params()
    }

    fn left_out(&self) -> usize {
        self.encoder.left_out()
    }
}

/// Then the last picture is shown again, also after a hold: without ticks it would keep them for
/// good.
#[test]
fn an_encoder_that_has_all_pictures_gets_the_last_one_again() {
    let _alone = alone();
    let hoards: OpenEncoder = Arc::new(|gpu, lock, settings| {
        let (pool, encoder) = open_encoder()(gpu, lock, settings)?;
        let pictures = Vec::new();
        Ok((pool, Box::new(Hoards { encoder, pictures })))
    });
    let run = Run::start(GAME, hoards, Show::start().pictures());
    assert_eq!(run.told(), Told::Records);
    let has_all = |before: u64| {
        let began = now_hns();
        while run.video.counts().filled < before + 5 {
            assert!(now_hns() - began < 5 * HNS_PER_SECOND);
            thread::sleep(Duration::from_millis(5));
        }
    };
    has_all(0);
    run.video.hold(true);
    thread::sleep(Duration::from_millis(100));
    run.video.hold(false);
    assert_eq!(run.told(), Told::Records);
    // It has given them back, and got new ones since.
    let fresh = |counts: Counts| counts.fresh - counts.filled;
    let (counts, began) = (run.video.counts(), now_hns());
    while fresh(run.video.counts()) < fresh(counts) + 10 {
        assert!(now_hns() - began < 5 * HNS_PER_SECOND);
        thread::sleep(Duration::from_millis(5));
    }
    has_all(run.video.counts().filled);
    let (counts, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
    print("an encoder that has all pictures", &counts);
    assert_eq!(counts.left_out, 0);
    let ticks = shelf.ticks();
    let holes = ticks.windows(2).filter(|two| two[1] != two[0] + 1);
    assert_eq!(holes.count(), 1);
}

/// AMD's may hang in there. Pictures are captured and thrown away, ticks count on, and stopping
/// waits for a second only.
#[test]
fn nothing_waits_for_an_encoder_that_is_opening() {
    let _alone = alone();
    for opens in [true, false] {
        let (go_on, goes_on) = channel::<()>();
        let goes_on = Mutex::new(goes_on);
        let slow: OpenEncoder = Arc::new(move |gpu, lock, settings| {
            let _ = goes_on.lock().unwrap().recv_timeout(LIMIT);
            open_encoder()(gpu, lock, settings)
        });
        let run = Run::start(GAME, slow, Show::start().pictures());
        thread::sleep(Duration::from_secs(1));
        let counts = run.video.counts();
        assert!(
            counts.ticks > 40 && counts.ticks == counts.empty,
            "{counts:?}"
        );
        if opens {
            drop(go_on);
            assert_eq!(run.told(), Told::Records);
            let (_, shelf) = run.stop(End::Stopped, Duration::from_secs(1));
            // It begins with the present picture, not with those from before.
            assert!(shelf.ticks()[0] >= counts.ticks as i64);
            check_whole(&shelf.pictures());
        } else {
            let (counts, shelf) = run.stop(End::Stopped, Duration::from_millis(1_500));
            assert_eq!(counts.ticks, counts.empty);
            assert!(shelf.pictures().is_empty());
        }
    }
}
