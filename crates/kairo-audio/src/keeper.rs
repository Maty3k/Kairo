// SPDX-License-Identifier: GPL-3.0-or-later
//! Keeps one source going: tries, waits, and gives up on what hangs. No call into Windows is made
//! here, so it is tested on every system, with made-up recordings.
//!
//! **Two threads for each source.** The *keeper* only waits, never longer than a look, so it can
//! be stopped at any time. Each try has a *worker*, a thread of its own, because a call into
//! Windows that hangs can't be cancelled, only left behind.
//!
//! **Who owns what.** A worker makes, uses and drops everything it gets from Windows by itself. If
//! a call comes back after the worker was given up, its [`Line`] says at the next step that nobody
//! wants it any more: it drops what it has and ends. It starts nothing more, and nothing it says
//! reaches the receiver. If the call never comes back, a sleeping thread is all that is left.

use std::convert::Infallible;
use std::mem;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::Event;
use crate::outbox::{Line, Outbox, lock};

/// How often a keeper looks at its worker.
pub const LOOK: Duration = Duration::from_millis(250);
/// After so many looks without a sign of life a worker is given up: 3 s. Looks are counted, not
/// time, so a PC that slept isn't taken for a call that hangs.
const PATIENCE: u32 = 12;
/// How many looks a source has to be recorded for the waits to start over: a second.
const GOOD_RUN: u32 = 4;
/// How many workers may hang at once. If so many do, another one wouldn't help.
const MOST_HANGING: usize = 4;

/// The waits between tries: 0.25, 1, 3 and then every 10 s. They start over once a try has lasted,
/// so a source that is lost right after each start isn't started four times a second for ever.
/// They start over as well when Windows says that things have changed, but not twice in a row.
#[derive(Default)]
struct Waits {
    tries: u32,
    changed: bool,
}

impl Waits {
    /// How many looks to wait after a try that recorded for `looks`. `changed`: it ended with
    /// [`End::Changed`].
    fn after(&mut self, looks: u32, changed: bool) -> u32 {
        let again = mem::replace(&mut self.changed, changed);
        if looks >= GOOD_RUN || (changed && !again) {
            self.tries = 0;
        }
        self.tries += 1;
        match self.tries {
            1 => 1,
            2 => 4,
            3 => 12,
            _ => 40,
        }
    }
}

/// What the looks at a worker have found.
#[derive(Default)]
struct Looks {
    /// How many found new sound.
    recorded: u32,
    /// How many in a row found no sign of life.
    quiet: u32,
}

impl Looks {
    /// Counts one. False if the worker has to be given up.
    fn count(&mut self, alive: bool, recording: bool) -> bool {
        self.recorded += u32::from(alive && recording);
        self.quiet = if alive { 0 } else { self.quiet + 1 };
        self.quiet < PATIENCE
    }
}

/// Why a worker ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// Nobody wants it any more: it was stopped or given up, or the receiver is gone.
    NotWanted,
    /// The source is lost, or couldn't be opened. Says why.
    Lost(String),
    /// Windows says that another device is there now, or none, and that ends the recording. Says
    /// what changed.
    Changed(String),
}

/// What a keeper hears.
enum Note {
    /// From [`Running`]: end.
    Stop,
    /// From the worker with this number: it has dropped everything.
    Ended(u32, End),
}

/// What a look found.
enum Found {
    Nothing,
    Ended(End),
    /// The source isn't wanted any more.
    Stop,
}

/// A source that is being recorded, or waited for. Dropping it ends that and waits until it has
/// ended: a few milliseconds as a rule, less than a second always. The receiver then finds its
/// channel at an end, without a `Closed`.
pub struct Running {
    tell: Sender<Note>,
    out: Arc<Mutex<Outbox>>,
    /// Nothing comes here. It closes when the keeper and every worker have ended.
    done: Receiver<Infallible>,
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.out).to = None;
        let _ = self.tell.send(Note::Stop);
        // Half a second for a worker to close everything. One that hangs is left behind.
        let _ = self.done.recv_timeout(2 * LOOK);
    }
}

