// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder on a made-up game (docs/milestones/M3.md, "Proof on GitHub's machine", test A):
//! first that the game itself is right, then a clip of it from the whole recorder, which passes
//! every check of the M3 gate.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

#[expect(dead_code, reason = "test A, with the whole recorder, uses the rest")]
mod kit;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_audio::Event;
use kairo_capture::capture::Received;
use kairo_capture::report::Ended;
use kairo_core::pacer::{self, Pacer, SLOTS_NEEDED};
use kairo_core::testsig::{self, Tone};
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND, SAMPLE_RATE};
use kairo_encode::hw::Frame;
use kairo_encode::packet::{Params, Pkt};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_engine::encoder::{Encode, open_encoder};
use kairo_engine::log::Log;
use kairo_engine::parts::{NewPictures, Pictures, Settings, Sources};
use kairo_engine::pipeline::{Hold, News, Pipeline};
use kairo_engine::recorder::Recorder;
use kairo_engine::video::Outside;
use kairo_gpu::{Gpu, Shape};
use kairo_rpc::{ClipFailed, ClipSaved, EngineState, FailedReason, ShortenedReason};
use kairo_verify::profile::Press;
use kairo_window::platform::now_hns;
use kit::{SOUND_EARLY_HNS, Show, failed, judged_by};
use serde_json::Value;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// How long to wait for something that has to come.
const LIMIT: Duration = Duration::from_secs(20);

/// How many seconds after a hold a clip of 5 seconds is short because of it, and still has a beep in
/// it: it begins with the next keyframe, which can take a second, and the game leaves out one beep
/// in four.
const SOON: f64 = 3.5;

/// How long the PC sleeps in a test of that.
const NIGHT_HNS: i64 = 8 * 3_600 * HNS_PER_SECOND;
/// When it fell asleep, by the real clock.
static ASLEEP_HNS: AtomicI64 = AtomicI64::new(i64::MAX);

/// What the PC's clock says at `t_hns` of the real one, which knows nothing of the night.
fn with_night(t_hns: i64) -> i64 {
    let slept = t_hns >= ASLEEP_HNS.load(Ordering::Relaxed);
    t_hns + if slept { NIGHT_HNS } else { 0 }
}

/// The recorder's clock in these tests.
fn clock_hns() -> i64 {
    LOOKS.fetch_add(1, Ordering::Relaxed);
    with_night(now_hns())
}

/// How often the recorder has looked at that clock.
static LOOKS: AtomicUsize = AtomicUsize::new(0);
/// How often its threads may do that in a second, all of them together. It is a few hundred times.
/// One that waits for a time that has already come does it all the time.
const MOST_LOOKS: f64 = 20_000.0;

/// One recorder at a time: this machine has no more to give. It begins with a PC that hasn't slept.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    ASLEEP_HNS.store(i64::MAX, Ordering::Relaxed);
    kairo_encode::mux::quiet();
    one
}

/// The machine was too busy to record: by the recorder's own log, ticks have no packet, or they show
/// an older picture than their own.
struct Busy;

/// Runs `test` again if the machine was too [`Busy`] for it, but three times at most. What a clip
/// then lacks says something about GitHub's machine and nothing about the recorder. A recorder that
/// loses ticks by itself does so each time, and fails.
fn unless_busy(test: impl Fn() -> Result<(), Busy>) {
    let done = (0..3).any(|_| {
        let _alone = alone();
        test().is_ok()
    });
    assert!(done, "ticks were lost three times in a row");
}

/// A folder of the test's own, which goes with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let name = format!("kairo-made-up-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a recorder of the made-up game is started with.
fn parts(show: &Show, folder: &Folder) -> (Settings, Sources) {
    let settings = Settings {
        gpu: Gpu::software().unwrap(),
        new_gpu: Box::new(Gpu::software),
        video: VideoSettings {
            encoder: Encoder::MediaFoundation,
            frames: Frames::Memory,
            size: (1_280, 720),
            rate: FrameRate::Fps60,
            bit_rate: 25_000_000,
            peak: 40_000_000,
        },
        keep_seconds: 30,
        folder: folder.0.join("clips"),
        log: Log::open(&folder.0.join("logs")),
    };
    let game = *show;
    let sources = Sources {
        pictures: Box::new(move || game.pictures()),
        levels: Box::new(|| None),
        game: show.game(),
        mic: show.microphone(),
    };
    (settings, sources)
}

