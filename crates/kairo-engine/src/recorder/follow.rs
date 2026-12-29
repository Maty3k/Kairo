// SPDX-License-Identifier: GPL-3.0-or-later
//! What `kairo-engine.exe` runs: it finds what to record, has a recorder for it, and starts another
//! one when there is something else.
//!
//! **A match that is over can still be saved.** When its window has closed, the last recorder
//! keeps its buffer for a minute. So there can be two that save. While both are there, both have
//! their memory.
//!
//! **A window that is only there for a moment doesn't take the match's place,** for example when a
//! game opens its window anew. In the first ten seconds of a recording, a press goes to the recorder
//! that has more of the seconds asked for. After them it always goes to what is recorded now, so
//! that the moment of the press is in the clip. And a recording that ends before its ten seconds
//! doesn't push out a longer one.
//!
//! **One encoder at a time.** AMD's has hung when one session came right after another
//! (docs/PLAN.md §2.2, "Probe"). So the last recording ends first, whether it is kept or not, and
//! the next one begins a second after that. Only one that doesn't end isn't waited for.
//!
//! **The microphone is only open while something is recorded,** and so is the game's sound. A hold
//! that lasts closes both: Windows shows that a microphone is in use, and an open one can keep the
//! PC from going to sleep.
//!
//! **During a hold nothing is chosen.** The lock screen fills the screen too.
//!
//! **What failed too often isn't tried again** until its window has gone or another one fills the
//! screen. When there is a new try before that is in [`super::rules`].
//!
//! [`Outside`] is everything here that Windows does, so that the rest is tested on every system.

#![cfg_attr(not(windows), allow(dead_code))]

use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kairo_core::timeline::HNS_PER_SECOND;
use kairo_rpc::{BufferStatus, ClipFailed, EngineState, EngineStatus, FailedReason};

use super::rules::{Held, Meter, Over, pause_hns};
use super::{LastWord, Tell, end, say};
use crate::cli::exit;
use crate::pipeline::{Hold, News, Pipeline};

/// How often it looks for something else to record.
const LOOK: Duration = Duration::from_millis(500);
/// How long the last recording can be saved after its end (docs/PLAN.md §2.2 [proposed]).
const KEEPS_HNS: i64 = 60 * HNS_PER_SECOND;
/// A recording that has had pictures for so long takes the kept one's place, and each press goes to
/// it [proposed].
const ENOUGH_HNS: i64 = 10 * HNS_PER_SECOND;
/// How long after the last recording's end the next one begins.
const BETWEEN_HNS: i64 = HNS_PER_SECOND;
/// The longest wait for that end: `Video` and `Sound` take two seconds each at most.
const ENDS_HNS: i64 = 6 * HNS_PER_SECOND;
/// A hold that lasts longer closes the sources of sound [proposed].
const SOUND_STAYS_HNS: i64 = 10 * HNS_PER_SECOND;
/// How long dropping the follower waits for its thread. After `News::Stopped` that takes no time.
const LEAVES: Duration = Duration::from_secs(2);

/// The recorder of one window or monitor.
pub(crate) trait Recording: Pipeline {
    /// When its first picture was in the buffer: QPC time in 100 ns.
    fn began_hns(&self) -> Option<i64>;

    /// Why it records nothing more, for good.
    fn over(&self) -> Option<Over>;

    /// When everything that made its pictures and its sound had ended for good.
    fn ended_hns(&self) -> Option<i64>;

    /// Records nothing more, as if its window had closed. Saves still work.
    fn close(&self);
}

/// The sound sources of a recording. They begin open, and are closed when this is dropped.
pub(crate) trait Sounds: Send {
    /// Opens them again.
    fn open(&mut self);

    /// Closes them. That can take a second.
    fn close(&mut self);
}

/// What there is of a recording once it has started.
pub(crate) struct Started {
    pub recording: Arc<dyn Recording>,
    pub sounds: Box<dyn Sounds>,
}

/// Why a recording couldn't start. The words name no window, no path and no program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The window or the monitor isn't there.
    Gone(String),
    /// The graphics card or the encoder can't be used.
    Device(String),
    /// Something else.
    Other(String),
}

