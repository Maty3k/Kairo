// SPDX-License-Identifier: GPL-3.0-or-later
//! The recording of one window or monitor: its video, its sound, its buffer and its saves, with
//! one start and one clock.
//!
//! **One owner.** The thread `recorder` starts the parts and ends them, which can take seconds. The
//! parts tell it what happens through one queue, and nobody else tells the recorder's state, so
//! that stays in order.
//!
//! **Nobody waits.** [`Pipeline::save`] and [`Pipeline::hold`] call the parts from the caller's
//! thread, because the moment of the call counts: the PC may sleep before another thread gets its
//! turn. They hold the recorder's lock only to look up the part. A part ends on the thread
//! `recorder` also if one of them still had it.
//!
//! **A new try** gets a new video on the same buffer and with the same start. Its encoder session
//! has the next number, so that no clip spans both, and the sound just goes on. When there is one is
//! in [`super::rules`].

#![cfg(windows)]

use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kairo_core::aligner::AlignerStats;
use kairo_core::timeline::HNS_PER_SECOND;
use kairo_rpc::{ClipFailed, EngineState, EngineStatus, FailedReason};

use super::follow::Recording;
use super::rules::{Broke, Course, Meter, Over};
use super::{LastWord, Tell, end, say};
use crate::log::Event;
use crate::parts::{NewPictures, ReadLevels, Settings, Sources, Store};
use crate::pipeline::{Hold, News, Pipeline};
use crate::save::Saver;
use crate::sound::{self, Sound};
use crate::store::Replay;
use crate::video::{self, End, Outside, Setup, Video};

/// What the clips' files are called after their date. Never a window's title.
const CLIP_NAME: &str = "Kairo";
/// How often the monitor's brightness is read while its pictures are in HDR. Windows has a slider
/// for white.
const LEVELS_EVERY_HNS: i64 = HNS_PER_SECOND;