/// A recorder with what it has told so far.
struct Run {
    recorder: Recorder,
    news: Receiver<News>,
    heard: Vec<News>,
    log: Log,
}

/// A clip, and the press that it answers.
struct Clip {
    said: ClipSaved,
    press: Press,
}

impl Run {
    fn start(outside: Outside, (settings, sources): (Settings, Sources)) -> Run {
        let (tell, news) = channel();
        let tell = move |what| {
            let _ = tell.send(what);
        };
        let log = settings.log.clone();
        Run {
            recorder: Recorder::start_with(outside, settings, sources, tell).unwrap(),
            news,
            heard: Vec::new(),
            log,
        }
    }

    /// Waits until it tells something that `find` takes.
    fn until<T>(&mut self, find: impl Fn(&News) -> Option<T>) -> T {
        let began = Instant::now();
        loop {
            let left = LIMIT.saturating_sub(began.elapsed());
            let news = self.news.recv_timeout(left);
            let news = news.unwrap_or_else(|_| panic!("it never came; heard: {:?}", self.heard));
            let found = find(&news);
            self.heard.push(news);
            if let Some(found) = found {
                return found;
            }
        }
    }

    fn until_state(&mut self, state: EngineState) {
        self.until(|news| {
            matches!(news, News::Status(status) if status.state == state).then_some(())
        });
    }

    /// Waits until this is its state, whatever it has told by then.
    fn until_is(&self, state: EngineState) {
        let began = Instant::now();
        while self.recorder.status().state != state {
            assert!(began.elapsed() < LIMIT, "it is never {state:?}");
            seconds(0.01);
        }
    }

    /// Nothing more gets into the buffer, neither pictures nor sound, once what was on its way is
    /// there. That takes at least two seconds.
    fn rests(&self) {
        let began = Instant::now();
        loop {
            seconds(0.5);
            let before = self.recorder.status().buffer;
            seconds(1.5);
            let now = self.recorder.status().buffer;
            if now == before {
                return;
            }
            assert!(began.elapsed() < LIMIT, "it goes on: {now:?}");
        }
    }

    /// Presses the key now, and gives when that was by the real clock. `job` names the save.
    fn save(&self, job: &str, seconds: u32) -> i64 {
        let pressed_hns = now_hns();
        let job = job.to_owned();
        self.recorder.save(job, seconds, with_night(pressed_hns));
        pressed_hns
    }

    /// Waits until this save has ended.
    fn until_ended(&mut self, job: &str) -> Result<ClipSaved, ClipFailed> {
        let find = |news: &News| match news {
            News::Saved(clip) if clip.job_id == job => Some(Ok(clip.clone())),
            News::Failed(failed) if failed.job_id == job => Some(Err(failed.clone())),
            _ => None,
        };
        let heard = self.heard.iter().find_map(find);
        heard.unwrap_or_else(|| self.until(find))
    }

    /// The clip of the save `job`, which was asked for at `pressed_hns`.
    fn until_saved(&mut self, job: &str, seconds: u32, pressed_hns: i64) -> Clip {
        let said = self.until_ended(job).unwrap();
        let press = Press {
            at_hns: pressed_hns,
            seconds,
            shortened: said.shortened.is_some(),
        };
        Clip { said, press }
    }

