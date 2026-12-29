// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine as its clients see it: `kairo-pipe`'s [`Service`] on top of a [`Pipeline`].
//!
//! The key, the pipe and the recorder's news meet in [`Control`]. A press of the key and a
//! `clip.save` become the same kind of job, on one list, and the list decides what the clients
//! hear. The recorder promises one end for each save. Here a second end goes nowhere, and a save
//! that is still on the list when the recorder has stopped, or its time is up, ends as
//! `clip.failed`. So each save ends exactly once for the clients, whatever the recorder does.
//!
//! `shell` has the first thread, and says in which order everything ends.

// Only the first thread uses some of this, and it is for Windows only.
#![cfg_attr(not(windows), allow(dead_code))]

use std::mem;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::rpc::RpcError;
use kairo_core::time;
use kairo_pipe::{Server, Service};
use kairo_rpc::{
    ClipFailed, ClipLength, ClipSaveParams, EngineState, EngineStatus, ErrorData, FailedReason,
    JobRef, Notification,
};
use serde::{Deserialize, Serialize};

use crate::cli::exit;
use crate::log::{Event, Log};
use crate::pipeline::{Hold, News, Pipeline};

/// The key that saves a clip: Alt+F8, for 30 s. SP5 may change it. Only this and the usage text in
/// [`crate::cli`] name it.
pub const SAVE_KEY: SaveKey = SaveKey {
    id: "short",
    seconds: 30,
    modifiers: 0x1, // MOD_ALT
    vk: 0x77,       // VK_F8
};

/// A key that saves a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveKey {
    /// What `clip.save` calls it (`bindingId`).
    pub id: &'static str,
    /// How long its clips are.
    pub seconds: u32,
    /// The keys to hold down with it, as `RegisterHotKey` takes them: `MOD_ALT` and so on.
    pub modifiers: u32,
    /// Its virtual-key code.
    pub vk: u32,
}

/// How long the engine's end may wait.
#[derive(Clone, Copy)]
struct Limits {
    /// For the recorder to stop, once its saves have ended. When Windows ends, this is all the time
    /// there is, for the saves too.
    stop: Duration,
    /// For one save to end.
    save: Duration,
}

/// - `stop`: with [`CLOSE_LIMIT`] it stays below the 30 s that Windows gives an engine which is
///   saving a clip (`shell`).
/// - `save`: the saver gives each save its end, and gives up a disk that needs more than 300 s for
///   one file. It may first be busy with a file that an earlier engine left. So only a bug takes
///   longer than this.
const LIMITS: Limits = Limits {
    stop: Duration::from_secs(15),
    save: Duration::from_secs(620),
};
/// How long the pipe may take after that to send what it still has, and close.
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
/// What Windows tells and what the engine sees of the key are the same press if there is less than
/// this between them, in 100 ns.
const SAME_PRESS_HNS: u64 = 500 * 10_000;
/// How often the news' thread looks at the clock.
const LOOK: Duration = Duration::from_millis(500);
/// The most that counts between two looks at the clock. If it was longer, the PC slept: its clocks
/// go on meanwhile, and nothing else does.
const COUNTS: Duration = Duration::from_secs(1);

/// Who hears what the engine tells: the pipe's [`Server`]. The tests have their own.
pub trait Clients: Send {
    /// Tells every client that wants to know. It never waits.
    fn tell(&self, news: Notification);

    /// Sends what is still queued, and closes the pipe.
    fn close(self: Box<Self>);
}

impl Clients for Server {
    fn tell(&self, news: Notification) {
        Server::tell(self, news);
    }

    fn close(self: Box<Self>) {
        Server::close(*self);
    }
}

/// Why the engine ends. The first reason counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum End {
    /// Somebody asked for it, with `engine.shutdown` or by closing its window.
    Asked,
    /// Windows ends, or the user signs out.
    Windows,
    /// The pipe can't be used, so that nobody could ask the engine for anything.
    Pipe,
    /// The recorder stopped by itself.
    Recorder,
}

impl End {
    /// The program's exit code.
    pub fn code(self) -> u8 {
        match self {
            End::Asked | End::Windows => exit::OK,
            End::Pipe | End::Recorder => exit::FAILED,
        }
    }
}

/// What asked for a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum By {
    /// The key.
    Key,
    /// `clip.save`.
    Call,
}

/// What Windows says about this session and its screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The session is locked, or not.
    Locked(bool),
    /// It is on a screen, here or in a remote desktop, or not.
    Connected(bool),
    /// The screens are on, or not. Dimmed ones are on: they show the picture.
    ScreensOn(bool),
    /// The PC goes to sleep, or has woken up.
    Asleep(bool),
}

/// Whether there is anything to see. While there isn't, recording is on hold.
///
/// - **Locked** is also a session that no screen shows: somebody else is signed in at the PC, or
///   the remote desktop has gone. A session that is used from another PC records like any other.
/// - **The screens are off** also while the PC sleeps. Its clock runs on in the meantime, so
///   without this the recorder would find hours to fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sight {
    locked: bool,
    connected: bool,
    screens_on: bool,
    /// Whether a PC with Modern Standby says this is unknown \[Unverified\]. It switches its screens
    /// off first (Microsoft Learn, "Modern Standby states"), so it makes no difference.
    asleep: bool,
}

