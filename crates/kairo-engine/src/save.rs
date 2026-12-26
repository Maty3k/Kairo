// SPDX-License-Identifier: GPL-3.0-or-later
//! From a press to a checked file (docs/milestones/M3.md, PR 10; cookbook §5.3).
//!
//! A [`Saver`] has two threads:
//!
//! - `presses` plans a clip as soon as its key is pressed, which keeps its footage in the buffer.
//!   It waits until the buffer has all of it, and takes it out. Several clips can wait at once.
//! - `saver` writes the files, one after the other, below normal priority. It never takes the
//!   buffer's lock: with a game that needs the whole processor it could keep that for long.
//!
//! So of two saves at once the second one has its footage before the first one's file is done.
//!
//! **One end for each save.** A `Ticket` goes with a save wherever it goes, and tells its end
//! once. If it is dropped before, in a panic for example, it tells that the save failed.
//!
//! **The file** is written under a temporary name in the clips' folder, flushed to the disk and
//! checked (`check`). Only then does it get its name. If the check fails, the clip is written once
//! more, since its packets are still there. FFmpeg says nothing when it can't read the file while it
//! moves the index to the front (#72), so a file can be bad without an error.
//!
//! If the second file is bad too, the save has failed, but that file stays, with `(damaged)` in its
//! name. The check may be wrong about it, for example about the pictures of a new graphics driver,
//! and nobody can press the key for that moment again.
//!
//! **Nothing whole is deleted.** Once a file is written, it only goes if it was read and is bad. A
//! virus scanner or a sync program can keep it from being opened or renamed. If that lasts longer
//! than `PATIENCE`, the save has failed, but the file stays. So does one whose engine crashed before
//! it had its name. The next engine finds it: it checks what was left behind and gives each whole
//! clip its name, one after the other while no new clip waits.
//!
//! **A disk that hangs** can't be told to stop. If one file takes longer than `HANGS`, all saves
//! are told that they failed, and so are new ones, until the disk answers again. This also limits
//! the memory: a clip that waits for the disk keeps its packets.
//!
//! **Sleep.** The PC's clocks go on while it sleeps, and nothing else does. So no wait here ends
//! because of that: between two looks at the clock, a second counts at most.

#![cfg_attr(not(windows), allow(dead_code))]

use std::fs::{self, File};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kairo_core::cut::CutError;
use kairo_core::timeline::HNS_PER_SECOND;
use kairo_rpc::{ClipFailed, ClipSaved, FailedReason};

use crate::pipeline::News;
use crate::store::{Buffer, Clip, Planned};
use file::{Failure, Leftover, Temp, Unfinished};

mod check;
mod file;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod real;
#[cfg(test)]
mod real_tests;
#[cfg(test)]
mod tests;

/// How often a clip that waits for its last packets is looked at. They come 250 to 270 ms after the
/// press: the mixer runs 200 ms behind, and the sound's encoder holds back 43 to 64 ms.
const STEP: Duration = Duration::from_millis(10);
/// How often the disk is looked at while a file is written.
const WATCH: Duration = Duration::from_secs(1);
/// Nothing to look at.
const IDLE: Duration = Duration::from_secs(3_600);
/// The longest one file may take. Five minutes at the byte limit are 1.6 GB, which are written
/// twice (the index moves to the front). A disk with 20 MB/s needs less than three minutes.
const HANGS: Duration = Duration::from_secs(300);
/// How long another program may keep a new file from being opened or renamed.
const PATIENCE: Duration = Duration::from_secs(10);

/// Saves clips out of a [`Buffer`].
///
/// ```no_run
/// # #[cfg(windows)]
/// # fn example(video: &kairo_encode::settings::VideoSettings, folder: std::path::PathBuf) -> Result<(), String> {
/// use std::sync::Arc;
/// use kairo_engine::{save::Saver, store::Replay};
/// use kairo_window::platform::now_hns;
///
/// let replay = Arc::new(Replay::new(now_hns(), video, 300)?);
/// // `Arc::clone(&replay)` is the `Store` of the video loop and the sound loop.
/// let saver = Saver::start(Arc::clone(&replay), folder, "Kairo", |news| {
///     // News::Saved or News::Failed, once for each save. It must not wait.
/// })?;
/// saver.save("job-1".to_owned(), 30, now_hns());
/// // At the end: the video loop, the sound loop, and then
/// saver.stop();
/// # Ok(())
/// # }
/// ```
pub struct Saver {
    /// Gone once it stops.
    presses: Option<Sender<Press>>,
    shared: Arc<Shared>,
    tell: Arc<Tell>,
    /// Says that both threads have ended. In a lock, or threads couldn't share the saver.
    ended: Mutex<Receiver<()>>,
    threads: Vec<JoinHandle<()>>,
}