    /// Ends it, and gives what it has logged.
    fn end(self, folder: &Folder) -> Result<Vec<Value>, Busy> {
        let began = Instant::now();
        drop(self.recorder);
        let took = began.elapsed();
        assert!(self.log.flush(LIMIT));
        let text = fs::read_to_string(folder.0.join("logs").join("engine.log")).unwrap();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        let lines: Vec<Value> = lines.collect();
        let ended = |line: &&Value| line["event"].as_str().unwrap().ends_with("Ended");
        for line in lines.iter().filter(ended) {
            eprintln!("NUMBERS {line}");
        }
        eprintln!("NUMBERS ended in {took:?}");
        assert!(took < Duration::from_secs(10));
        if lines.iter().any(has_lost_ticks) {
            eprintln!("this machine was too busy to record");
            return Err(Busy);
        }
        Ok(lines)
    }
}

/// Whether this line of the log is a video's end and says that the machine was too [`Busy`]. The
/// made-up game has a new picture for each tick.
fn has_lost_ticks(line: &Value) -> bool {
    let count = |name: &str| line[name].as_u64().unwrap();
    line["event"] == "videoEnded"
        && (count("filled") + count("leftOut") > 0
            || count("fresh") + count("empty") < count("ticks"))
}

/// The gate's checks that `clip` doesn't pass.
fn missing(show: &Show, folder: &Folder, clip: &Clip) -> Vec<&'static str> {
    let file = folder.0.join("clips").join(&clip.said.file_name);
    let report = judged_by(show, &file, clip.press, show.log(now_hns()));
    let failed = failed(&report);
    eprintln!("{:?}\n{}\n{failed:#?}", clip.said, report.to_text());
    assert_eq!(report.error, None);
    failed.into_iter().map(|(id, _)| id).collect()
}

/// The names of the files in the clips' folder.
fn files(folder: &Folder) -> Vec<String> {
    let files = fs::read_dir(folder.0.join("clips")).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    names.collect()
}

fn seconds(count: f64) {
    thread::sleep(Duration::from_secs_f64(count));
}

/// The made-up game through the whole recorder, saved after 33 seconds.
#[test]
fn a_clip_of_the_made_up_game_passes_each_check_of_the_gate() {
    unless_busy(|| {
        let folder = Folder::new("gate");
        let show = Show::start();
        let mut run = Run::start(Outside::default(), parts(&show, &folder));
        assert_eq!(run.recorder.status().state, EngineState::Idle);
        run.until_state(EngineState::Recording);
        let first = now_hns() - show.start_hns;
        seconds(33.0);
        let pressed_hns = run.save("one", 30);
        let clip = run.until_saved("one", 30, pressed_hns);
        let took = now_hns() - pressed_hns;
        eprintln!(
            "NUMBERS records after {} ms, saved in {} ms, {:?}",
            first / 10_000,
            took / 10_000,
            run.recorder.status().buffer,
        );
        assert_eq!(
            (clip.said.shortened, &clip.said.missing_sound[..]),
            (None, &[][..])
        );
        run.end(&folder)?;
        assert_eq!(missing(&show, &folder, &clip), [""; 0]);
        Ok(())
    });
}