impl Refused {
    /// The program's exit code for it.
    pub fn code(&self) -> u8 {
        match self {
            Refused::Gone(_) => exit::TARGET,
            Refused::Device(_) => exit::DEVICE,
            Refused::Other(_) => exit::FAILED,
        }
    }

    pub fn why(&self) -> &str {
        match self {
            Refused::Gone(why) | Refused::Device(why) | Refused::Other(why) => why,
        }
    }
}

/// What finds the windows and monitors, and starts to record them.
pub(crate) trait Outside: Send + 'static {
    /// A window or a monitor.
    type Target: Send;

    /// Looks for something else to record than the last one it gave. `busy` says that this one
    /// isn't [`Outside::over`] yet.
    fn look(&mut self, now_hns: i64, busy: bool) -> Option<Self::Target>;

    /// Nothing is looked for just now, because of a hold.
    fn rest(&mut self);

    /// What it gave last is over. It may still be there, and then it can be given again.
    fn over(&mut self);

    /// Whether `target` is still there.
    fn is_there(&mut self, target: &Self::Target) -> bool;

    /// Starts to record `target`. The recorder's news go to `tell`.
    fn start(&mut self, target: &Self::Target, tell: Tell) -> Result<Started, Refused>;
}

/// The recorder that `kairo-engine.exe` runs. Dropping it stops it. Everything has ended once it
/// tells [`News::Stopped`]: without that, dropping it waits for two seconds and then leaves the rest
/// behind, so that the program can end.
pub struct Follower {
    shared: Arc<Shared>,
    /// The exit code, if the program is to end with another one than usual. 0 means no.
    code: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

/// What the calls on other threads need.
struct Shared {
    tell: Tell,
    orders: Sender<Order>,
    now_hns: fn() -> i64,
    /// The longest clip.
    keep_ms: u32,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    held: Held,
    /// Since when it is on hold.
    held_hns: Option<i64>,
    /// The recorder of what is recorded now.
    now: Option<Numbered>,
    /// One whose window has closed.
    kept: Option<Numbered>,
    /// There is something to record, and it doesn't work.
    failed: bool,
    stopping: bool,
}

/// A recorder, and its number.
#[derive(Clone)]
struct Numbered {
    number: u32,
    recorder: Arc<dyn Recording>,
    /// Since when nothing more is recorded.
    over_hns: Option<i64>,
}

impl Numbered {
    /// How much of the time from `since_hns` to `until_hns` it has recorded. That counts from its
    /// first picture, and not by its buffer, which begins anew after a hold or a new try: a long
    /// match isn't a short one because of that.
    fn has(&self, since_hns: i64, until_hns: i64) -> i64 {
        let Some(began_hns) = self.recorder.began_hns() else {
            return 0;
        };
        let over_hns = self.over_hns.unwrap_or(until_hns);
        (until_hns.min(over_hns) - since_hns.max(began_hns)).max(0)
    }

    /// Whether the next encoder may begin as far as this one matters: a second after its end, or
    /// when it is no longer waited for.
    fn makes_room(&self, now_hns: i64) -> bool {
        let ended_hns = self.recorder.ended_hns();
        let from_hns = ended_hns.map(|ended_hns| ended_hns + BETWEEN_HNS);
        now_hns >= from_hns.unwrap_or(self.over_hns.unwrap_or(now_hns) + ENDS_HNS)
    }
}

/// What the follower's thread hears.
enum Order {
    /// Something may have changed.
    Look,
    /// The recorder with this number has stopped.
    Stopped(u32),
    Stop,
}

impl Follower {
    /// Starts to follow. With `first`, that is recorded at once, and an error says that it can't
    /// be.
    pub(crate) fn start<O: Outside>(
        outside: O,
        first: Option<O::Target>,
        keep_seconds: u32,
        now_hns: fn() -> i64,
        tell: Tell,
    ) -> Result<Follower, Refused> {
        let (mut owner, queue) = Owner::new(outside, keep_seconds, now_hns, tell);
        if let Some(first) = first {
            owner.fixed = true;
            owner.begin(&first)?;
            owner.target = Some(first);
        }
        let (shared, code) = (Arc::clone(&owner.shared), Arc::clone(&owner.code));
        let thread = thread::Builder::new().name("follower".to_owned());
        let thread = thread.spawn(move || owner.run(&queue));
        let failed = |e| Refused::Other(format!("couldn't start the follower's thread: {e}"));
        Ok(Follower {
            shared,
            code,
            thread: Some(thread.map_err(failed)?),
        })
    }