type Tell = dyn Fn(News) + Send + Sync;

/// What a save does with its file. Tests bring their own.
pub(crate) trait Steps<P, Q>: Send + 'static {
    /// Comes first, on the thread that does the rest.
    fn begin(&self) {}

    /// Writes the clip to `file`, replacing what is there. The error has FFmpeg's words.
    fn write(&self, file: &Path, clip: &Clip<P, Q>) -> Result<(), String>;

    /// Is `file` a whole clip? `pictures` is how many it should have, if that is known.
    fn check(&self, file: &mut File, pictures: Option<usize>) -> Result<(), Unfinished> {
        check::check(file, pictures)
    }

    /// Gives `from` the name `to`, replacing what is there.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }
}

/// What [`Saver::with`] needs besides the buffer.
pub(crate) struct Setup<S, C, T> {
    pub(crate) folder: PathBuf,
    pub(crate) name: String,
    pub(crate) steps: S,
    /// Now, as QPC time in 100 ns.
    pub(crate) clock: C,
    /// Now, as a file's name begins: `2026-12-26_19-31-07`.
    pub(crate) stamp: T,
    /// [`HANGS`].
    pub(crate) hangs: Duration,
    /// [`PATIENCE`].
    pub(crate) patience: Duration,
}

#[cfg(windows)]
impl Saver {
    /// Starts its threads. The clips go to `folder`, which is made if it isn't there, and `name` is
    /// part of their files' names: never a window's title. `tell` gets [`News::Saved`] or
    /// [`News::Failed`] once for each save, from any thread, and must not wait. It isn't told of the
    /// whole clips that an earlier engine left in `folder` and that get their names now.
    pub fn start(
        replay: Arc<crate::store::Replay>,
        folder: PathBuf,
        name: &str,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Result<Saver, String> {
        Saver::start_with(kairo_window::platform::now_hns, replay, folder, name, tell)
    }

    /// [`Saver::start`] with another clock (QPC in 100 ns), for tests that move the time of the
    /// whole recorder at once.
    pub fn start_with(
        now_hns: fn() -> i64,
        replay: Arc<crate::store::Replay>,
        folder: PathBuf,
        name: &str,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Result<Saver, String> {
        let setup = Setup {
            folder,
            name: name.to_owned(),
            steps: real::Real::new()?,
            clock: now_hns,
            stamp: platform::stamp,
            hangs: HANGS,
            patience: PATIENCE,
        };
        Saver::with(replay, setup, tell)
    }
}

impl Saver {
    pub(crate) fn with<P, Q>(
        buffer: Arc<Buffer<P, Q>>,
        setup: Setup<
            impl Steps<P, Q>,
            impl Fn() -> i64 + Send + 'static,
            impl Fn() -> String + Send + 'static,
        >,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Result<Saver, String>
    where
        P: Clone + Send + 'static,
        Q: Clone + Send + 'static,
    {
        let shared = Arc::new(Shared {
            running: Mutex::new(Vec::new()),
            writing: Mutex::new(None),
            hangs: setup.hangs,
        });
        let (press, presses) = mpsc::channel();
        let (give, given) = mpsc::channel();
        let (alive, ended) = mpsc::channel();
        let files = Files {
            steps: setup.steps,
            folder: setup.folder,
            name: setup.name,
            patience: setup.patience,
        };
        let writer = {
            let (shared, alive) = (Arc::clone(&shared), alive.clone());
            spawn("saver", move || {
                files.run(&given, &shared);
                drop(alive);
            })?
        };
        let planner = {
            let desk = Desk {
                buffer,
                clock: setup.clock,
                stamp: setup.stamp,
                give,
                shared: Arc::clone(&shared),
            };
            spawn("presses", move || {
                desk.run(&presses);
                drop(alive);
            })?
        };
        Ok(Saver {
            presses: Some(press),
            shared,
            tell: Arc::new(tell),
            ended: Mutex::new(ended),
            threads: vec![writer, planner],
        })
    }

    /// Saves the last `seconds` before `pressed_hns` (QPC in 100 ns), and tells how that ended under
    /// this `job_id`. It never waits, so the hotkey's thread can call it.
    pub fn save(&self, job_id: String, seconds: u32, pressed_hns: i64) {
        let running = Arc::new(Running {
            job_id,
            told: AtomicBool::new(false),
            tell: Arc::clone(&self.tell),
        });
        self.shared.add(Arc::clone(&running));
        let press = Press {
            ticket: Ticket(running),
            seconds,
            pressed_hns,
        };
        // Without its thread a press comes back, and its ticket tells.
        if let Some(presses) = &self.presses {
            let _ = presses.send(press);
        }
    }

    /// How many saves haven't ended yet.
    pub fn in_flight(&self) -> u32 {
        self.shared.in_flight()
    }

    /// Finishes the saves that have begun, and ends the threads. The loops have to stop first: a
    /// clip that still waits for its last packets is taken as it is. This waits as long as the
    /// files get done, also for another program that holds one of them. A disk that hangs is given
    /// up, and its thread is left behind.
    pub fn stop(self) {}
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.presses = None;
        let ended = lock(&self.ended);
        while let Err(RecvTimeoutError::Timeout) = ended.recv_timeout(WATCH) {
            if self.shared.hanging() {
                return;
            }
        }
        drop(ended);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, String> {
    let thread = thread::Builder::new().name(name.to_owned()).spawn(work);
    thread.map_err(|_| "couldn't start the saver's threads".to_owned())
}

/// Runs `work`. A panic in it drops what it was given, and nothing else.
fn guarded<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work)).ok()
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the threads and the [`Saver`] share.
struct Shared {
    /// The saves without an end. The thread below normal priority never locks it, since the
    /// hotkey's thread does.
    running: Mutex<Vec<Arc<Running>>>,
    /// What the disk is busy with.
    writing: Mutex<Option<Busy>>,
    hangs: Duration,
}

/// One file on the disk, or the list of them.
struct Busy {
    /// When it was last looked at.
    looked: Instant,
    /// How long it had taken by then.
    took: Duration,
}

impl Shared {
    fn add(&self, save: Arc<Running>) {
        let mut running = lock(&self.running);
        running.retain(|save| !save.told());
        running.push(save);
    }

    fn in_flight(&self) -> u32 {
        let running = lock(&self.running);
        let count = running.iter().filter(|save| !save.told()).count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Runs `work` with the disk, and lets [`Shared::hanging`] see how long that takes.
    fn timed<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        *lock(&self.writing) = Some(Busy {
            looked: Instant::now(),
            took: Duration::ZERO,
        });
        let done = guarded(work);
        *lock(&self.writing) = None;
        done
    }

    /// True while the disk hangs. No save can go on then, so all of them are told that they failed.
    fn hanging(&self) -> bool {
        let hangs = lock(&self.writing).as_mut().is_some_and(|busy| {
            // Whoever waits looks every second. If it was longer, the PC slept, or nobody waited.
            busy.took += busy.looked.elapsed().min(WATCH);
            busy.looked = Instant::now();
            busy.took > self.hangs
        });
        if hangs {
            let running = std::mem::take(&mut *lock(&self.running));
            for save in running {
                save.end(Err(Failure::cannot_write("the disk doesn't answer")));
            }
        }
        hangs
    }
}

/// A save that has begun.
struct Running {
    job_id: String,
    told: AtomicBool,
    tell: Arc<Tell>,
}

impl Running {
    fn told(&self) -> bool {
        self.told.load(Ordering::Acquire)
    }

    /// Tells the save's end, unless that has been done.
    fn end(&self, end: Result<ClipSaved, Failure>) {
        if self.told.swap(true, Ordering::AcqRel) {
            return;
        }
        (self.tell)(match end {
            Ok(saved) => News::Saved(saved),
            Err(Failure { reason, message }) => News::Failed(ClipFailed {
                job_id: self.job_id.clone(),
                reason,
                message,
            }),
        });
    }
}

/// Goes with a save, and tells its end at the latest when it is dropped.
struct Ticket(Arc<Running>);

impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.end(Err(Failure {
            reason: FailedReason::Internal,
            message: "Kairo couldn't finish the save".to_owned(),
        }));
    }
}