/// Saves before the first picture, two at once, in a hold, soon after it, long after it, and one
/// that the end finds unfinished.
#[test]
fn every_save_gets_its_clip_or_its_reason() {
    unless_busy(|| {
        let folder = Folder::new("saves");
        let show = Show::start();
        let (settings, mut sources) = parts(&show, &folder);
        let go = Arc::new(AtomicBool::new(false));
        sources.pictures = after(&go, show);
        let mut run = Run::start(Outside::default(), (settings, sources));
        run.save("early", 5);
        let early = run.until_ended("early").unwrap_err();
        assert_eq!(early.reason, FailedReason::NoFootage);
        go.store(true, Ordering::Relaxed);
        run.until_is(EngineState::Recording);

        seconds(6.5);
        let at = [run.save("one", 5), run.save("two", 5)];
        let [one, two] =
            [("one", at[0]), ("two", at[1])].map(|(job, at)| run.until_saved(job, 5, at));
        assert_eq!((one.said.shortened, two.said.shortened), (None, None));
        assert_ne!(one.said.file_name, two.said.file_name);
        assert_ne!(one.said.clip_id, two.said.clip_id);

        // The PC is locked, and then its screens go off. Both have to end.
        run.recorder.hold(Hold::Locked, true);
        run.recorder.hold(Hold::DisplayOff, true);
        run.until_state(EngineState::Paused);
        // Up to three seconds after the last picture a clip counts back from the press.
        seconds(1.5);
        let at = run.save("held", 5);
        let held = run.until_saved("held", 5, at);
        run.rests();
        run.recorder.hold(Hold::Locked, false);
        assert_eq!(run.recorder.status().state, EngineState::Paused);
        run.recorder.hold(Hold::DisplayOff, false);
        run.until_state(EngineState::Recording);
        seconds(SOON);
        let at = run.save("soon", 5);
        let soon = run.until_saved("soon", 5, at);
        seconds(4.0);
        let at = run.save("later", 5);
        let later = run.until_saved("later", 5, at);

        // The end comes before the clip has all of its packets.
        let at = run.save("last", 5);
        run.recorder.stop();
        let last = run.until_saved("last", 5, at);
        run.until(|news| matches!(news, News::Stopped).then_some(()));
        run.save("too late", 5);
        let too_late = run.until_ended("too late").unwrap_err();
        assert_eq!(too_late.reason, FailedReason::Internal);
        run.end(&folder)?;

        let why = |clip: &Clip| clip.said.shortened.map(|shortened| shortened.reason);
        assert_eq!(why(&held), Some(ShortenedReason::Stopped));
        assert_eq!(why(&soon), Some(ShortenedReason::Paused));
        assert_eq!((why(&later), why(&last)), (None, None));
        for clip in [&one, &two, &soon, &later, &last] {
            assert_eq!(missing(&show, &folder, clip), [""; 0]);
        }
        // Its last picture isn't from the moment of the press.
        assert_eq!(missing(&show, &folder, &held), ["content.window"]);
        let mut files = files(&folder);
        let clips = [&one, &two, &held, &soon, &later, &last];
        let mut names: Vec<String> = clips.map(|clip| clip.said.file_name.clone()).into();
        files.sort();
        names.sort();
        assert_eq!(files, names, "nothing else stays");
        Ok(())
    });
}

/// The game's pictures, which can only be opened once `go` is set.
fn after(go: &Arc<AtomicBool>, show: Show) -> NewPictures {
    let go = Arc::clone(go);
    Box::new(move || {
        let (mut open, go) = (show.pictures(), Arc::clone(&go));
        Box::new(move |gpu| {
            while !go.load(Ordering::Relaxed) {
                seconds(0.001);
            }
            open(gpu)
        })
    })
}

/// The game's pictures, which end by themselves.
struct Ending {
    pictures: Box<dyn Pictures>,
    /// When, and how.
    end: Option<(i64, Ended)>,
}

impl Pictures for Ending {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        match &self.end {
            Some((at_hns, how)) if now_hns() >= *at_hns => Err(how.clone()),
            _ => self.pictures.next(until_hns, held),
        }
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.pictures.texture(slot)
    }

    fn shape(&self) -> Shape {
        self.pictures.shape()
    }
}

/// The game's pictures: the next of `ends` for each session of the video, which ends them so many
/// seconds after they were opened, also when they are opened again after a hold.
fn ending(show: Show, ends: Vec<(i64, Ended)>) -> NewPictures {
    let opened = AtomicUsize::new(0);
    Box::new(move || {
        let end = ends.get(opened.fetch_add(1, Ordering::Relaxed)).cloned();
        let mut open = show.pictures();
        Box::new(move |gpu| {
            let pictures = open(gpu)?;
            let end = end.clone();
            let end = end.map(|(after, how)| (now_hns() + after * HNS_PER_SECOND, how));
            Ok(Box::new(Ending { pictures, end }))
        })
    })
}

/// What the log says of broken recordings: what broke, and the pause before the next try in ms.
fn broke(lines: &[Value]) -> Vec<(&str, Option<u64>)> {
    let lines = lines.iter().filter(|line| line["event"] == "broke");
    lines
        .map(|line| (line["what"].as_str().unwrap(), line["againMs"].as_u64()))
        .collect()
}

