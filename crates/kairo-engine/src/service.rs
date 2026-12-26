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
use kairo_pipe::Service;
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

/// How long the recorder may take to finish its saves and stop. With [`CLOSE_LIMIT`] it stays below
/// the 30 s that Windows gives an engine which is saving a clip (`shell`).
const STOP_LIMIT: Duration = Duration::from_secs(15);
/// How long the pipe may take after that to send what it still has, and close.
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
/// How often the news' thread looks at the clock.
const LOOK: Duration = Duration::from_millis(500);

/// Who hears what the engine tells: `kairo_pipe::Server`. The tests have their own.
pub trait Clients: Send {
    /// Tells every client that wants to know. It never waits.
    fn tell(&self, news: Notification);

    /// Sends what is still queued, and closes the pipe.
    fn close(self: Box<Self>);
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
    stop_limit: Duration,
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
    sight: Sight,
    recorder: Option<EngineState>,
    /// Why the engine ends, and since when.
    ending: Option<(End, Instant)>,
    /// The clients have heard everything, and the pipe is closed.
    ended: bool,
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
        Arc::new(Control::with_limit(pipeline, log, STOP_LIMIT))
    }

    fn with_limit(pipeline: Arc<dyn Pipeline>, log: Log, stop_limit: Duration) -> Control {
        Control {
            pipeline,
            log,
            run: time::unix_millis_now(),
            stop_limit,
            state: Mutex::default(),
            wake: OnceLock::new(),
        }
    }

    /// Begins to end the engine. Only the first call does anything. It waits for nothing: `shell`
    /// says what follows.
    pub fn end(&self, why: End) {
        let saving = {
            let mut state = self.state();
            if state.ending.is_some() {
                return;
            }
            state.ending = Some((why, Instant::now()));
            count(&state.saves)
        };
        self.log.write(Event::Ending { why, saving });
        self.pipeline.stop();
        self.wake();
    }

    /// The key was pressed at this moment, QPC time in 100 ns.
    pub(crate) fn pressed(&self, at_hns: i64) {
        // An engine that ends refuses it. Nobody waits for the answer, and the log has it.
        let _ = self.begin(SAVE_KEY.seconds, Some(at_hns), By::Key);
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
        self.state().ending.map(|(why, _)| why)
    }

    /// Whether the clients have heard everything and the pipe is closed, or nobody waits for that
    /// any longer.
    pub(crate) fn has_ended(&self) -> bool {
        let ended = self.state().ended;
        ended || self.ending_for() > self.stop_limit + CLOSE_LIMIT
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
            if self.ending_for() > self.stop_limit {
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

    /// For how long the engine has been ending.
    fn ending_for(&self) -> Duration {
        let ending = self.state().ending;
        ending.map_or(Duration::ZERO, |(_, since)| since.elapsed())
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

/// Now, in the clock of [`Pipeline::save`]. Only Windows has QPC; elsewhere it is a clock for the
/// tests.
fn now_hns() -> i64 {
    #[cfg(windows)]
    let now = kairo_window::platform::now_hns();
    #[cfg(not(windows))]
    let now = {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = START.get_or_init(Instant::now);
        i64::try_from(start.elapsed().as_nanos() / 100).unwrap_or(i64::MAX)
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
    use kairo_rpc::{BUSY, BufferStatus, NOT_FOUND};

    use super::testing::{Asked, Listening, MadeUp, PRIVATE, clip, failed};
    use super::*;
    use crate::log::testing::Folder;

    const LIMIT: Duration = Duration::from_secs(10);

    struct Test {
        folder: Folder,
        recorder: Arc<MadeUp>,
        control: Arc<Control>,
        heard: Receiver<Option<Notification>>,
    }

    /// A control side with its news' thread. The recorder's saves never end by themselves.
    fn test(stop_limit: Duration) -> Test {
        let folder = Folder::new();
        let (recorder, news) = MadeUp::new(None);
        let log = folder.log();
        let pipeline: Arc<MadeUp> = Arc::clone(&recorder);
        let control = Arc::new(Control::with_limit(pipeline, log, stop_limit));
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
        let test = test(STOP_LIMIT);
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

    /// Every order of lock, session, screens and sleep, five in a row, each said once or twice.
    #[test]
    fn the_recorder_hears_of_each_hold_once() {
        const KINDS: [fn(bool) -> Change; 4] = [
            Change::Locked,
            Change::Connected,
            Change::ScreensOn,
            Change::Asleep,
        ];
        let test = test(STOP_LIMIT);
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
        let test = test(STOP_LIMIT);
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
        let test = test(STOP_LIMIT);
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

    #[test]
    fn a_recorder_that_never_stops_is_given_up() {
        let test = test(Duration::from_millis(100));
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
        let control = Arc::new(Control::with_limit(recorder, log, Duration::ZERO));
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
        let stops = test(STOP_LIMIT);
        stops.recorder.news.send(News::Stopped).unwrap();
        stops.wait_for_the_end();
        assert_eq!(stops.control.ending(), Some(End::Recorder));
        assert_eq!(End::Recorder.code(), exit::FAILED);

        // The clients are gone, so telling them panics, and the news' thread with it.
        let mut panics = test(STOP_LIMIT);
        panics.heard = mpsc::channel().1;
        let job = panics.save();
        panics.recorder.news.send(News::Saved(clip(&job))).unwrap();
        panics.wait_for_the_end();
        assert_eq!(panics.control.ending(), Some(End::Recorder));
    }

    #[test]
    fn no_text_from_outside_gets_into_the_log() {
        let test = test(STOP_LIMIT);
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