/// A clip that was asked for.
struct Press {
    ticket: Ticket,
    seconds: u32,
    pressed_hns: i64,
}

/// A clip whose footage is safe, and may lack its last packets.
struct Waiting<P, Q> {
    ticket: Ticket,
    stamp: String,
    plan: Planned<P, Q>,
    /// The clock at the last look, and what it would say if the PC hadn't slept since the plan.
    looked_hns: i64,
    awake_hns: i64,
}

/// A clip on its way to its file.
struct Job<P, Q> {
    ticket: Ticket,
    stamp: String,
    clip: Clip<P, Q>,
}

/// The thread `presses`.
struct Desk<P, Q, C, T> {
    buffer: Arc<Buffer<P, Q>>,
    clock: C,
    stamp: T,
    give: Sender<Job<P, Q>>,
    shared: Arc<Shared>,
}

impl<P: Clone, Q: Clone, C: Fn() -> i64, T: Fn() -> String> Desk<P, Q, C, T> {
    /// Goes on until nobody can press any more and every clip has been given to the other thread.
    fn run(&self, presses: &Receiver<Press>) {
        let mut waiting: Vec<Waiting<P, Q>> = Vec::new();
        let mut open = true;
        while open || !waiting.is_empty() {
            let pause = match self.shared.in_flight() {
                _ if !waiting.is_empty() => STEP,
                0 => IDLE,
                _ => WATCH,
            };
            let press = presses.recv_timeout(pause);
            open = !matches!(press, Err(RecvTimeoutError::Disconnected));
            let hanging = self.shared.hanging();
            if let Ok(press) = press
                && !hanging
            {
                waiting.extend(guarded(|| self.plan(press)).flatten());
            }
            // Each one leaves the list first, so that a panic can't come twice.
            for clip in std::mem::take(&mut waiting) {
                waiting.extend(guarded(|| self.take(clip, !open)).flatten());
            }
        }
    }