/// The capture ends although the window is there, then the graphics card is lost, and in the end
/// the window closes. The recording goes on after the first two, and after the third one there is
/// still a clip.
#[test]
fn a_broken_recording_goes_on_and_a_closed_one_can_still_be_saved() {
    unless_busy(|| {
        let folder = Folder::new("ends");
        let show = Show::start();
        let (mut settings, mut sources) = parts(&show, &folder);
        let made_up = || "made up".to_owned();
        let ends = vec![
            (3, Ended::Failed(made_up())),
            (3, Ended::DeviceLost(made_up())),
            (9, Ended::Closed),
        ];
        sources.pictures = ending(show, ends);
        let cards = Arc::new(AtomicUsize::new(0));
        let made = Arc::clone(&cards);
        settings.new_gpu = Box::new(move || {
            made.fetch_add(1, Ordering::Relaxed);
            Gpu::software()
        });
        let mut run = Run::start(Outside::default(), (settings, sources));
        run.until_state(EngineState::Recording);
        run.until_state(EngineState::Failed);
        run.until_state(EngineState::Recording);
        assert_eq!(cards.load(Ordering::Relaxed), 0);
        run.until_state(EngineState::Failed);
        run.until_state(EngineState::Recording);
        assert_eq!(cards.load(Ordering::Relaxed), 1);
        seconds(5.0);
        let at = run.save("across", 10);
        let across = run.until_saved("across", 10, at);
        run.until_state(EngineState::Idle);
        run.rests();
        seconds(2.0);
        let at = run.save("late", 5);
        let late = run.until_saved("late", 5, at);
        let lines = run.end(&folder)?;

        let restarted = across.said.shortened.map(|shortened| shortened.reason);
        assert_eq!(restarted, Some(ShortenedReason::Restarted));
        assert_eq!(late.said.shortened, None);
        assert_eq!(missing(&show, &folder, &across), [""; 0]);
        // More than three seconds after the last picture it counts back from that.
        assert_eq!(missing(&show, &folder, &late), ["content.window"]);
        assert_eq!(
            broke(&lines),
            [("pictures", Some(1_000)), ("card", Some(1_000))]
        );
        Ok(())
    });
}

/// Windows' own encoder, which breaks down after so many pictures.
struct Breaks {
    encoder: Box<dyn Encode>,
    left: u32,
}

impl Encode for Breaks {
    fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        self.left = self.left.checked_sub(1).ok_or("made up")?;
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

/// An encoder that breaks down gets one new session. When that breaks down too, the recording has
/// failed, but what it has can still be saved.
#[test]
fn a_broken_encoder_gets_one_new_try() {
    unless_busy(|| {
        let folder = Folder::new("encoder");
        let show = Show::start();
        let outside = Outside {
            open_encoder: Arc::new(|gpu, lock, settings| {
                let (pool, encoder) = open_encoder()(gpu, lock, settings)?;
                let left = 7 * 60;
                Ok((pool, Box::new(Breaks { encoder, left })))
            }),
            ..Outside::default()
        };
        let mut run = Run::start(outside, parts(&show, &folder));
        run.until_state(EngineState::Recording);
        run.until_state(EngineState::Failed);
        run.until_state(EngineState::Recording);
        run.until_state(EngineState::Failed);
        run.rests();
        seconds(2.0);
        assert_eq!(run.recorder.status().state, EngineState::Failed);
        // From three seconds after the last picture on, a clip counts back from that.
        let at = run.save("late", 5);
        let late = run.until_saved("late", 5, at);
        let lines = run.end(&folder)?;
        assert_eq!(late.said.shortened, None);
        assert_eq!(missing(&show, &folder, &late), ["content.window"]);
        assert_eq!(broke(&lines), [("encoder", Some(1_000)), ("encoder", None)]);
        Ok(())
    });
}

/// The game's pictures by the PC's clock.
struct ByClock(Box<dyn Pictures>);

impl Pictures for ByClock {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        let night_hns = clock_hns() - now_hns();
        let mut next = self.0.next(until_hns - night_hns, held)?;
        if let Some(Received { stamp, .. }) = &mut next {
            // By the picture's own time. It comes a little before that.
            let night_hns = with_night(stamp.ts_hns) - stamp.ts_hns;
            stamp.ts_hns += night_hns;
            stamp.arr_hns += night_hns;
        }
        Ok(next)
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.0.texture(slot)
    }