impl Default for Sight {
    /// Everything can be seen, until Windows says otherwise.
    fn default() -> Self {
        Sight {
            locked: false,
            connected: true,
            screens_on: true,
            asleep: false,
        }
    }
}

impl Sight {
    fn after(mut self, change: Change) -> Sight {
        match change {
            Change::Locked(locked) => self.locked = locked,
            Change::Connected(connected) => self.connected = connected,
            Change::ScreensOn(on) => self.screens_on = on,
            Change::Asleep(asleep) => self.asleep = asleep,
        }
        self
    }

    fn locked(self) -> bool {
        self.locked || !self.connected
    }

    fn screens_off(self) -> bool {
        self.asleep || !self.screens_on
    }
}

/// What the key, the pipe and the recorder's news share. It never waits, and calls the recorder
/// without holding its own lock, so no thread here waits for another.
pub struct Control {
    pipeline: Arc<dyn Pipeline>,
    log: Log,
    /// Begins the job ids, so that no two runs of the engine have one in common.
    run: u64,
    limits: Limits,
    state: Mutex<State>,
    /// Wakes the first thread, once there is one.
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct State {
    /// How many saves have begun.
    begun: u64,
    /// The ones that haven't ended.
    saves: Vec<Save>,
    /// When Windows last told of a press.
    told_hns: Option<i64>,
    /// The last press that only the engine saw.
    seen_hns: Option<i64>,
    sight: Sight,
    recorder: Option<EngineState>,
    /// Once the engine ends.
    ending: Option<Ending>,
    /// The clients have heard everything, and the pipe is closed.
    ended: bool,
}

/// The engine's end, and what it waits for: one save after the other, and then the recorder.
struct Ending {
    why: End,
    /// Windows ends, whatever the engine's own reason is.
    windows: bool,
    /// How many saves hadn't ended at the last look.
    saves: usize,
    /// How long it has waited for the next one to end, or for the recorder.
    waited: Duration,
    /// When that was looked at.
    looked: Instant,
}

struct Save {
    job: u64,
    job_id: String,
    began: Instant,
}

impl Control {
    /// The control side of a recorder that runs already.
    pub fn new(pipeline: Arc<dyn Pipeline>, log: Log) -> Arc<Control> {
        log.write(Event::Started);
        Arc::new(Control::with_limits(pipeline, log, LIMITS))
    }

    fn with_limits(pipeline: Arc<dyn Pipeline>, log: Log, limits: Limits) -> Control {
        Control {
            pipeline,
            log,
            run: time::unix_millis_now(),
            limits,
            state: Mutex::default(),
            wake: OnceLock::new(),
        }
    }

    /// Begins to end the engine. It waits for nothing: `shell` says what follows. Only the first
    /// call does anything, except that Windows' end leaves less time from then on.
    pub fn end(&self, why: End) {
        let windows = why == End::Windows;
        let saving = {
            let mut state = self.state();
            if let Some(ending) = &mut state.ending {
                if windows && !ending.windows {
                    ending.windows = true;
                    ending.waited = Duration::ZERO;
                }
                return;
            }
            state.ending = Some(Ending {
                why,
                windows,
                saves: state.saves.len(),
                waited: Duration::ZERO,
                looked: Instant::now(),
            });
            count(&state.saves)
        };
        self.log.write(Event::Ending { why, saving });
        self.pipeline.stop();
        self.wake();
    }

    /// Windows tells that the key was pressed at this moment, QPC time in 100 ns.
    pub(crate) fn pressed(&self, at_hns: i64) {
        let known = {
            let mut state = self.state();
            state.told_hns = Some(at_hns);
            // Told so late that the save has begun without it.
            state.seen_hns.take_if(|seen| is_same_press(*seen, at_hns))
        };
        if known.is_none() {
            self.save_at(at_hns);
        }
    }

    /// The engine saw it go down at this moment ([`crate::key`]), a little while ago. If Windows
    /// hasn't told of that, the save begins now.
    pub(crate) fn seen(&self, at_hns: i64) {
        let told = {
            let mut state = self.state();
            let told = state
                .told_hns
                .is_some_and(|told| is_same_press(told, at_hns));
            if !told {
                state.seen_hns = Some(at_hns);
            }
            told
        };
        self.log.write(Event::KeySeen { told });
        if !told {
            self.save_at(at_hns);
        }
    }

    fn save_at(&self, pressed_hns: i64) {
        // An engine that ends refuses it. Nobody waits for the answer, and the log has it.
        let _ = self.begin(SAVE_KEY.seconds, Some(pressed_hns), By::Key);
    }

    /// Whether the recorder records, so that a press would give a clip.
    pub(crate) fn records(&self) -> bool {
        self.state().recorder == Some(EngineState::Recording)
    }

    /// Windows said something about the session or the screens. The recorder hears of it if that
    /// begins or ends a reason to hold. Only the first thread calls this, so the order stays right.
    pub(crate) fn changed(&self, change: Change) {
        let (before, now) = {
            let mut state = self.state();
            let before = state.sight;
            state.sight = before.after(change);
            (before, state.sight)
        };
        let on = now.locked();
        if on != before.locked() {
            self.log.write(Event::Locked { on });
            self.pipeline.hold(Hold::Locked, on);
        }
        let on = now.screens_off();
        if on != before.screens_off() {
            self.log.write(Event::ScreensOff { on });
            self.pipeline.hold(Hold::DisplayOff, on);
        }
    }