    fn plan(&self, press: Press) -> Option<Waiting<P, Q>> {
        let now = (self.clock)();
        match self.buffer.plan(press.seconds, press.pressed_hns.min(now)) {
            Ok(plan) => Some(Waiting {
                ticket: press.ticket,
                stamp: (self.stamp)(),
                plan,
                looked_hns: now,
                awake_hns: now,
            }),
            Err(e) => {
                let nothing = matches!(e, CutError::Empty | CutError::BeforeBuffer(_));
                press.ticket.0.end(Err(if nothing {
                    Failure {
                        reason: FailedReason::NoFootage,
                        message: "nothing had been recorded yet".to_owned(),
                    }
                } else {
                    Failure::internal(&e.to_string())
                }));
                None
            }
        }
    }

    /// Takes the clip out of the buffer once all of it is there, or `at_once` as it is.
    fn take(&self, mut clip: Waiting<P, Q>, at_once: bool) -> Option<Waiting<P, Q>> {
        // The disk hangs, and that was told.
        if clip.ticket.0.told() {
            return None;
        }
        let now = (self.clock)();
        clip.awake_hns += (now - clip.looked_hns).clamp(0, HNS_PER_SECOND);
        clip.looked_hns = now;
        if !at_once && !clip.plan.ready(clip.awake_hns) {
            return Some(clip);
        }
        let Waiting {
            ticket,
            stamp,
            plan,
            ..
        } = clip;
        match plan.take() {
            // If the other thread is gone, the ticket tells.
            Ok(clip) => {
                let _ = self.give.send(Job {
                    ticket,
                    stamp,
                    clip,
                });
            }
            Err(e) => ticket.0.end(Err(Failure::internal(&e))),
        }
        None
    }
}