    fn shape(&self) -> Shape {
        self.0.shape()
    }
}

/// A source of sound by the PC's clock. It gives everything early ([`SOUND_EARLY_HNS`]). So what it
/// gave in the evening for a moment that then came only after the night, it gives once more in the
/// morning.
fn by_clock(source: Receiver<Event>) -> Receiver<Event> {
    let (to, from) = sync_channel(256);
    thread::spawn(move || {
        let mut evening = Vec::new();
        for event in source {
            let asleep_hns = ASLEEP_HNS.load(Ordering::Relaxed);
            let was_for_the_morning = |event: &Event| {
                let Event::Packet { ts_hns, .. } = event else {
                    return false;
                };
                *ts_hns >= asleep_hns
            };
            let mut events = Vec::new();
            if asleep_hns == i64::MAX {
                evening.push(event.clone());
            } else {
                events.extend(evening.drain(..).filter(was_for_the_morning));
            }
            events.push(event);
            for mut event in events {
                if let Event::Packet { ts_hns, .. } = &mut event
                    && *ts_hns >= asleep_hns
                {
                    *ts_hns += NIGHT_HNS;
                }
                if to.send(event).is_err() {
                    return;
                }
            }
        }
    });
    from
}

/// The PC sleeps for a night. The hold comes just before that and ends just after it, so none of
/// the recorder's threads runs in between, although the clock goes on.
#[test]
fn a_night_of_sleep_is_a_pause_like_any_other() {
    unless_busy(|| {
        let folder = Folder::new("night");
        let show = Show::start();
        let (settings, mut sources) = parts(&show, &folder);
        sources.pictures = Box::new(move || {
            let mut open = show.pictures();
            Box::new(move |gpu| Ok(Box::new(ByClock(open(gpu)?))))
        });
        sources.game = by_clock(sources.game);
        sources.mic = by_clock(sources.mic);
        let outside = Outside {
            now_hns: clock_hns,
            ..Outside::default()
        };
        let mut run = Run::start(outside, (settings, sources));
        run.until_state(EngineState::Recording);
        seconds(3.0);
        run.recorder.hold(Hold::DisplayOff, true);
        ASLEEP_HNS.store(now_hns(), Ordering::Relaxed);
        // The first thing in the morning: there is no new picture yet, so it is the evening's.
        let at = run.save("evening", 5);
        run.recorder.hold(Hold::DisplayOff, false);
        let evening = run.until_saved("evening", 5, at);
        run.until_is(EngineState::Recording);
        seconds(SOON);
        let at = run.save("soon", 5);
        let soon = run.until_saved("soon", 5, at);
        seconds(4.0);
        let at = run.save("later", 5);
        let later = run.until_saved("later", 5, at);
        let buffer = run.recorder.status().buffer;
        run.end(&folder)?;

        eprintln!("NUMBERS after the night: {buffer:?}");
        assert!(buffer.buffered_ms < 32_000);
        let why = |clip: &Clip| clip.said.shortened.map(|shortened| shortened.reason);
        assert_eq!(why(&evening), Some(ShortenedReason::JustStarted));
        assert_eq!(why(&soon), Some(ShortenedReason::Paused));
        assert_eq!(why(&later), None);
        // The encoder's last pictures only came out after the press, so its own last one can be a
        // moment older.
        let evening = missing(&show, &folder, &evening);
        assert!(
            evening.iter().all(|id| *id == "content.window"),
            "{evening:?}"
        );
        for clip in [&soon, &later] {
            assert_eq!(missing(&show, &folder, clip), [""; 0]);
        }
        Ok(())
    });
}

/// The game's pictures, which are said to be in HDR while `hdr` is on. What they look like then
/// doesn't matter here.
struct InHdr {
    pictures: Box<dyn Pictures>,
    hdr: Arc<AtomicBool>,
}