    /// How many saves haven't ended.
    pub(crate) fn saving(&self) -> u32 {
        count(&self.state().saves)
    }

    /// Why the engine ends, once it does.
    pub(crate) fn ending(&self) -> Option<End> {
        self.state().ending.as_ref().map(|ending| ending.why)
    }

    /// Whether the clients have heard everything and the pipe is closed, or nobody waits for that
    /// any longer.
    pub(crate) fn has_ended(&self) -> bool {
        let ended = self.state().ended;
        ended || self.is_late(CLOSE_LIMIT)
    }

    /// Calls this whenever the first thread has something to look at.
    pub(crate) fn wake_with(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.wake.set(Box::new(wake));
    }

    pub(crate) fn log(&self) -> &Log {
        &self.log
    }

    fn begin(&self, seconds: u32, pressed: Option<i64>, by: By) -> Result<JobRef, RpcError> {
        let now = now_hns();
        let pressed_hns = press_time(pressed, now);
        let (job, job_id) = {
            let mut state = self.state();
            if state.ending.is_some() {
                drop(state);
                self.log.write(Event::SaveRefused { by });
                return Err(ErrorData::Busy.error("the engine is ending"));
            }
            state.begun += 1;
            let job = state.begun;
            let job_id = format!("{:x}-{job}", self.run);
            // On the list before the recorder knows of it, so that no end comes too early.
            state.saves.push(Save {
                job,
                job_id: job_id.clone(),
                began: Instant::now(),
            });
            (job, job_id)
        };
        self.log.write(Event::SaveBegan {
            job,
            seconds,
            by,
            late_ms: u32::try_from((now - pressed_hns) / 10_000).unwrap_or(u32::MAX),
        });
        self.pipeline.save(job_id.clone(), seconds, pressed_hns);
        Ok(JobRef { job_id })
    }