/// The thread `saver`.
struct Files<S> {
    steps: S,
    folder: PathBuf,
    name: String,
    patience: Duration,
}

impl<S> Files<S> {
    /// Goes on until the other thread has ended and every clip has its file. While no clip waits it
    /// looks at what earlier engines left behind, one file at a time, so a clip waits for one of
    /// those at most. The next engine does the rest.
    fn run<P, Q>(&self, given: &Receiver<Job<P, Q>>, shared: &Shared)
    where
        S: Steps<P, Q>,
    {
        self.steps.begin();
        let left = shared.timed(|| file::leftovers(&self.folder));
        let mut left = left.into_iter().flatten();
        loop {
            let job = match given.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    if let Some(file) = left.next() {
                        shared.timed(|| self.rescue(&file));
                        continue;
                    }
                    match given.recv() {
                        Ok(job) => job,
                        Err(_) => return,
                    }
                }
            };
            // If the disk hung before this one's turn, that was told.
            if !job.ticket.0.told() {
                shared.timed(|| self.save(job));
            }
        }
    }

    /// Gives a file that was left behind its name, if it is a whole clip. If Windows doesn't let it
    /// now, the next engine tries again.
    fn rescue<P, Q>(&self, left: &Leftover)
    where
        S: Steps<P, Q>,
    {
        let end = self.finish(&left.path, &left.name, None, Duration::ZERO);
        if let Err(Unfinished::Bad(_)) = end {
            let _ = fs::remove_file(&left.path);
        }
    }

    fn save<P, Q>(&self, job: Job<P, Q>)
    where
        S: Steps<P, Q>,
    {
        let Job {
            ticket,
            stamp,
            clip,
        } = job;
        let named = self.file(&stamp, &clip);
        ticket.0.end(named.map(|file_name| ClipSaved {
            job_id: ticket.0.job_id.clone(),
            clip_id: file::new_id(),
            file_name,
            duration_ms: clip.duration_ms,
            shortened: clip.shortened,
            missing_sound: clip.missing_sound.clone(),
        }));
    }

    /// Writes the clip's file, and gives its name.
    fn file<P, Q>(&self, stamp: &str, clip: &Clip<P, Q>) -> Result<String, Failure>
    where
        S: Steps<P, Q>,
    {
        let folder = |e| Failure::io("the folder for the clips can't be used", &e);
        fs::create_dir_all(&self.folder).map_err(folder)?;
        let name = file::clip_name(stamp, &self.name);
        let pictures = Some(clip.packets.video.len());
        let mut again = true;
        loop {
            let temp = Temp::new(&self.folder, &name);
            let written = self.steps.write(temp.path(), clip);
            written.map_err(|e| Failure::ffmpeg(&e))?;
            let file = temp.written();
            match self.finish(&file, &name, pictures, self.patience) {
                Ok(name) => return Ok(name),
                Err(Unfinished::Held(why)) => return Err(Failure::held(&why)),
                Err(Unfinished::Bad(_)) if again => {
                    let _ = fs::remove_file(&file);
                    again = false;
                }
                Err(Unfinished::Bad(why)) => {
                    let damaged = format!("{name} (damaged)");
                    let kept = self.give_name(&file, &damaged, self.patience).is_ok();
                    return Err(Failure::bad_twice(&why, kept));
                }
            }
        }
    }

    /// Flushes a written file to the disk, checks it, and gives it its name.
    fn finish<P, Q>(
        &self,
        file: &Path,
        name: &str,
        pictures: Option<usize>,
        patience: Duration,
    ) -> Result<String, Unfinished>
    where
        S: Steps<P, Q>,
    {
        let open = || File::options().read(true).write(true).open(file);
        let mut opened = file::patiently(patience, open)?;
        opened.sync_all()?;
        let checked = self.steps.check(&mut opened, pictures);
        drop(opened);
        checked?;
        Ok(self.give_name(file, name, patience)?)
    }

    fn give_name<P, Q>(&self, file: &Path, name: &str, patience: Duration) -> io::Result<String>
    where
        S: Steps<P, Q>,
    {
        let rename = |from: &Path, to: &Path| self.steps.rename(from, to);
        file::give_name(&self.folder, file, name, patience, rename)
    }
}