impl Pictures for InHdr {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        self.pictures.next(until_hns, held)
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.pictures.texture(slot)
    }

    fn shape(&self) -> Shape {
        Shape {
            hdr: self.hdr.load(Ordering::Relaxed),
            ..self.pictures.shape()
        }
    }
}

/// While the pictures are in HDR, the monitor's brightness is read at once and then every second.
/// On hold it isn't: the screen may be off. And once the window has closed it isn't either. In none
/// of these states does a thread wait for a time that has come, which would keep a processor busy.
#[test]
fn the_brightness_is_read_while_the_pictures_are_in_hdr() {
    let _alone = alone();
    let folder = Folder::new("hdr");
    let show = Show::start();
    let (settings, mut sources) = parts(&show, &folder);
    let hdr = Arc::new(AtomicBool::new(false));
    let is_hdr = Arc::clone(&hdr);
    // The window closes eight seconds after they were opened. The hold comes before that, and after
    // it they are opened again.
    let pictures = ending(show, vec![(8, Ended::Closed)]);
    sources.pictures = Box::new(move || {
        let (mut open, hdr) = (pictures(), Arc::clone(&is_hdr));
        Box::new(move |gpu| {
            let (pictures, hdr) = (open(gpu)?, Arc::clone(&hdr));
            Ok(Box::new(InHdr { pictures, hdr }))
        })
    });
    let count = Arc::new(AtomicUsize::new(0));
    let reads = Arc::clone(&count);
    sources.levels = Box::new(move || {
        reads.fetch_add(1, Ordering::Relaxed);
        Some((240.0, 1_000.0))
    });
    // How often it was read in this time.
    let reads = |time: f64| {
        let before = [&count, &LOOKS].map(|count| count.load(Ordering::Relaxed));
        seconds(time);
        let now = [&count, &LOOKS].map(|count| count.load(Ordering::Relaxed));
        let looks = (now[1] - before[1]) as f64 / time;
        eprintln!("NUMBERS {looks:.0} looks at the clock in a second");
        assert!(looks < MOST_LOOKS, "a thread doesn't rest");
        now[0] - before[0]
    };
    let outside = Outside {
        now_hns: clock_hns,
        ..Outside::default()
    };
    let mut run = Run::start(outside, (settings, sources));
    run.until_state(EngineState::Recording);
    let sdr = reads(1.5);
    hdr.store(true, Ordering::Relaxed);
    let on = reads(2.5);
    run.recorder.hold(Hold::DisplayOff, true);
    seconds(0.2);
    let held = reads(2.5);
    run.recorder.hold(Hold::DisplayOff, false);
    let on_again = reads(2.5);
    hdr.store(false, Ordering::Relaxed);
    seconds(0.5);
    let off = reads(1.5);
    hdr.store(true, Ordering::Relaxed);
    run.until_state(EngineState::Idle);
    let closed = reads(1.5);
    // Whether it lost ticks makes no difference here.
    let _ = run.end(&folder);
    let all = [sdr, on, held, on_again, off, closed];
    eprintln!("NUMBERS brightness was read: {all:?}");
    // At once, after one second and after two; a busy machine may be late with the last.
    assert!(
        (2..=3).contains(&on) && (2..=3).contains(&on_again),
        "{all:?}"
    );
    assert_eq!([sdr, held, off, closed], [0; 4], "{all:?}");
}