    /// Passes the recorder's news on until it has stopped or its time is up. Then it ends what is
    /// left, and closes the pipe.
    fn pass_on(&self, news: &Receiver<News>, clients: Box<dyn Clients>) {
        loop {
            match news.recv_timeout(LOOK) {
                Ok(News::Stopped) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(news) => {
                    if let Some(news) = self.hear(news) {
                        clients.tell(news);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.is_late(Duration::ZERO) {
                self.log.write(Event::TimeUp);
                break;
            }
        }
        // Nobody may have asked it to stop. From here on no save begins.
        self.end(End::Recorder);
        let left = mem::take(&mut self.state().saves);
        for save in left {
            let failed = ClipFailed {
                job_id: save.job_id.clone(),
                reason: FailedReason::Internal,
                message: "the engine ended before the clip was written".to_owned(),
            };
            self.log_failed(&save, failed.reason);
            clients.tell(Notification::ClipFailed(failed));
        }
        clients.close();
        self.log.write(Event::Ended);
    }

    /// Notes a piece of news, and gives what the clients hear of it.
    fn hear(&self, news: News) -> Option<Notification> {
        match news {
            News::Status(status) => {
                let state = status.state;
                if self.state().recorder.replace(state) != Some(state) {
                    self.log.write(Event::Recorder { state });
                    self.wake();
                }
                None
            }
            News::Buffer(buffer) => Some(Notification::BufferStatus(buffer)),
            News::Saved(clip) => {
                let save = self.over(&clip.job_id)?;
                self.log.write(Event::Saved {
                    job: save.job,
                    took_ms: ms(save.began.elapsed()),
                    clip_ms: clip.duration_ms,
                    shortened: clip.shortened.map(|short| short.reason),
                });
                Some(Notification::ClipSaved(clip))
            }
            News::Failed(failed) => {
                let save = self.over(&failed.job_id)?;
                self.log_failed(&save, failed.reason);
                Some(Notification::ClipFailed(failed))
            }
            News::Stopped => None,
        }
    }

    /// Takes a save that has ended off the list. `None` if it isn't there.
    fn over(&self, job_id: &str) -> Option<Save> {
        let (save, last) = {
            let mut state = self.state();
            let at = state.saves.iter().position(|save| save.job_id == job_id)?;
            (state.saves.remove(at), state.saves.is_empty())
        };
        if last {
            self.wake();
        }
        Some(save)
    }

    fn log_failed(&self, save: &Save, reason: FailedReason) {
        self.log.write(Event::Failed {
            job: save.job,
            took_ms: ms(save.began.elapsed()),
            reason,
        });
    }

    /// Whether the engine's end has waited too long for what comes next, and `more` than that.
    fn is_late(&self, more: Duration) -> bool {
        let mut state = self.state();
        let saves = state.saves.len();
        let Some(ending) = &mut state.ending else {
            return false;
        };
        let now = Instant::now();
        ending.waited += (now - ending.looked).min(COUNTS);
        ending.looked = now;
        // Windows doesn't wait longer because a save has ended.
        if saves < ending.saves && !ending.windows {
            ending.waited = Duration::ZERO;
        }
        ending.saves = saves;
        let limit = if saves == 0 || ending.windows {
            self.limits.stop
        } else {
            self.limits.save
        };
        ending.waited >= limit + more
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// The state, even if a thread has panicked while it held the lock.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Service for Control {
    /// The recorder's own answer, with what this side knows better.
    fn status(&self) -> EngineStatus {
        let status = self.pipeline.status();
        let state = self.state();
        EngineStatus {
            saves_in_flight: count(&state.saves),
            session_locked: state.sight.locked(),
            display_on: !state.sight.screens_off(),
            ..status
        }
    }

    fn save(&self, save: ClipSaveParams) -> Result<JobRef, RpcError> {
        let seconds = match save.length()? {
            ClipLength::Seconds(seconds) => seconds,
            ClipLength::Binding(id) if id == SAVE_KEY.id => SAVE_KEY.seconds,
            ClipLength::Binding(_) => {
                return Err(ErrorData::NotFound.error("there is no such key binding"));
            }
        };
        self.begin(seconds, save.qpc, By::Call)
    }

    fn shutdown(&self) {
        self.end(End::Asked);
    }
}

/// Starts the thread that passes the recorder's news on to the clients and the log. If it can't
/// start, or it panics, the engine ends.
pub(crate) fn pass_on(control: &Arc<Control>, news: Receiver<News>, clients: Box<dyn Clients>) {
    let thread = NewsThread(Arc::clone(control));
    let _ = thread::Builder::new()
        .name("news".to_owned())
        .spawn(move || thread.run(&news, clients));
}

/// The news' thread. When it goes, for whatever reason, the clients hear nothing more.
struct NewsThread(Arc<Control>);

impl NewsThread {
    fn run(self, news: &Receiver<News>, clients: Box<dyn Clients>) {
        self.0.pass_on(news, clients);
    }
}

impl Drop for NewsThread {
    fn drop(&mut self) {
        self.0.end(End::Recorder);
        self.0.state().ended = true;
        self.0.wake();
    }
}

/// Where the clip ends, as the contract says: at the press, or now if the call names none or one
/// that is still to come. Never below 0, so that nobody has to think about overflow.
fn press_time(pressed: Option<i64>, now: i64) -> i64 {
    pressed.map_or(now, |at| at.min(now).max(0))
}

fn is_same_press(a_hns: i64, b_hns: i64) -> bool {
    a_hns.abs_diff(b_hns) < SAME_PRESS_HNS
}

/// Now, in the clock of [`Pipeline::save`]. Only Windows has QPC; elsewhere it is a clock for the
/// tests, which has run for an hour at the start, since a PC's has run for a while too.
pub(crate) fn now_hns() -> i64 {
    #[cfg(windows)]
    let now = kairo_window::platform::now_hns();
    #[cfg(not(windows))]
    let now = {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = START.get_or_init(Instant::now);
        let ran = Duration::from_secs(3_600) + start.elapsed();
        i64::try_from(ran.as_nanos() / 100).unwrap_or(i64::MAX)
    };
    now
}

fn count(saves: &[Save]) -> u32 {
    u32::try_from(saves.len()).unwrap_or(u32::MAX)
}

fn ms(time: Duration) -> u32 {
    u32::try_from(time.as_millis()).unwrap_or(u32::MAX)
}

/// A recorder and clients that aren't there, for the control side's tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::mpsc::{self, Sender};
    use std::thread::JoinHandle;

    use kairo_rpc::{BufferStatus, ClipSaved, Game};

    use super::*;

    /// What a text from outside could look like. The log must never have it.
    pub(crate) const PRIVATE: &str = r"C:\Users\somebody\My diary - Notepad";

    /// What the recorder was asked.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Asked {
        Save(String, u32, i64),
        Hold(Hold, bool),
        Stop,
    }

    /// A recorder that notes what it is asked. Each save gives a clip after `takes`, or never.
    pub(crate) struct MadeUp {
        takes: Option<Duration>,
        asked: Mutex<Vec<Asked>>,
        saves: Mutex<Vec<JoinHandle<()>>>,
        pub(crate) news: Sender<News>,
    }

    impl MadeUp {
        pub(crate) fn new(takes: Option<Duration>) -> (Arc<MadeUp>, Receiver<News>) {
            let (news, told) = mpsc::channel();
            let recorder = MadeUp {
                takes,
                asked: Mutex::default(),
                saves: Mutex::default(),
                news,
            };
            (Arc::new(recorder), told)
        }

        pub(crate) fn asked(&self) -> Vec<Asked> {
            self.asked.lock().unwrap().clone()
        }

        /// Waits until it was asked this many things.
        #[cfg(windows)]
        pub(crate) fn wait_until_asked(&self, times: usize) {
            let began = Instant::now();
            while self.asked().len() < times {
                assert!(
                    began.elapsed() < Duration::from_secs(10),
                    "{:?}",
                    self.asked()
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    impl Pipeline for MadeUp {
        fn save(&self, job_id: String, seconds: u32, pressed_hns: i64) {
            let asked = Asked::Save(job_id.clone(), seconds, pressed_hns);
            self.asked.lock().unwrap().push(asked);
            if let Some(takes) = self.takes {
                let news = self.news.clone();
                let save = thread::spawn(move || {
                    thread::sleep(takes);
                    // The test may be over.
                    let _ = news.send(News::Saved(clip(&job_id)));
                });
                self.saves.lock().unwrap().push(save);
            }
        }

        fn status(&self) -> EngineStatus {
            EngineStatus {
                state: EngineState::Recording,
                buffer: BufferStatus {
                    buffered_ms: 1,
                    capacity_ms: 2,
                    bytes: 3,
                },
                game: Some(Game {
                    name: PRIVATE.to_owned(),
                }),
                saves_in_flight: 99,
                session_locked: false,
                display_on: false,
            }
        }

        fn hold(&self, why: Hold, on: bool) {
            self.asked.lock().unwrap().push(Asked::Hold(why, on));
        }

        /// Stops once the saves have ended, unless they never do.
        fn stop(&self) {
            self.asked.lock().unwrap().push(Asked::Stop);
            if self.takes.is_some() {
                let saves = mem::take(&mut *self.saves.lock().unwrap());
                let news = self.news.clone();
                thread::spawn(move || {
                    saves.into_iter().for_each(|save| save.join().unwrap());
                    let _ = news.send(News::Stopped);
                });
            }
        }
    }

    pub(crate) fn clip(job_id: &str) -> ClipSaved {
        ClipSaved {
            job_id: job_id.to_owned(),
            clip_id: PRIVATE.to_owned(),
            file_name: PRIVATE.to_owned(),
            duration_ms: 30_000,
            shortened: None,
            missing_sound: Vec::new(),
        }
    }

    pub(crate) fn failed(job_id: &str, reason: FailedReason) -> ClipFailed {
        ClipFailed {
            job_id: job_id.to_owned(),
            reason,
            message: PRIVATE.to_owned(),
        }
    }

    /// What the clients heard: `None` when the pipe closed.
    pub(crate) struct Listening(pub(crate) Sender<Option<Notification>>);

    impl Clients for Listening {
        fn tell(&self, news: Notification) {
            self.0.send(Some(news)).unwrap();
        }

        fn close(self: Box<Self>) {
            self.0.send(None).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kairo_core::rpc::INVALID_PARAMS;
    use kairo_pipe::{CallError, Client};
    use kairo_rpc::{
        BUSY, BufferStatus, EngineInfo, HelloParams, NOT_FOUND, PROTOCOL, ShutdownParams,
        StatusParams,
    };

    use super::testing::{Asked, Listening, MadeUp, PRIVATE, clip, failed};
    use super::*;
    use crate::log::testing::Folder;

    const LIMIT: Duration = Duration::from_secs(10);
    /// A limit that is over at once.
    const SHORT: Duration = Duration::from_millis(100);

    struct Test {
        folder: Folder,
        recorder: Arc<MadeUp>,
        control: Arc<Control>,
        heard: Receiver<Option<Notification>>,
    }

    /// A control side with its news' thread. The recorder's saves never end by themselves.
    fn test(limits: Limits) -> Test {
        let folder = Folder::new();
        let (recorder, news) = MadeUp::new(None);
        let log = folder.log();
        let pipeline: Arc<MadeUp> = Arc::clone(&recorder);
        let control = Arc::new(Control::with_limits(pipeline, log, limits));
        let (tell, heard) = mpsc::channel();
        pass_on(&control, news, Box::new(Listening(tell)));
        Test {
            folder,
            recorder,
            control,
            heard,
        }
    }

    impl Test {
        /// Everything the clients hear until the pipe closes.
        fn heard(&self) -> Vec<Notification> {
            std::iter::from_fn(|| self.heard.recv_timeout(LIMIT).unwrap()).collect()
        }

        fn save(&self) -> String {
            let save = ClipSaveParams {
                length_s: Some(45),
                ..ClipSaveParams::default()
            };
            self.control.save(save).unwrap().job_id
        }

        fn wait_for_the_end(&self) {
            let began = Instant::now();
            while !self.control.has_ended() {
                assert!(began.elapsed() < LIMIT);
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn a_press_that_is_missing_or_still_to_come_is_now() {
        assert_eq!(press_time(None, 500), 500);
        assert_eq!(press_time(Some(499), 500), 499);
        assert_eq!(press_time(Some(501), 500), 500);
        assert_eq!(press_time(Some(i64::MAX), 500), 500);
        assert_eq!(press_time(Some(i64::MIN), 500), 0);
    }

    #[test]
    fn the_key_and_the_call_begin_the_same_kind_of_save() {
        let test = test(LIMITS);
        let binding = |id: &str| ClipSaveParams {
            binding_id: Some(id.to_owned()),
            qpc: Some(1),
            ..ClipSaveParams::default()
        };
        let before = now_hns();
        let first = test.save();
        let after = now_hns();
        let second = test.control.save(binding(SAVE_KEY.id)).unwrap().job_id;
        test.control.pressed(2);
        let asked = test.recorder.asked();
        let [
            Asked::Save(a, 45, now),
            Asked::Save(b, 30, 1),
            Asked::Save(c, 30, 2),
        ] = &asked[..]
        else {
            panic!("{asked:?}");
        };
        assert_eq!((a, b), (&first, &second));
        assert!(a != b && b != c && a != c);
        assert!((before..=after).contains(now));

        let code = |save| test.control.save(save).unwrap_err().code;
        assert_eq!(code(binding(PRIVATE)), NOT_FOUND);
        assert_eq!(code(ClipSaveParams::default()), INVALID_PARAMS);
        assert_eq!(test.recorder.asked().len(), 3);
        // This side knows about the saves, the lock and the screens, whatever the recorder says.
        test.control.changed(Change::Locked(true));
        let status = test.control.status();
        assert_eq!(status.saves_in_flight, 3);
        assert!(status.session_locked && status.display_on);
        assert_eq!(status.buffer.bytes, 3);
    }

    /// However the engine hears of a press, it is one save that ends at the press.
    #[test]
    fn a_press_that_windows_doesnt_tell_of_is_a_save_too() {
        let test = test(LIMITS);
        const SECOND: i64 = 10_000_000;
        let ms = |ms: i64| 10 * SECOND + ms * 10_000;
        let saves = || {
            let asked = test.recorder.asked().into_iter();
            let at = asked.map(|asked| match asked {
                Asked::Save(_, 30, at) => at,
                asked => panic!("{asked:?}"),
            });
            at.collect::<Vec<_>>()
        };
        // Windows tells of it, and the engine has seen it too.
        test.control.pressed(ms(0));
        test.control.seen(ms(7));
        assert_eq!(saves(), [ms(0)]);
        // Only the engine sees it: a new one, however soon.
        test.control.seen(ms(600));
        test.control.seen(ms(900));
        assert_eq!(saves(), [ms(0), ms(600), ms(900)]);
        // Windows tells of that one after all, and then of a new one.
        test.control.pressed(ms(1_050));
        assert_eq!(saves().len(), 3);
        test.control.pressed(ms(1_300));
        test.control.seen(ms(1_299));
        assert_eq!(saves()[3..], [ms(1_300)]);

        test.control.end(End::Asked);
        test.control.seen(ms(9_000));
        assert_eq!(test.recorder.asked().len(), 5, "four saves and the stop");
        let events = test.folder.events(&test.control.log);
        let seen = events.iter().filter_map(|event| match event {
            Event::KeySeen { told } => Some(*told),
            _ => None,
        });
        assert_eq!(seen.collect::<Vec<_>>(), [true, false, false, true, false]);
        let refused = Event::SaveRefused { by: By::Key };
        assert!(events.contains(&refused), "{events:?}");
    }

    /// As `kairo-cli` and the interface see the engine: over the real pipe.
    #[test]
    fn every_call_comes_over_the_pipe() {
        let folder = Folder::new();
        let (recorder, news) = MadeUp::new(Some(Duration::from_millis(100)));
        let pipeline: Arc<MadeUp> = Arc::clone(&recorder);
        let control = Control::new(pipeline, folder.log());
        let name = format!("kairo-engine-pipe-{}", std::process::id());
        let address = if cfg!(windows) {
            format!(r"\\.\pipe\{name}")
        } else {
            std::env::temp_dir().join(name).display().to_string()
        };
        let engine = EngineInfo {
            name: "kairo-engine".to_owned(),
            version: "0.1.0".to_owned(),
            pid: std::process::id(),
            started_at: "2026-12-26T00:00:00Z".to_owned(),
        };
        let server = Server::start(&address, engine, Arc::clone(&control) as _).unwrap();
        pass_on(&control, news, Box::new(server));
        let hello = HelloParams {
            protocol: PROTOCOL,
            client: None,
            topics: None,
        };
        let mut client = Client::connect(&address, &hello, LIMIT).unwrap();
        let save = |seconds| ClipSaveParams {
            length_s: Some(seconds),
            ..ClipSaveParams::default()
        };
        let saved = |job: JobRef| Ok(Some(Notification::ClipSaved(clip(&job.job_id))));

        let job = client.call(&save(45), LIMIT).unwrap();
        assert_eq!(client.news(LIMIT), saved(job));
        let refused = client.call(&save(0), LIMIT);
        assert!(matches!(refused, Err(CallError::Refused(error)) if error.code == INVALID_PARAMS));
        let status = client.call(&StatusParams {}, LIMIT).unwrap();
        assert_eq!(status, control.status());

        // The engine ends with a save to finish, and the client still hears of that.
        let last = client.call(&save(300), LIMIT).unwrap();
        client.call(&ShutdownParams::default(), LIMIT).unwrap();
        assert_eq!(client.news(LIMIT), saved(last));
        assert_eq!(client.news(LIMIT), Err(CallError::Closed));
        let asked = recorder.asked();
        let [Asked::Save(_, 45, _), Asked::Save(_, 300, _), Asked::Stop] = asked[..] else {
            panic!("{asked:?}");
        };
        let began = Instant::now();
        while !control.has_ended() {
            assert!(began.elapsed() < LIMIT);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(control.ending(), Some(End::Asked));
        let gone = Client::open(&address, LIMIT);
        assert!(matches!(gone, Err(CallError::NotRunning)));
    }

    /// Every order of lock, session, screens and sleep, five in a row, each said once or twice.
    #[test]
    fn the_recorder_hears_of_each_hold_once() {
        const KINDS: [fn(bool) -> Change; 4] = [
            Change::Locked,
            Change::Connected,
            Change::ScreensOn,
            Change::Asleep,
        ];
        let test = test(LIMITS);
        let holds = |why| {
            let asked = test.recorder.asked().into_iter();
            asked
                .filter_map(|asked| match asked {
                    Asked::Hold(what, on) if what == why => Some(on),
                    _ => None,
                })
                .collect::<Vec<bool>>()
        };
        let mut last = [false, true, true, false];
        for run in 0..8_usize.pow(5) {
            for step in 0..5 {
                let change = run / 8_usize.pow(step) % 8;
                let (kind, on) = (change / 2, change % 2 == 1);
                last[kind] = on;
                for _ in 0..=run % 2 {
                    test.control.changed(KINDS[kind](on));
                }
                let status = test.control.state().sight;
                assert_eq!(status.locked(), last[0] || !last[1]);
                assert_eq!(status.screens_off(), last[3] || !last[2]);
            }
        }
        for why in [Hold::Locked, Hold::DisplayOff] {
            // On, off, on, off: never the same twice.
            let holds = holds(why);
            assert!(holds.len() > 1_000);
            assert!(
                holds
                    .iter()
                    .zip([true, false].iter().cycle())
                    .all(|(a, b)| a == b)
            );
        }
    }

    #[test]
    fn each_save_ends_once_for_the_clients() {
        let test = test(LIMITS);
        let jobs = [test.save(), test.save(), test.save()];
        let news = &test.recorder.news;
        let buffer = BufferStatus {
            buffered_ms: 4,
            capacity_ms: 5,
            bytes: 6,
        };
        let disk_full = failed(&jobs[1], FailedReason::DiskFull);
        for news_item in [
            News::Buffer(buffer),
            News::Saved(clip(&jobs[0])),
            // A second end, and one of a save that never began.
            News::Failed(failed(&jobs[0], FailedReason::BadFile)),
            News::Saved(clip("another")),
            News::Failed(disk_full.clone()),
            // The third save has no end when the recorder stops.
            News::Stopped,
        ] {
            news.send(news_item).unwrap();
        }
        let heard = test.heard();
        assert_eq!(heard.len(), 4, "{heard:?}");
        assert_eq!(heard[0], Notification::BufferStatus(buffer));
        assert_eq!(heard[1], Notification::ClipSaved(clip(&jobs[0])));
        assert_eq!(heard[2], Notification::ClipFailed(disk_full));
        let Notification::ClipFailed(left) = &heard[3] else {
            panic!("{:?}", heard[3]);
        };
        assert_eq!(
            (&left.job_id, left.reason),
            (&jobs[2], FailedReason::Internal)
        );
        test.wait_for_the_end();
        assert_eq!(test.control.saving(), 0);
    }

    #[test]
    fn an_engine_that_ends_begins_no_save_and_ends_once() {
        let test = test(LIMITS);
        let job = test.save();
        test.control.shutdown();
        test.control.end(End::Windows);
        let late = ClipSaveParams {
            length_s: Some(5),
            ..ClipSaveParams::default()
        };
        assert_eq!(test.control.save(late).unwrap_err().code, BUSY);
        test.control.pressed(1);
        assert!(!test.control.has_ended());
        test.recorder.news.send(News::Saved(clip(&job))).unwrap();
        test.recorder.news.send(News::Stopped).unwrap();
        assert_eq!(test.heard(), [Notification::ClipSaved(clip(&job))]);
        test.wait_for_the_end();
        assert_eq!(test.control.ending(), Some(End::Asked));
        let asked = test.recorder.asked();
        assert!(matches!(asked[..], [Asked::Save(..), Asked::Stop]));
    }

    /// Looks at the clock `apart` after the last look: does the engine's end take too long? Nobody
    /// else may look meanwhile.
    fn look(control: &Control, apart: Duration) -> bool {
        if let Some(ending) = &mut control.state().ending {
            ending.looked -= apart;
        }
        control.is_late(Duration::ZERO)
    }

    /// How many such looks it is until then.
    fn looks(control: &Control, apart: Duration) -> usize {
        assert!(!look(control, Duration::ZERO));
        (1..1_000).find(|_| look(control, apart)).unwrap()
    }

    #[test]
    fn each_save_has_its_own_time_at_the_end() {
        const SECOND: Duration = Duration::from_secs(1);
        let folder = Folder::new();
        let begin = |saves: usize| {
            let (recorder, _) = MadeUp::new(None);
            let control = Control::with_limits(recorder, folder.log(), LIMITS);
            let save = |_| control.begin(300, None, By::Call).unwrap().job_id;
            let jobs: Vec<String> = (0..saves).map(save).collect();
            (control, jobs)
        };
        let (control, jobs) = begin(2);
        control.shutdown();
        for job in &jobs {
            assert_eq!(looks(&control, SECOND), 620);
            assert!(control.over(job).is_some());
        }
        // Then the recorder has its 15 s, also if the PC sleeps for a minute before each look.
        assert_eq!(looks(&control, 60 * SECOND), 15);

        // Windows' end leaves 15 s for everything from then on, whatever ends meanwhile.
        let (control, jobs) = begin(2);
        control.shutdown();
        assert_eq!(looks(&control, SECOND), 620);
        control.end(End::Windows);
        assert!((0..8).all(|_| !look(&control, SECOND)));
        control.over(&jobs[0]);
        control.end(End::Windows);
        assert_eq!(looks(&control, SECOND), 7);
        assert_eq!(control.ending(), Some(End::Asked));
    }

    /// Five minutes of footage can take a slow disk longer than the recorder may take to stop.
    #[test]
    fn a_save_is_waited_for_unless_windows_ends() {
        let limits = Limits {
            stop: SHORT,
            ..LIMITS
        };
        // The news' thread has looked at the clock by then.
        let long = || thread::sleep(LOOK + 2 * SHORT);
        let time_is_up = |test: &Test| {
            let events = test.folder.events(test.control.log());
            events.contains(&Event::TimeUp)
        };
        let asked = test(limits);
        let jobs = [asked.save(), asked.save()];
        asked.control.shutdown();
        for job in &jobs {
            long();
            assert!(!time_is_up(&asked));
            asked.recorder.news.send(News::Saved(clip(job))).unwrap();
        }
        // The recorder never says that it has stopped.
        let saved = jobs.map(|job| Notification::ClipSaved(clip(&job)));
        assert_eq!(asked.heard(), saved);
        asked.wait_for_the_end();
        assert!(time_is_up(&asked));

        for first in [End::Windows, End::Asked] {
            let test = test(limits);
            let job = test.save();
            test.control.end(first);
            if first == End::Asked {
                long();
                assert!(!time_is_up(&test));
                test.control.end(End::Windows);
            }
            let heard = test.heard();
            assert!(matches!(&heard[..], [Notification::ClipFailed(left)] if left.job_id == job));
            test.wait_for_the_end();
            assert!(time_is_up(&test));
            assert_eq!(test.control.ending(), Some(first));
        }
    }

    /// The recorder promises an end for each save. With a bug in it, the engine still ends.
    #[test]
    fn a_save_without_an_end_is_given_up() {
        let test = test(Limits {
            save: SHORT,
            ..LIMITS
        });
        let job = test.save();
        test.control.end(End::Pipe);
        let heard = test.heard();
        assert!(matches!(&heard[..], [Notification::ClipFailed(left)] if left.job_id == job));
        test.wait_for_the_end();
        let events = test.folder.events(test.control.log());
        assert!(events.contains(&Event::TimeUp), "{events:?}");
        assert_eq!(End::Pipe.code(), exit::FAILED);
    }

    #[test]
    fn a_pipe_that_doesnt_close_is_given_up() {
        struct Hangs;
        impl Clients for Hangs {
            fn tell(&self, _: Notification) {}
            fn close(self: Box<Self>) {
                thread::sleep(LIMIT);
            }
        }
        let folder = Folder::new();
        let (recorder, news) = MadeUp::new(Some(Duration::ZERO));
        let log = folder.log();
        let limits = Limits {
            stop: Duration::ZERO,
            ..LIMITS
        };
        let control = Arc::new(Control::with_limits(recorder, log, limits));
        pass_on(&control, news, Box::new(Hangs));
        let began = Instant::now();
        control.shutdown();
        while !control.has_ended() {
            assert!(began.elapsed() < LIMIT - CLOSE_LIMIT);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(began.elapsed() >= CLOSE_LIMIT);
    }

    #[test]
    fn the_engine_ends_with_the_recorder_and_the_news() {
        let stops = test(LIMITS);
        stops.recorder.news.send(News::Stopped).unwrap();
        stops.wait_for_the_end();
        assert_eq!(stops.control.ending(), Some(End::Recorder));
        assert_eq!(End::Recorder.code(), exit::FAILED);

        // The clients are gone, so telling them panics, and the news' thread with it.
        let mut panics = test(LIMITS);
        panics.heard = mpsc::channel().1;
        let job = panics.save();
        panics.recorder.news.send(News::Saved(clip(&job))).unwrap();
        panics.wait_for_the_end();
        assert_eq!(panics.control.ending(), Some(End::Recorder));
    }

    #[test]
    fn no_text_from_outside_gets_into_the_log() {
        let test = test(LIMITS);
        let news = &test.recorder.news;
        let unknown = ClipSaveParams {
            binding_id: Some(PRIVATE.to_owned()),
            ..ClipSaveParams::default()
        };
        assert!(test.control.save(unknown).is_err());
        let (saved, not_saved) = (test.save(), test.save());
        let status = test.recorder.status();
        news.send(News::Status(status.clone())).unwrap();
        news.send(News::Status(status)).unwrap();
        news.send(News::Saved(clip(&saved))).unwrap();
        news.send(News::Failed(failed(&not_saved, FailedReason::BadFile)))
            .unwrap();
        news.send(News::Stopped).unwrap();
        test.wait_for_the_end();
        let names: Vec<String> = test
            .folder
            .events(test.control.log())
            .iter()
            .map(|event| format!("{event:?}").split(' ').next().unwrap().to_owned())
            .collect();
        assert_eq!(
            names.join(" "),
            "SaveBegan SaveBegan Recorder Saved Failed Ending Ended"
        );
        let text = test.folder.text();
        for private in ["Users", "somebody", "diary", "Notepad", &saved, &not_saved] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    }
}