/// Records one window or monitor. It is a [`Pipeline`] whose news go to the function that
/// [`Recorder::start`] gets. Dropping it stops it, and waits until its clips are written.
///
/// [`Pipeline::hold`] belongs on one thread: two calls at once could reach the parts in the wrong
/// order.
pub struct Recorder {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// What the calls on other threads need.
struct Shared {
    replay: Arc<Replay>,
    tell: Tell,
    orders: Sender<Order>,
    now_hns: fn() -> i64,
    state: Mutex<State>,
}

struct State {
    course: Course,
    parts: Parts,
    /// When the video and the sound had ended for good.
    ended_hns: Option<i64>,
}

/// The parts that run. Whoever ends one takes it out first.
#[derive(Default)]
struct Parts {
    video: Option<Arc<Video>>,
    sound: Option<Arc<Sound>>,
    saver: Option<Arc<Saver>>,
}

/// What the recorder's thread hears.
enum Order {
    /// From the video's session with this number.
    Video(u32, video::Told),
    Sound(sound::Told),
    /// A hold has begun or ended. The parts know it already.
    Held,
    /// Nothing more is to be recorded.
    Close,
    Stop,
}

impl Recorder {
    /// Starts to record. `tell` gets the news, from any thread, and must not wait.
    pub fn start(
        settings: Settings,
        sources: Sources,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Result<Recorder, String> {
        Recorder::start_with(Outside::default(), settings, sources, tell)
    }

    /// [`Recorder::start`] with another encoder than the real one.
    pub fn start_with(
        outside: Outside,
        settings: Settings,
        sources: Sources,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Result<Recorder, String> {
        let tell: Tell = Arc::new(tell);
        let start_hns = (outside.now_hns)();
        let replay = Replay::new(start_hns, &settings.video, settings.keep_seconds)?;
        let replay = Arc::new(replay);
        let news = Arc::clone(&tell);
        let folder = settings.folder.clone();
        let clips = Arc::clone(&replay);
        let clock = outside.now_hns;
        let saver = Saver::start_with(clock, clips, folder, CLIP_NAME, move |what| news(what))?;
        let (orders, queue) = mpsc::channel();
        let told = orders.clone();
        let sound = Sound::start_with(
            clock,
            start_hns,
            sources.game,
            sources.mic,
            Arc::clone(&replay) as Arc<dyn Store>,
            move |what| {
                let _ = told.send(Order::Sound(what));
            },
        )?;
        let shared = Arc::new(Shared {
            replay,
            tell,
            orders,
            now_hns: clock,
            state: Mutex::new(State {
                course: Course::new(start_hns),
                parts: Parts {
                    video: None,
                    sound: Some(Arc::new(sound)),
                    saver: Some(Arc::new(saver)),
                },
                ended_hns: None,
            }),
        });
        let mut owner = Owner {
            shared: Arc::clone(&shared),
            outside,
            settings,
            new_pictures: sources.pictures,
            read_levels: sources.levels,
            start_hns,
            session: 0,
            epoch: 0,
            card_lost: false,
            levels_hns: None,
            meter: Meter::default(),
            told: EngineState::Idle,
        };
        owner.open_video()?;
        let thread = thread::Builder::new().name("recorder".to_owned());
        let thread = thread.spawn(move || owner.run(&queue));
        let failed = |e| format!("couldn't start the recorder's thread: {e}");
        Ok(Recorder {
            shared,
            thread: Some(thread.map_err(failed)?),
        })
    }
}

impl Pipeline for Recorder {
    fn save(&self, job_id: String, seconds: u32, pressed_hns: i64) {
        let saver = self.shared.state().parts.saver.clone();
        match saver {
            Some(saver) => saver.save(job_id, seconds, pressed_hns),
            None => (self.shared.tell)(News::Failed(ClipFailed {
                job_id,
                reason: FailedReason::Internal,
                message: "the recorder is ending".to_owned(),
            })),
        }
    }

    fn status(&self) -> EngineStatus {
        self.shared.status()
    }

    fn hold(&self, why: Hold, on: bool) {
        let now_hns = (self.shared.now_hns)();
        let (held, video, sound) = {
            let mut state = self.shared.state();
            let Some(held) = state.course.hold(why, on, now_hns) else {
                return;
            };
            (held, state.parts.video.clone(), state.parts.sound.clone())
        };
        if let Some(video) = video {
            video.hold(held);
        }
        if let Some(sound) = sound {
            sound.hold(held);
        }
        self.shared.order(Order::Held);
    }

    fn stop(&self) {
        self.shared.order(Order::Stop);
    }
}

impl Recording for Recorder {
    fn began_hns(&self) -> Option<i64> {
        self.shared.state().course.began_hns()
    }

    fn over(&self) -> Option<Over> {
        self.shared.state().course.over()
    }

    fn ended_hns(&self) -> Option<i64> {
        self.shared.state().ended_hns
    }

    fn close(&self) {
        self.shared.order(Order::Close);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    /// The state, also if a thread has panicked while it had the lock.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn order(&self, order: Order) {
        // It fails only if the recorder's thread has ended, and then there is nothing to do.
        let _ = self.orders.send(order);
    }

    fn status(&self) -> EngineStatus {
        let now_hns = (self.now_hns)();
        let (state, held, saver) = {
            let state = self.state();
            let course = &state.course;
            (
                course.state(now_hns),
                course.held(),
                state.parts.saver.clone(),
            )
        };
        EngineStatus {
            state,
            buffer: self.replay.status(),
            game: None,
            saves_in_flight: saver.map_or(0, |saver| saver.in_flight()),
            session_locked: held.locked,
            display_on: !held.display_off,
        }
    }

    /// Lets other threads call `video`, once it is on hold or not as the recording is.
    fn put_in(&self, video: Video) {
        let mut on_hold = false;
        loop {
            {
                let mut state = self.state();
                let held = state.course.held().any();
                if held == on_hold {
                    state.parts.video = Some(Arc::new(video));
                    return;
                }
                on_hold = held;
            }
            video.hold(on_hold);
        }
    }
}

/// What the recorder's thread works with.
struct Owner {
    shared: Arc<Shared>,
    outside: Outside,
    settings: Settings,
    new_pictures: NewPictures,
    read_levels: ReadLevels,
    start_hns: i64,
    /// The video that counts. What an earlier one still says goes nowhere.
    session: u32,
    /// The next video's first encoder session.
    epoch: u32,
    /// The next try needs another device.
    card_lost: bool,
    /// When to read the monitor's brightness, while its pictures are in HDR.
    levels_hns: Option<i64>,
    meter: Meter,
    /// The state that was told last. Nobody needs to be told that it begins idle.
    told: EngineState,
}

impl Owner {
    fn run(mut self, queue: &Receiver<Order>) {
        let _stopped = LastWord(Arc::clone(&self.shared.tell));
        let ran = catch_unwind(AssertUnwindSafe(|| self.work(queue)));
        if ran.is_err() {
            say("a bug in the recorder's thread");
        }
        self.end();
    }

    fn work(&mut self, queue: &Receiver<Order>) {
        loop {
            match queue.recv_timeout(self.wait()) {
                Ok(Order::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Order::Video(session, told)) if session == self.session => self.video(told),
                Ok(Order::Sound(told)) => self.sound(told),
                Ok(Order::Close) => self.close(),
                // The state is looked at below.
                Ok(Order::Video(..) | Order::Held) | Err(RecvTimeoutError::Timeout) => {}
            }
            self.look();
        }
    }

    fn now_hns(&self) -> i64 {
        (self.outside.now_hns)()
    }

    /// How long there is nothing to do, unless something is told. A time that has come would make
    /// this nothing, again and again: so [`Owner::look`] sets each of them anew, whatever the state,
    /// and [`Course::next_hns`] only gives one that is still to come.
    fn wait(&self) -> Duration {
        let now_hns = self.now_hns();
        let next = [
            self.shared.state().course.next_hns(now_hns),
            self.levels_hns,
            Some(self.meter.next_hns()),
        ];
        let next_hns = next.into_iter().flatten().min().unwrap_or(now_hns);
        let wait = u64::try_from(next_hns - now_hns).unwrap_or(0);
        Duration::from_nanos(wait.saturating_mul(100))
    }

    /// Does what the clock says, and tells what has changed.
    fn look(&mut self) {
        let now_hns = self.now_hns();
        if self.shared.state().course.tries_again(now_hns) {
            self.try_again();
        }
        self.read_levels();
        self.tell_state();
        if self.meter.is_due(now_hns)
            && let Some(buffer) = self.meter.look(now_hns, self.shared.replay.status())
        {
            (self.shared.tell)(News::Buffer(buffer));
        }
    }

    fn tell_state(&mut self) {
        let status = self.shared.status();
        if mem::replace(&mut self.told, status.state) != status.state {
            (self.shared.tell)(News::Status(status));
        }
    }

    fn open_video(&mut self) -> Result<(), String> {
        self.session += 1;
        let (session, orders) = (self.session, self.shared.orders.clone());
        let outside = Outside {
            open_encoder: Arc::clone(&self.outside.open_encoder),
            now_hns: self.outside.now_hns,
        };
        let setup = Setup {
            gpu: self.settings.gpu.clone(),
            video: self.settings.video,
            start_hns: self.start_hns,
            epoch: self.epoch,
        };
        let store = Arc::clone(&self.shared.replay) as Arc<dyn Store>;
        let tell = move |told| {
            let _ = orders.send(Order::Video(session, told));
        };
        let video = Video::start_with(outside, setup, (self.new_pictures)(), store, tell)?;
        self.shared.put_in(video);
        Ok(())
    }

    fn video(&mut self, told: video::Told) {
        let now_hns = self.now_hns();
        match told {
            video::Told::Records => self.shared.state().course.records(now_hns),
            video::Told::Unusable(why) => {
                say(&format!("the pictures can't be used: {why}"));
                self.shared.state().course.unusable();
            }
            video::Told::Hdr(on) => self.levels_hns = on.then_some(now_hns),
            video::Told::Ended(End::Closed) => self.close(),
            // Only this thread stops it, and then hears no more of it.
            video::Told::Ended(End::Stopped) => {}
            video::Told::Ended(End::Pictures(why)) => self.broke(Broke::Pictures, &why),
            video::Told::Ended(End::DeviceLost(why)) => self.broke(Broke::Card, &why),
            video::Told::Ended(End::Encoder(why)) => self.broke(Broke::Encoder, &why),
        }
    }

    fn sound(&self, told: sound::Told) {
        // Its sources are closed when the recording is over, and that is no news.
        if self.shared.state().course.over().is_some() {
            return;
        }
        let (track, there) = match told {
            sound::Told::Open(track) => (Some(track), true),
            sound::Told::Closed(track, why) | sound::Told::Failed(track, why) => {
                say(&format!("the track {track:?} has no sound: {why}"));
                (Some(track), false)
            }
            sound::Told::Ended(why) => {
                say(&format!("there is no more sound: {why}"));
                (None, false)
            }
        };
        self.settings.log.write(Event::Sound { track, there });
    }

    /// The video has ended, and what it recorded is still there.
    fn broke(&mut self, what: Broke, why: &str) {
        say(&format!("the recording broke off: {why}"));
        self.end_video();
        self.card_lost |= what == Broke::Card;
        let now_hns = self.now_hns();
        let again_hns = self.shared.state().course.broke(what, now_hns);
        let again_ms = again_hns.map(|at| u32::try_from((at - now_hns) / 10_000).unwrap_or(0));
        self.settings.log.write(Event::Broke { what, again_ms });
        if again_hns.is_none() {
            self.end_loops();
        }
    }

    fn try_again(&mut self) {
        if self.card_lost {
            match (self.settings.new_gpu)() {
                Ok(gpu) => self.settings.gpu = gpu,
                Err(why) => return self.broke(Broke::Card, &why),
            }
            self.card_lost = false;
        }
        if let Err(why) = self.open_video() {
            self.broke(Broke::Pictures, &why);
        }
    }

    /// Reads the monitor's brightness when it is time to. During a hold there is nothing to
    /// convert, and its screen may be off.
    fn read_levels(&mut self) {
        let now_hns = self.now_hns();
        if self.levels_hns.is_none_or(|due_hns| due_hns > now_hns) {
            return;
        }
        // Before anything that can end this here: the thread waits for that time.
        self.levels_hns = Some(now_hns + LEVELS_EVERY_HNS);
        let (held, video) = {
            let state = self.shared.state();
            (state.course.held().any(), state.parts.video.clone())
        };
        if !held
            && let Some(video) = video
            && let Some((sdr_white, peak)) = (self.read_levels)()
        {
            video.set_hdr_levels(sdr_white, peak);
        }
    }

    /// There is nothing more to record. What the buffer has can still be saved.
    fn close(&mut self) {
        self.shared.state().course.closed();
        self.tell_state();
        self.end_loops();
    }

    fn end_loops(&mut self) {
        self.end_video();
        let sound = self.shared.state().parts.sound.take();
        if let Some(sound) = sound {
            let counts = sound.counts();
            end(sound);
            let refused = self.shared.replay.counts().refused;
            self.settings.log.write(sound_ended(&counts, refused));
        }
        let now_hns = self.now_hns();
        self.shared.state().ended_hns.get_or_insert(now_hns);
    }

    fn end_video(&mut self) {
        // Nothing that it still says counts.
        self.session += 1;
        self.levels_hns = None;
        let video = self.shared.state().parts.video.take();
        if let Some(video) = video {
            let counts = video.counts();
            self.epoch = self.epoch.max(counts.epoch) + 1;
            end(video);
            self.settings.log.write(video_ended(&counts));
        }
    }

    /// The end of everything: the loops first, so that their last packets reach the buffer, and
    /// then the saves that have begun.
    fn end(&mut self) {
        self.end_loops();
        let saver = self.shared.state().parts.saver.take();
        saver.into_iter().for_each(end);
    }
}

fn video_ended(counts: &video::Counts) -> Event {
    let ms = |hns: i64| u32::try_from(hns / 10_000).unwrap_or(0);
    let packets = i64::try_from(counts.packets).unwrap_or(i64::MAX);
    Event::VideoEnded {
        ticks: counts.ticks,
        fresh: counts.fresh,
        empty: counts.empty,
        filled: counts.filled,
        left_out: counts.left_out,
        skipped: counts.skipped,
        delay_ms: ms(counts.delay_hns / packets.max(1)),
        longest_delay_ms: ms(counts.longest_delay_hns),
    }
}

fn sound_ended(counts: &sound::Counts, refused: u64) -> Event {
    let jumps = |source: &AlignerStats| {
        source.discontinuity_resyncs + source.gap_resyncs + source.overlap_resyncs
    };
    Event::SoundEnded {
        game_jumps: jumps(&counts.game),
        mic_jumps: jumps(&counts.mic),
        lost: counts.lost,
        skipped: counts.skipped,
        failures: counts.failures,
        refused,
    }
}