/// Two seconds of its pictures, taken as the recorder takes them: each tick gets the picture of
/// its time, also if the thread was held up, and no texture that is still needed is painted over.
#[test]
fn each_tick_gets_the_picture_of_its_time() {
    let show = Show::start();
    let gpu = Gpu::software().unwrap();
    let mut pictures = show.pictures()(&gpu).unwrap();
    let start_hns = now_hns();
    let mut pacer = Pacer::new(FrameRate::Fps60, start_hns, 0);
    let (mut shown, mut slots) = (Vec::new(), 0);
    let mut stops = [30, 60, 90].into_iter().peekable();
    while shown.len() < 120 {
        if stops.next_if(|stop| shown.len() >= *stop).is_some() {
            seconds(0.2);
        }
        let until_hns = pacer.next_deadline_hns();
        let held = |slot| pacer.held().any(|id| id == slot);
        let Some(picture) = pictures.next(until_hns, &held).unwrap() else {
            // One tick only: a picture may have come before the one after it.
            if pacer.is_due(now_hns()) {
                shown.extend(pacer.tick().frame);
            }
            continue;
        };
        while pacer.is_due(picture.stamp.arr_hns) {
            shown.extend(pacer.tick().frame);
        }
        let id = picture.slot.unwrap();
        assert!(pictures.texture(id).is_some());
        slots = slots.max(id as usize + 1);
        pacer.push(pacer::Frame {
            ts_hns: picture.stamp.ts_hns,
            id,
        });
    }
    let stats = pacer.stats();
    eprintln!("{stats:?}, {slots} textures");
    assert!(slots <= SLOTS_NEEDED, "{slots}");
    let log = show.log(now_hns());
    let times: Vec<i64> = log.frames().map(|frame| frame.target_hns).collect();
    let numbers = shown
        .iter()
        .map(|frame| times.binary_search(&frame.ts_hns).unwrap());
    let numbers: Vec<usize> = numbers.collect();
    let each = numbers.windows(2).all(|two| two[1] == two[0] + 1);
    assert!(each, "{numbers:?}");
}

/// The sound of one source from its beginning: when it began and its first channel, joined.
fn joined(from: &std::sync::mpsc::Receiver<Event>, channels: usize) -> (i64, Vec<f32>) {
    assert_eq!(from.recv().unwrap(), Event::Open { channels });
    let (mut began, mut heard) = (None, Vec::new());
    while heard.len() < 2 * SAMPLE_RATE as usize {
        let Event::Packet { ts_hns, data, .. } = from.recv().unwrap() else {
            panic!("only packets");
        };
        let began = *began.get_or_insert(ts_hns);
        let due = began + heard.len() as i64 * HNS_PER_SECOND / SAMPLE_RATE;
        assert_eq!(ts_hns, due, "no gap and no overlap");
        let from_windows = ts_hns + HNS_PER_SECOND / 100;
        assert!(now_hns() >= from_windows - SOUND_EARLY_HNS, "too early");
        heard.extend(data.chunks(channels).map(|frame| frame[0]));
        assert!(
            data.chunks(channels)
                .all(|frame| frame.iter().all(|v| *v == frame[0]))
        );
    }
    (began.unwrap(), heard)
}

/// Both sounds begin where the log and the design say: the game's with the flash, the
/// microphone's a quarter of a second later.
#[test]
fn the_beeps_are_where_the_log_says() {
    let show = Show::start();
    let (game, microphone) = (show.game(), show.microphone());
    let (game_began, game) = joined(&game, 2);
    let (mic_began, mic) = joined(&microphone, 1);
    let log = show.log(now_hns());
    let second = log.beeps().nth(1).unwrap().played_hns.unwrap();
    for (tone, began, heard) in [(Tone::Game, game_began, game), (Tone::Mic, mic_began, mic)] {
        let onset = second - began + i64::from(tone.offset_ms()) * HNS_PER_SECOND / 1_000;
        let onset = onset as f64 / HNS_PER_SECOND as f64;
        let hz = f64::from(tone.hz());
        let away = heard.iter().enumerate().map(|(n, &value)| {
            let t = n as f64 / SAMPLE_RATE as f64 - onset;
            let near = t.abs() < 0.2;
            let want = testsig::tone_burst_at(hz, testsig::BEEP_MS, t);
            if near {
                (f64::from(value) - want).abs()
            } else {
                0.0
            }
        });
        // The noise goes up to −61 dBFS, the beep to −30.
        let away = away.fold(0.0, f64::max);
        assert!(away < 0.001, "{tone:?}: {away}");
        assert!(heard.iter().any(|v| *v > 0.03), "{tone:?} is heard");
    }
}