    /// The program's exit code, if the recorder has ended it: with `--window` and `--monitor`,
    /// because the graphics card or the encoder never worked.
    pub fn exit_code(&self) -> Option<u8> {
        let code = self.code.load(Ordering::Relaxed);
        (code != exit::OK).then_some(code)
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.stop();
        let Some(thread) = self.thread.take() else {
            return;
        };
        let until = Instant::now() + LEAVES;
        while !thread.is_finished() {
            if Instant::now() > until {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let _ = thread.join();
    }
}

impl Pipeline for Follower {
    fn save(&self, job_id: String, seconds: u32, pressed_hns: i64) {
        self.shared.save(job_id, seconds, pressed_hns);
    }

    fn status(&self) -> EngineStatus {
        self.shared.status()
    }

    fn hold(&self, why: Hold, on: bool) {
        self.shared.hold(why, on);
    }

    fn stop(&self) {
        self.shared.order(Order::Stop);
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn order(&self, order: Order) {
        // It fails only if the follower's thread has ended, and then there is nothing to do.
        let _ = self.orders.send(order);
    }

    fn save(&self, job_id: String, seconds: u32, pressed_hns: i64) {
        if let Some(one) = self.recorder_for(seconds, pressed_hns) {
            return one.recorder.save(job_id, seconds, pressed_hns);
        }
        let (reason, message) = if self.state().stopping {
            (FailedReason::Internal, "the recorder is ending")
        } else {
            (FailedReason::NoFootage, "nothing is recorded")
        };
        (self.tell)(News::Failed(ClipFailed {
            job_id,
            reason,
            message: message.to_owned(),
        }));
    }

    /// The recorder of now and the one that is kept.
    fn recorders(&self) -> [Option<Numbered>; 2] {
        let state = self.state();
        [state.now.clone(), state.kept.clone()]
    }

    /// The recorder that a press for the last `seconds` goes to. The one of now gets it if it had a
    /// picture by then, and has had them for ten seconds or has at least as many of the seconds
    /// asked for as the one that is kept. Otherwise that one gets it, if there is one.
    fn recorder_for(&self, seconds: u32, pressed_hns: i64) -> Option<Numbered> {
        let [now, kept] = self.recorders();
        let (Some(now), Some(kept)) = (&now, &kept) else {
            return now.or(kept);
        };
        let began_hns = now.recorder.began_hns();
        let had_picture = began_hns.is_some_and(|began_hns| began_hns <= pressed_hns);
        let is_enough = now.has(i64::MIN, pressed_hns) >= ENOUGH_HNS;
        let since_hns = pressed_hns - i64::from(seconds) * HNS_PER_SECOND;
        let [of_now, of_kept] = [now, kept].map(|one| one.has(since_hns, pressed_hns));
        let is_now = had_picture && (is_enough || of_now >= of_kept);
        Some(if is_now { now } else { kept }.clone())
    }

    fn hold(&self, why: Hold, on: bool) {
        let now_hns = (self.now_hns)();
        let now = {
            let mut state = self.state();
            state.held.set(why, on);
            state.held_hns = match state.held.any() {
                true => state.held_hns.or(Some(now_hns)),
                false => None,
            };
            state.now.clone()
        };
        // At once: the PC may sleep before another thread gets its turn.
        if let Some(now) = now {
            now.recorder.hold(why, on);
        }
        self.order(Order::Look);
    }

    fn status(&self) -> EngineStatus {
        let (held, failed) = {
            let state = self.state();
            (state.held, state.failed)
        };
        let [now, kept] = self.recorders();
        let state = match &now {
            Some(now) => now.recorder.status().state,
            None if failed && held.any() => EngineState::Paused,
            None if failed => EngineState::Failed,
            None => EngineState::Idle,
        };
        let empty = BufferStatus {
            buffered_ms: 0,
            capacity_ms: self.keep_ms,
            bytes: 0,
        };
        let both = [&now, &kept].into_iter().flatten();
        let saves = both.map(|one| one.recorder.status().saves_in_flight).sum();
        // What is recorded now, once it has a picture.
        let records = |one: &Numbered| one.recorder.began_hns().is_some();
        let shown = match now {
            Some(now) if records(&now) => Some(now),
            now => kept.or(now),
        };
        EngineStatus {
            state,
            buffer: shown.map_or(empty, |one| one.recorder.status().buffer),
            game: None,
            saves_in_flight: saves,
            session_locked: held.locked,
            display_on: !held.display_off,
        }
    }

    /// Lets other threads call `recording`, once it knows of every hold.
    fn put_in(&self, recording: Numbered) {
        let mut knows = Held::default();
        loop {
            {
                let mut state = self.state();
                if state.held == knows {
                    state.now = Some(recording);
                    state.failed = false;
                    return;
                }
                knows = state.held;
            }
            recording.recorder.hold(Hold::Locked, knows.locked);
            recording.recorder.hold(Hold::DisplayOff, knows.display_off);
        }
    }
}

/// What the follower's thread works with.
struct Owner<O: Outside> {
    shared: Arc<Shared>,
    code: Arc<AtomicU8>,
    outside: O,
    /// There is only this one window or monitor, and it was there at the start.
    fixed: bool,
    /// How many recorders there have been.
    number: u32,
    /// The sounds of what is recorded now.
    sounds: Option<Box<dyn Sounds>>,
    /// Whether a long hold has closed them.
    silent: bool,
    /// What is recorded now.
    target: Option<O::Target>,
    /// What to record as soon as that is possible.
    wanted: Option<O::Target>,
    /// What failed too often.
    given_up: Option<O::Target>,
    /// How often in a row that couldn't start, and when to try it again.
    refusals: (u32, i64),
    /// The recorders that are ending.
    ending: Vec<Numbered>,
    /// The next recording begins no earlier, because of those that have ended.
    free_hns: i64,
    meter: Meter,
    /// The state that was told last. Nobody needs to be told that it begins idle.
    told: EngineState,
}

impl<O: Outside> Owner<O> {
    fn new(
        outside: O,
        keep_seconds: u32,
        now_hns: fn() -> i64,
        tell: Tell,
    ) -> (Owner<O>, Receiver<Order>) {
        let (orders, queue) = mpsc::channel();
        let shared = Arc::new(Shared {
            tell,
            orders,
            now_hns,
            keep_ms: keep_seconds.saturating_mul(1_000),
            state: Mutex::default(),
        });
        let owner = Owner {
            shared,
            code: Arc::default(),
            outside,
            fixed: false,
            number: 0,
            sounds: None,
            silent: false,
            target: None,
            wanted: None,
            given_up: None,
            refusals: (0, 0),
            ending: Vec::new(),
            free_hns: i64::MIN,
            meter: Meter::default(),
            told: EngineState::Idle,
        };
        (owner, queue)
    }

    fn run(mut self, queue: &Receiver<Order>) {
        let _stopped = LastWord(Arc::clone(&self.shared.tell));
        let ran = catch_unwind(AssertUnwindSafe(|| self.work(queue)));
        if ran.is_err() {
            say("a bug in the follower's thread");
            self.stop();
            while !self.ending.is_empty()
                && let Ok(order) = queue.recv()
            {
                self.hear(order);
            }
        }
    }

    fn work(&mut self, queue: &Receiver<Order>) {
        loop {
            self.look((self.shared.now_hns)());
            if self.stopping() && self.ending.is_empty() {
                return;
            }
            match queue.recv_timeout(LOOK) {
                Ok(order) => self.hear(order),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.stop(),
            }
        }
    }

    fn hear(&mut self, order: Order) {
        match order {
            // That comes after each order.
            Order::Look => {}
            Order::Stopped(number) => self.has_stopped(number, (self.shared.now_hns)()),
            Order::Stop => self.stop(),
        }
    }

    fn stopping(&self) -> bool {
        self.shared.state().stopping
    }

    /// Does what the clock and the recorders say, and tells what has changed.
    fn look(&mut self, now_hns: i64) {
        if !self.stopping() {
            self.look_at_now(now_hns);
            self.look_at_kept(now_hns);
            self.look_for_next(now_hns);
            self.look_at_sounds(now_hns);
        }
        let status = self.shared.status();
        if self.meter.is_due(now_hns)
            && let Some(buffer) = self.meter.look(now_hns, status.buffer)
        {
            (self.shared.tell)(News::Buffer(buffer));
        }
        if mem::replace(&mut self.told, status.state) != status.state {
            (self.shared.tell)(News::Status(status));
        }
    }

    /// Is what is recorded now over?
    fn look_at_now(&mut self, now_hns: i64) {
        let [now, _] = self.shared.recorders();
        let Some(now) = now else { return };
        match now.recorder.over() {
            None => {}
            Some(Over::Closed) => {
                self.retire(now_hns);
                self.outside.over();
            }
            // A program that was started for this one window or monitor and never had a picture of
            // it ends, and says why.
            Some(Over::GaveUp)
                if self.fixed && self.number == 1 && now.recorder.began_hns().is_none() =>
            {
                self.end_with(exit::DEVICE);
            }
            Some(Over::GaveUp) => {
                self.given_up = self.target.take();
                self.retire(now_hns);
                self.shared.state().failed = true;
            }
        }
    }

    /// Ends what was recorded until now. It takes the place of the one that is kept, unless it has
    /// less than ten seconds and that one has more.
    fn retire(&mut self, now_hns: i64) {
        // First of all: Windows may give the program's ID to another one.
        self.sounds = None;
        self.target = None;
        let [now, kept] = self.shared.recorders();
        let Some(mut now) = now else { return };
        now.over_hns = Some(now_hns);
        let [had, kept_had] =
            [Some(&now), kept.as_ref()].map(|one| one.map_or(0, |one| one.has(i64::MIN, now_hns)));
        let goes = {
            // In one go: there is always one for a press.
            let mut state = self.shared.state();
            state.now = None;
            if had < ENOUGH_HNS && had < kept_had {
                Some(now)
            } else {
                state.kept.replace(now)
            }
        };
        self.stop_recorder(goes);
    }

    /// The kept buffer goes after its minute. A save that has begun by then still ends well.
    fn look_at_kept(&mut self, now_hns: i64) {
        let is_over = |kept: &mut Numbered| {
            let over_hns = kept.over_hns;
            over_hns.is_some_and(|over_hns| now_hns - over_hns >= KEEPS_HNS)
        };
        let kept = self.shared.state().kept.take_if(is_over);
        self.stop_recorder(kept);
    }

    fn stop_recorder(&mut self, one: Option<Numbered>) {
        if let Some(one) = one {
            one.recorder.stop();
            self.ending.push(one);
        }
    }

    fn look_for_next(&mut self, now_hns: i64) {
        if self.shared.state().held.any() {
            return self.outside.rest();
        }
        if let Some(gone) = self
            .given_up
            .take_if(|target| !self.outside.is_there(target))
        {
            self.gone();
            drop(gone);
        }
        let [now, _] = self.shared.recorders();
        let busy = now.is_some() || self.wanted.is_some() || self.given_up.is_some();
        if let Some(target) = self.outside.look(now_hns, busy) {
            self.wanted = Some(target);
            self.given_up = None;
            self.refusals = (0, 0);
            if let Some(now) = now {
                now.recorder.close();
                self.retire(now_hns);
            }
        }
        let due = now_hns >= self.refusals.1 && self.all_have_ended(now_hns);
        if due && let Some(target) = self.wanted.take() {
            self.try_to_begin(target, now_hns);
        }
    }

    /// What couldn't be recorded isn't there any more.
    fn gone(&mut self) {
        self.shared.state().failed = false;
        self.outside.over();
    }

    /// Whether the next recording may begin: a second after the end of each one before it, whether
    /// that is kept, is still ending or is gone.
    fn all_have_ended(&self, now_hns: i64) -> bool {
        let [_, kept] = self.shared.recorders();
        let mut there = kept.iter().chain(&self.ending);
        now_hns >= self.free_hns && there.all(|one| one.makes_room(now_hns))
    }

    fn try_to_begin(&mut self, target: O::Target, now_hns: i64) {
        match self.begin(&target) {
            Ok(()) => {
                self.refusals = (0, 0);
                self.target = Some(target);
            }
            Err(refused) => {
                say(&format!("couldn't start to record: {}", refused.why()));
                if let Refused::Gone(_) = refused {
                    return self.gone();
                }
                self.wanted = Some(target);
                self.refuse(now_hns);
            }
        }
    }

    /// It couldn't start, and is tried again after a pause.
    fn refuse(&mut self, now_hns: i64) {
        self.shared.state().failed = true;
        let refusals = self.refusals.0 + 1;
        self.refusals = (refusals, now_hns + pause_hns(refusals));
    }

    fn begin(&mut self, target: &O::Target) -> Result<(), Refused> {
        self.number += 1;
        let (number, shared) = (self.number, Arc::clone(&self.shared));
        let news = move |news| match news {
            // Straight on: this thread may be busy.
            News::Saved(_) | News::Failed(_) => (shared.tell)(news),
            News::Status(_) | News::Buffer(_) => shared.order(Order::Look),
            News::Stopped => shared.order(Order::Stopped(number)),
        };
        let started = self.outside.start(target, Arc::new(news))?;
        self.shared.put_in(Numbered {
            number,
            recorder: started.recording,
            over_hns: None,
        });
        self.sounds = Some(started.sounds);
        self.silent = false;
        Ok(())
    }

    /// Closes the sources of sound during a long hold, and opens them again after it.
    fn look_at_sounds(&mut self, now_hns: i64) {
        let held_hns = self.shared.state().held_hns;
        let Some(sounds) = &mut self.sounds else {
            return;
        };
        let lasts = held_hns.is_some_and(|since_hns| now_hns - since_hns >= SOUND_STAYS_HNS);
        if !self.silent && lasts {
            sounds.close();
            self.silent = true;
        } else if self.silent && held_hns.is_none() {
            sounds.open();
            self.silent = false;
        }
    }

    /// A recorder has ended, and its saves too.
    fn has_stopped(&mut self, number: u32, now_hns: i64) {
        if let Some(at) = self.ending.iter().position(|one| one.number == number) {
            let one = self.ending.swap_remove(at);
            return self.let_go(one, now_hns);
        }
        // Nobody had told it to: a bug in its thread.
        let mut state = self.shared.state();
        let is = |one: &mut Numbered| one.number == number;
        let (now, kept) = (state.now.take_if(is), state.kept.take_if(is));
        drop(state);
        if let Some(now) = now {
            self.let_go(now, now_hns);
            self.sounds = None;
            self.wanted = self.target.take();
            self.refuse(now_hns);
            if self.fixed {
                self.end_with(exit::FAILED);
            }
        }
        if let Some(kept) = kept {
            self.let_go(kept, now_hns);
        }
    }

    /// Lets go of a recorder that has stopped. The next one still keeps its distance.
    fn let_go(&mut self, one: Numbered, now_hns: i64) {
        let ended_hns = one.recorder.ended_hns().unwrap_or(now_hns);
        self.free_hns = self.free_hns.max(ended_hns + BETWEEN_HNS);
        end(one.recorder);
    }

    /// Ends the program with this exit code.
    fn end_with(&mut self, code: u8) {
        self.code.store(code, Ordering::Relaxed);
        self.stop();
    }

    /// Begins the end of everything.
    fn stop(&mut self) {
        let mut state = self.shared.state();
        state.stopping = true;
        let (now, kept) = (state.now.take(), state.kept.take());
        drop(state);
        self.stop_recorder(now);
        self.stop_recorder(kept);
        self.sounds = None;
    }
}

#[cfg(test)]
mod tests;