/// Keeps a source going. `work` is one try: it opens the source, sends what it records down the
/// [`Line`] until the source is lost, and gives a sign of life with every step. The keeper looks
/// at it every `look`, which is [`LOOK`] except in tests.
pub fn start<W>(to: SyncSender<Event>, look: Duration, work: W) -> Result<Running, String>
where
    W: Fn(&Line) -> Result<Infallible, End> + Send + Sync + 'static,
{
    let (tell, notes) = mpsc::channel();
    let (here, done) = mpsc::channel();
    let out = Arc::new(Mutex::new(Outbox::new(to)));
    let keeper = Keeper {
        look,
        work: Arc::new(work),
        tell: tell.clone(),
        notes,
        here,
        out: Arc::clone(&out),
    };
    let thread = thread::Builder::new().name("sound-keeper".to_owned());
    let started = thread.spawn(move || keeper.keep());
    started.map_err(|e| format!("couldn't start a thread for the sound: {e}"))?;
    Ok(Running { tell, out, done })
}

struct Keeper<W> {
    look: Duration,
    work: Arc<W>,
    /// For the workers.
    tell: Sender<Note>,
    notes: Receiver<Note>,
    /// Each worker has one too, for as long as it is there.
    here: Sender<Infallible>,
    out: Arc<Mutex<Outbox>>,
}

impl<W> Keeper<W>
where
    W: Fn(&Line) -> Result<Infallible, End> + Send + Sync + 'static,
{
    fn keep(&self) {
        let mut waits = Waits::default();
        loop {
            // The keeper holds one of these, and so does every worker that is still there.
            let room = Arc::strong_count(&self.work) <= MOST_HANGING;
            let tried = if room {
                self.attempt()
            } else {
                Some((0, false))
            };
            let Some((looks, changed)) = tried else {
                return;
            };
            for _ in 0..waits.after(looks, changed) {
                if let Found::Stop = self.look() {
                    return;
                }
            }
        }
    }

    /// One try, until it ends or is given up. Returns for how many looks it recorded and whether a
    /// change ended it, or `None` if the source isn't wanted any more.
    fn attempt(&self) -> Option<(u32, bool)> {
        let (tell, here) = (self.tell.clone(), self.here.clone());
        let work = Arc::clone(&self.work);
        let line = Line {
            number: lock(&self.out).worker,
            out: Arc::clone(&self.out),
        };
        let thread = thread::Builder::new().name("sound".to_owned());
        let worker = thread.spawn(move || {
            let Err(end) = work(&line);
            let _ = tell.send(Note::Ended(line.number, end));
            drop(here);
        });
        let (recorded, end) = match worker {
            Ok(_) => self.watch(),
            Err(e) => (0, End::Lost(format!("couldn't start a thread: {e}"))),
        };
        let (why, changed) = match end {
            End::NotWanted => return None,
            End::Lost(why) => (why, false),
            End::Changed(why) => (why, true),
        };
        lock(&self.out).closed(why);
        Some((recorded, changed))
    }

    /// Looks at the worker until it has ended or is given up. Returns for how many looks it recorded.
    fn watch(&self) -> (u32, End) {
        let mut looks = Looks::default();
        loop {
            match self.look() {
                Found::Nothing => {}
                Found::Ended(end) => return (looks.recorded, end),
                Found::Stop => return (looks.recorded, End::NotWanted),
            }
            let mut out = lock(&self.out);
            if !looks.count(mem::take(&mut out.alive), out.recording()) {
                let why = "nothing has come from Windows for 3 s".to_owned();
                return (looks.recorded, End::Lost(why));
            }
        }
    }

    /// Waits for news, at most for one look's time, and then sends what still waits for room.
    fn look(&self) -> Found {
        loop {
            match self.notes.recv_timeout(self.look) {
                Ok(Note::Ended(number, end)) if number == lock(&self.out).worker => {
                    return Found::Ended(end);
                }
                // One that was given up has come back after all.
                Ok(Note::Ended(..)) => {}
                Ok(Note::Stop) | Err(RecvTimeoutError::Disconnected) => return Found::Stop,
                Err(RecvTimeoutError::Timeout) => {
                    let mut out = lock(&self.out);
                    out.flush();
                    return match out.to {
                        Some(_) => Found::Nothing,
                        None => Found::Stop,
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::sync_channel;
    use std::time::Instant;

    use super::*;
    use crate::Source;
    use crate::outbox::Packet;

    const GAME: Source = Source::Game { pid: 1 };

    /// How long a test waits for something that has to come.
    const LIMIT: Duration = Duration::from_secs(20);
    /// Looks that don't take long. After twelve of them a worker is given up, and on a busy machine
    /// a thread may not get its turn for some tenths of a second.
    const SHORT: Duration = Duration::from_millis(50);

    fn lost(why: &str) -> Result<Infallible, End> {
        Err(End::Lost(why.to_owned()))
    }

    /// 10 ms of silence.
    fn packet(n: i64) -> Packet {
        Packet {
            ts_hns: n * 100_000,
            read_hns: n * 100_000,
            frames: 480,
            data: vec![0.0; 480],
            discontinuity: false,
            timestamp_error: false,
        }
    }

    /// Records silence, a little faster than real sound comes, for so many of the keeper's looks.
    fn silence(line: &Line, looks: u32) -> Result<Infallible, End> {
        line.open(Source::Microphone)?;
        let mut seen = 0;
        for n in 0.. {
            // A look takes away the sign of life that the last packet gave.
            seen += u32::from(n > 0 && !lock(&line.out).alive);
            if seen >= looks {
                break;
            }
            line.packet(packet(n))?;
            thread::sleep(Duration::from_millis(1));
        }
        lost("unplugged")
    }

    /// Records silence until it isn't wanted any more.
    fn record(line: &Line) -> Result<Infallible, End> {
        silence(line, u32::MAX)
    }

    /// The next `Open` or `Closed`. The limit is for all of the wait: packets never stop coming.
    fn state(from: &Receiver<Event>) -> String {
        let end = Instant::now() + LIMIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match from.recv_timeout(left).unwrap() {
                Event::Open { .. } => return "open".into(),
                Event::Closed { why } => return why,
                Event::Packet { .. } => {}
            }
        }
    }

    #[test]
    fn the_waits_are_the_promised_ones_and_start_over_after_a_good_run() {
        let mut waits = Waits::default();
        let ms = |looks: u32| (LOOK * looks).as_millis();
        let mut after = |looks, changed| ms(waits.after(looks, changed));
        let failed = [(); 5].map(|()| after(0, false));
        assert_eq!(failed, [250, 1_000, 3_000, 10_000, 10_000]);
        assert_eq!(after(GOOD_RUN - 1, false), 10_000);
        assert_eq!(
            [GOOD_RUN, 0, 400].map(|looks| after(looks, false)),
            [250, 1_000, 250]
        );
        // Windows' news about the devices starts them over, unless it ends one try after another.
        let news = [true, false, false, true, true, true, true, false, true];
        assert_eq!(
            news.map(|changed| after(0, changed)),
            [250, 1_000, 3_000, 250, 1_000, 3_000, 10_000, 10_000, 250]
        );
        assert_eq!([PATIENCE, GOOD_RUN].map(ms), [3_000, 1_000]);
    }

    #[test]
    fn twelve_quiet_looks_in_a_row_are_too_many_and_do_not_count_as_a_good_run() {
        let mut looks = Looks::default();
        let quiet = |looks: &mut Looks| (0..PATIENCE - 1).all(|_| looks.count(false, true));
        assert!(looks.count(true, false) && looks.count(true, true) && quiet(&mut looks));
        assert!(looks.count(true, true) && quiet(&mut looks));
        assert!(!looks.count(false, true));
        assert_eq!(looks.recorded, 2);
    }

    #[test]
    fn a_loss_is_told_once_and_a_good_run_starts_the_waits_over() {
        let (to, from) = sync_channel(10_000);
        let tries = AtomicU32::new(0);
        let work = move |line: &Line| match tries.fetch_add(1, Ordering::Relaxed) {
            0 => lost("no microphone"),
            1 | 2 => lost("still none"),
            3 => silence(line, GOOD_RUN),
            _ => record(line),
        };
        let _running = start(to, SHORT, work).unwrap();
        let seen = [0; 3].map(|_| state(&from));
        assert_eq!(seen, ["no microphone", "open", "unplugged"]);
        let before = Instant::now();
        assert_eq!(state(&from), "open");
        // After four tries that failed it would have waited for 40 looks.
        assert!(before.elapsed() < SHORT * 40);
    }

    #[test]
    fn a_start_that_hangs_is_given_up_and_does_nothing_when_it_comes_back() {
        let (to, from) = sync_channel(10_000);
        let (answer, never) = mpsc::channel::<()>();
        let (late, came_back) = mpsc::channel();
        let hangs = Mutex::new(Some((never, late)));
        let work = move |line: &Line| {
            let Some((never, late)) = hangs.lock().unwrap().take() else {
                return record(line);
            };
            let _ = never.recv();
            // As a real one does before it starts the microphone.
            let end = line.go_on().and(line.open(Source::Microphone));
            late.send(end).unwrap();
            lost("too late")
        };
        let before = Instant::now();
        let _running = start(to, SHORT, work).unwrap();
        assert_eq!(state(&from), "nothing has come from Windows for 3 s");
        assert!(before.elapsed() >= SHORT * PATIENCE);
        assert_eq!(state(&from), "open", "it tried again");
        drop(answer);
        let end = came_back.recv_timeout(LIMIT).unwrap();
        assert_eq!(end, Err(End::NotWanted));
        // The recording that is wanted goes on, and nothing else comes.
        for _ in 0..50 {
            let event = from.recv_timeout(LIMIT).unwrap();
            assert!(matches!(event, Event::Packet { .. }), "{event:?}");
        }
    }

    #[test]
    fn a_microphone_that_stops_sending_is_lost_and_a_still_game_is_not() {
        let (kept, rounds) = mpsc::channel();
        let looked = |out: &Outbox| !out.alive || out.to.is_none();
        let still = move |line: &Line| {
            line.open(GAME)?;
            for round in 0.. {
                line.go_on()?;
                let _ = kept.send(round);
                // One sign of life in three looks: a look takes it, and two find none.
                while !looked(&lock(&line.out)) {
                    thread::sleep(Duration::from_millis(1));
                }
                thread::sleep(2 * SHORT);
            }
            lost("never")
        };
        let (to, from) = sync_channel(10);
        let running = start(to, SHORT, still).unwrap();
        for round in 0..=PATIENCE {
            let kept = rounds.recv_timeout(LIMIT).unwrap();
            assert_eq!(kept, round, "it was given up and tried again");
        }
        assert_eq!(state(&from), "open");
        drop(running);

        let mute = |line: &Line| {
            line.open(Source::Microphone)?;
            line.packet(packet(0))?;
            loop {
                line.go_on()?;
                thread::sleep(Duration::from_millis(1));
            }
        };
        let (to, from) = sync_channel(10);
        let _running = start(to, SHORT, mute).unwrap();
        let seen = [(); 3].map(|()| state(&from));
        let why = "nothing has come from Windows for 3 s";
        assert_eq!(seen, ["open", why, "open"]);
    }

    #[test]
    fn a_source_that_is_refused_waits_for_a_change_and_is_tried_at_once_then() {
        let (to, from) = sync_channel(10_000);
        let (plug, plugged) = mpsc::channel::<()>();
        let plugged = Mutex::new(plugged);
        let tries = AtomicU32::new(0);
        let work = move |line: &Line| match tries.fetch_add(1, Ordering::Relaxed) {
            0..3 => lost("no microphone"),
            3 => loop {
                line.refused("a headset")?;
                let news = plugged
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(5));
                if news.is_ok() {
                    return Err(End::Changed("another microphone".to_owned()));
                }
            },
            _ => record(line),
        };
        let _running = start(to, SHORT, work).unwrap();
        assert_eq!(state(&from), "no microphone");
        // The worker isn't given up while it waits, so nobody hears of it again.
        let quiet = from.recv_timeout(SHORT * (1 + 4 + 12 + 2 * PATIENCE));
        assert_eq!(quiet, Err(RecvTimeoutError::Timeout));
        plug.send(()).unwrap();
        let before = Instant::now();
        assert_eq!(state(&from), "open");
        assert!(
            before.elapsed() < SHORT * 40,
            "it waited as after a try that failed"
        );
    }

    #[test]
    fn no_more_than_four_hang_at_once() {
        let (to, _from) = sync_channel(10);
        let (began, tries) = mpsc::channel();
        let (answer, never) = mpsc::channel::<()>();
        let never = Mutex::new(never);
        let work = move |_: &Line| {
            began.send(()).unwrap();
            let _ = never.lock().unwrap().recv();
            lost("late")
        };
        let before = Instant::now();
        let look = SHORT / 5;
        let _running = start(to, look, work).unwrap();
        for _ in 0..MOST_HANGING {
            tries.recv_timeout(LIMIT).unwrap();
        }
        // They hang three times and then wait longer each time, as after any try that failed.
        assert!(before.elapsed() >= look * (3 * PATIENCE + 1 + 4 + 12));
        // Long enough for two more.
        let more = tries.recv_timeout(look * 2 * (PATIENCE + 40));
        assert_eq!(more, Err(RecvTimeoutError::Timeout));
        answer.send(()).unwrap();
        tries.recv_timeout(LIMIT).unwrap();
    }

    #[test]
    fn it_stops_within_a_second_in_every_state() {
        let hanging = |_: &Line| loop {
            thread::park();
        };
        let stop = |running: Running, from: Receiver<Event>, what: &str| {
            let before = Instant::now();
            drop(running);
            let took = before.elapsed();
            assert!(took < Duration::from_secs(1), "{what}: {took:?}");
            // Nothing more comes, not even from a worker that still hangs.
            while from.try_recv().is_ok() {}
            assert_eq!(from.try_recv(), Err(mpsc::TryRecvError::Disconnected));
            took
        };
        let (to, from) = sync_channel(10);
        stop(
            start(to, LOOK, hanging).unwrap(),
            from,
            "a start that hangs",
        );

        let closed = Arc::new(AtomicBool::new(false));
        let close = Arc::clone(&closed);
        let recording = move |line: &Line| {
            let end = record(line);
            thread::sleep(SHORT / 5);
            close.store(true, Ordering::Relaxed);
            end
        };
        let (to, from) = sync_channel(10);
        let running = start(to, LOOK, recording).unwrap();
        assert_eq!(state(&from), "open");
        let took = stop(running, from, "a recording");
        // It waits until all is closed, but no longer than half a second.
        assert!(closed.load(Ordering::Relaxed) || took >= 2 * LOOK);

        // A look so long that only the stop can end the wait for the next try.
        let (here, ended) = mpsc::channel::<()>();
        let failing = move |_: &Line| {
            let _ = &here;
            lost("no microphone")
        };
        let (to, from) = sync_channel(10);
        let running = start(to, LIMIT, failing).unwrap();
        assert_eq!(state(&from), "no microphone");
        stop(running, from, "waiting for the next try");
        let ended = ended.recv_timeout(LIMIT / 2);
        assert_eq!(ended, Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_receiver_that_is_gone_ends_both_threads() {
        let (to, from) = sync_channel(10);
        let running = start(to, SHORT, record).unwrap();
        assert_eq!(state(&from), "open");
        drop(from);
        let done = running.done.recv_timeout(LIMIT);
        assert_eq!(done, Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_closed_that_found_no_room_goes_out_while_it_waits_for_the_next_try() {
        let (to, from) = sync_channel(1);
        let (began, tries) = mpsc::channel();
        let first = AtomicBool::new(true);
        let work = move |line: &Line| {
            began.send(()).unwrap();
            if first.swap(false, Ordering::Relaxed) {
                line.open(Source::Microphone)?;
            }
            lost("unplugged")
        };
        let _running = start(to, SHORT, work).unwrap();
        // At the second try the first one's `Closed` has met a full channel, and no event follows.
        for _ in 0..2 {
            tries.recv_timeout(LIMIT).unwrap();
        }
        assert_eq!([state(&from), state(&from)], ["open", "unplugged"]);
    }
}
