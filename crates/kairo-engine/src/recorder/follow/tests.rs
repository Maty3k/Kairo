// SPDX-License-Identifier: GPL-3.0-or-later
//! The follower on made-up windows, recorders and sounds. Most tests take its steps one by one, on
//! a clock of their own.

use std::cell::Cell;
use std::sync::OnceLock;

use EngineState::{Failed, Idle, Paused, Recording as Records};

use super::*;

const S: i64 = HNS_PER_SECOND;
const LIMIT: Duration = Duration::from_secs(10);

thread_local! {
    static NOW: Cell<i64> = const { Cell::new(0) };
}

fn now_hns() -> i64 {
    NOW.get()
}

/// The windows, and what was done with them: `look` gives the next one once.
#[derive(Clone, Default)]
struct World(Arc<Mutex<Inside>>);

#[derive(Default)]
struct Inside {
    next: Option<u32>,
    /// The windows that have gone.
    gone: Vec<u32>,
    refuses: Option<Refused>,
    /// What each recorder is and was asked, the first one first.
    recorders: Vec<Arc<Seen>>,
    /// What was asked of the windows and the sounds since [`World::done`].
    done: Vec<String>,
}

impl World {
    fn inside(&self) -> MutexGuard<'_, Inside> {
        self.0.lock().unwrap()
    }

    fn does(&self, what: &str) {
        self.inside().done.push(what.to_owned());
    }

    fn done(&self) -> Vec<String> {
        mem::take(&mut self.inside().done)
    }

    fn recorder(&self, number: usize) -> Arc<Seen> {
        Arc::clone(&self.inside().recorders[number - 1])
    }
}

impl Outside for World {
    type Target = u32;

    fn look(&mut self, _now_hns: i64, busy: bool) -> Option<u32> {
        let next = self.inside().next.take()?;
        self.does(if busy { "busy" } else { "free" });
        Some(next)
    }

    fn rest(&mut self) {
        self.does("rest");
    }

    fn over(&mut self) {
        self.does("over");
    }

    fn is_there(&mut self, target: &u32) -> bool {
        !self.inside().gone.contains(target)
    }

    fn start(&mut self, target: &u32, tell: Tell) -> Result<Started, Refused> {
        self.does(&format!("start {target}"));
        if let Some(refused) = self.inside().refuses.clone() {
            return Err(refused);
        }
        let seen = Arc::new(Seen {
            tell,
            asked: Mutex::default(),
            is: Mutex::new(Is {
                state: Idle,
                began_hns: None,
                over: None,
                ended_hns: None,
            }),
        });
        self.inside().recorders.push(Arc::clone(&seen));
        Ok(Started {
            recording: Arc::new(Fake(seen)),
            sounds: Box::new(FakeSounds(self.clone(), *target)),
        })
    }
}

/// A recorder as the test sees it.
struct Seen {
    tell: Tell,
    asked: Mutex<Vec<String>>,
    is: Mutex<Is>,
}

/// What it says about itself.
struct Is {
    state: EngineState,
    began_hns: Option<i64>,
    over: Option<Over>,
    ended_hns: Option<i64>,
}

impl Seen {
    fn ask(&self, what: String) {
        self.asked.lock().unwrap().push(what);
    }

    fn asked(&self) -> Vec<String> {
        mem::take(&mut *self.asked.lock().unwrap())
    }

    fn is(&self) -> MutexGuard<'_, Is> {
        self.is.lock().unwrap()
    }

    fn records_since(&self, began_hns: i64) {
        let mut is = self.is();
        (is.state, is.began_hns) = (Records, Some(began_hns));
    }

    fn is_over(&self, over: Over, ended_hns: Option<i64>) {
        let mut is = self.is();
        is.state = if over == Over::Closed { Idle } else { Failed };
        (is.over, is.ended_hns) = (Some(over), ended_hns);
    }

    fn tells(&self, news: News) {
        (self.tell)(news);
    }
}

struct Fake(Arc<Seen>);

impl Drop for Fake {
    fn drop(&mut self) {
        self.0.ask("dropped".to_owned());
    }
}

impl Pipeline for Fake {
    fn save(&self, job_id: String, seconds: u32, _pressed_hns: i64) {
        self.0.ask(format!("save {job_id} {seconds}"));
    }

    fn status(&self) -> EngineStatus {
        EngineStatus {
            state: self.0.is().state,
            buffer: BufferStatus {
                buffered_ms: 1_000,
                capacity_ms: 30_000,
                bytes: 5,
            },
            game: None,
            saves_in_flight: 1,
            session_locked: false,
            display_on: true,
        }
    }

    fn hold(&self, why: Hold, on: bool) {
        self.0.ask(format!("hold {why:?} {on}"));
    }

    fn stop(&self) {
        self.0.ask("stop".to_owned());
    }
}

impl Recording for Fake {
    fn began_hns(&self) -> Option<i64> {
        self.0.is().began_hns
    }

    fn over(&self) -> Option<Over> {
        self.0.is().over
    }

    fn ended_hns(&self) -> Option<i64> {
        self.0.is().ended_hns
    }

    fn close(&self) {
        self.0.ask("close".to_owned());
    }
}

struct FakeSounds(World, u32);

impl Sounds for FakeSounds {
    fn open(&mut self) {
        self.0.does(&format!("sounds {} open", self.1));
    }

    fn close(&mut self) {
        self.0.does(&format!("sounds {} closed", self.1));
    }
}

impl Drop for FakeSounds {
    fn drop(&mut self) {
        self.0.does(&format!("sounds {} gone", self.1));
    }
}

/// A follower that takes a step when the test says so.
struct Steps {
    world: World,
    owner: Owner<World>,
    queue: Receiver<Order>,
    news: Receiver<News>,
}

impl Steps {
    fn new() -> Steps {
        NOW.set(0);
        let world = World::default();
        let (tell, news) = mpsc::channel();
        let tell = Mutex::new(tell);
        let tell = Arc::new(move |news| tell.lock().unwrap().send(news).unwrap());
        let (owner, queue) = Owner::new(world.clone(), 30, now_hns, tell);
        Steps {
            world,
            owner,
            queue,
            news,
        }
    }

    /// One whose window 1 is recorded since second 1.
    fn recording() -> Steps {
        let mut steps = Steps::new();
        steps.world.inside().next = Some(1);
        steps.at(0);
        steps.world.recorder(1).records_since(S);
        assert_eq!(steps.at(S), [Records]);
        steps.world.done();
        steps
    }

    /// Hears what there is and looks, at this time. Returns the states it told.
    fn at(&mut self, now_hns: i64) -> Vec<EngineState> {
        NOW.set(now_hns);
        while let Ok(order) = self.queue.try_recv() {
            self.owner.hear(order);
        }
        self.owner.look(now_hns);
        let states = self.news.try_iter().filter_map(|news| match news {
            News::Status(status) => Some(status.state),
            _ => None,
        });
        states.collect()
    }

    /// A press for the last 30 seconds.
    fn save(&self, job: &str, pressed_hns: i64) {
        self.save_last(30, job, pressed_hns);
    }

    fn save_last(&self, seconds: u32, job: &str, pressed_hns: i64) {
        let shared = &self.owner.shared;
        shared.save(job.to_owned(), seconds, pressed_hns);
    }

    /// Why the saves have failed that no recorder got.
    fn failed(&self) -> Vec<(String, FailedReason)> {
        let failed = self.news.try_iter().filter_map(|news| match news {
            News::Failed(failed) => Some((failed.job_id, failed.reason)),
            _ => None,
        });
        failed.collect()
    }
}

#[test]
fn a_window_is_recorded_until_it_closes_and_kept_for_a_minute_after_that() {
    let mut steps = Steps::new();
    assert_eq!(steps.at(0), []);
    steps.save("early", 0);
    assert_eq!(
        steps.failed(),
        [("early".to_owned(), FailedReason::NoFootage)]
    );
    steps.world.inside().next = Some(1);
    assert_eq!(steps.at(S), []);
    assert_eq!(steps.world.done(), ["free", "start 1"]);
    let first = steps.world.recorder(1);
    // Its own answer is that there is no footage yet.
    steps.save("no picture", S);
    assert_eq!(first.asked(), ["save no picture 30"]);
    first.records_since(2 * S);
    assert_eq!(steps.at(2 * S), [Records]);

    first.is_over(Over::Closed, None);
    assert_eq!(steps.at(10 * S), [Idle]);
    assert_eq!(steps.world.done(), ["sounds 1 gone", "over"]);
    steps.save("late", 15 * S);
    assert_eq!(steps.at(70 * S - 1), []);
    assert_eq!(first.asked(), ["save late 30"]);
    assert_eq!(steps.owner.shared.status().buffer.buffered_ms, 1_000);
    // Its minute is over, and it goes once its saves have ended.
    steps.at(70 * S);
    assert_eq!(first.asked(), ["stop"]);
    steps.save("too late", 80 * S);
    assert_eq!(
        steps.failed(),
        [("too late".to_owned(), FailedReason::NoFootage)]
    );
    assert_eq!(steps.owner.shared.status().buffer.buffered_ms, 0);
    first.tells(News::Stopped);
    steps.at(81 * S);
    assert_eq!(first.asked(), ["dropped"]);
}

/// A match of more than five minutes, and then the next window: which of the two gets a press.
#[test]
fn a_press_goes_to_what_is_recorded_now_unless_that_is_new_and_the_last_one_has_more() {
    let mut steps = Steps::recording();
    let first = steps.world.recorder(1);
    // Another window takes over.
    steps.world.inside().next = Some(2);
    steps.at(400 * S);
    assert_eq!(steps.world.done(), ["busy", "sounds 1 gone"]);
    assert_eq!(first.asked(), ["close"]);
    first.is_over(Over::Closed, Some(400 * S));
    steps.at(401 * S);
    assert_eq!(steps.world.done(), ["start 2"]);
    let second = steps.world.recorder(2);

    // Without a picture it gets none, also when the match has none of the seconds either.
    steps.save("a", 401 * S);
    steps.save("b", 440 * S);
    // The first one comes. A press can be from before it, and only be heard now.
    second.records_since(441 * S);
    steps.at(441 * S);
    steps.save("c", 441 * S - 1);
    assert_eq!(first.asked(), ["save a 30", "save b 30", "save c 30"]);
    steps.save("d", 441 * S);
    assert_eq!(second.asked(), ["save d 30"]);

    // It begins right after the match this time.
    second.records_since(402 * S);
    // Two seconds of it, and 27 of the match.
    steps.save("e", 404 * S);
    // Four of the last five seconds, and none of the match.
    steps.save_last(5, "f", 406 * S);
    // Five of each, and then a second more of the match.
    steps.save_last(12, "g", 407 * S);
    steps.save_last(13, "h", 407 * S);
    assert_eq!(first.asked(), ["save e 30", "save h 13"]);
    assert_eq!(second.asked(), ["save f 5", "save g 12"]);
    // Five minutes: from ten seconds on, the moment of the press counts more than the length.
    steps.save_last(300, "i", 412 * S - 1);
    steps.save_last(300, "j", 412 * S);
    steps.save_last(300, "k", 414 * S);
    assert_eq!(first.asked(), ["save i 300"]);
    assert_eq!(second.asked(), ["save j 300", "save k 300"]);
    // Both can be saving.
    assert_eq!(steps.owner.shared.status().saves_in_flight, 2);

    // The third one: only one is kept.
    steps.world.inside().next = Some(3);
    steps.at(420 * S);
    assert_eq!(first.asked(), ["stop"]);
    assert_eq!(second.asked(), ["close"]);
}

/// A match that was itself short has only what it recorded, however long ago it ended.
#[test]
fn a_press_counts_what_the_last_recording_really_has() {
    let mut steps = Steps::recording();
    let first = steps.world.recorder(1);
    first.is_over(Over::Closed, Some(3 * S));
    steps.at(3 * S);
    steps.world.inside().next = Some(2);
    steps.at(4 * S);
    let second = steps.world.recorder(2);
    second.records_since(5 * S);
    // One second, and two of the first.
    steps.save("a", 6 * S);
    assert_eq!(first.asked(), ["save a 30"]);
    // Three, and still two.
    steps.save("b", 8 * S);
    assert_eq!(first.asked(), [] as [&str; 0]);
    assert_eq!(second.asked(), ["save b 30"]);
}

/// The match's window closes, and then there is another one for a moment. However that ends, the
/// match can still be saved, until its own minute is over.
#[test]
fn a_window_that_was_there_for_a_moment_does_not_take_the_place_of_the_match() {
    let ends = ["closed", "replaced", "gave up", "a second", "nearly ten"];
    for how in ends {
        let mut steps = Steps::recording();
        let first = steps.world.recorder(1);
        first.is_over(Over::Closed, Some(20 * S));
        steps.at(20 * S);
        steps.world.inside().next = Some(2);
        steps.at(21 * S);
        let second = steps.world.recorder(2);
        let mut over_hns = 23 * S;
        match how {
            "closed" => second.is_over(Over::Closed, None),
            // By the match's game, which opens its window again.
            "replaced" => steps.world.inside().next = Some(3),
            "gave up" => second.is_over(Over::GaveUp, None),
            "a second" => {
                second.records_since(22 * S);
                second.is_over(Over::Closed, None);
            }
            _ => {
                second.records_since(22 * S);
                second.is_over(Over::Closed, None);
                over_hns = 32 * S - 1;
            }
        }
        steps.at(over_hns);
        steps.save("a", over_hns + S);
        assert_eq!(first.asked(), ["save a 30"], "{how}");
        // It ends, and what it is saving with it.
        let asked = second.asked();
        assert_eq!(asked.last().unwrap(), "stop", "{how}: {asked:?}");
        second.is().ended_hns = Some(over_hns);
        second.tells(News::Stopped);
        steps.at(80 * S - 1);
        assert_eq!(second.asked(), ["dropped"], "{how}");
        steps.save("b", 80 * S - 1);
        assert_eq!(first.asked(), ["save b 30"], "{how}");
        steps.at(80 * S);
        assert_eq!(first.asked(), ["stop"], "{how}");
    }
}

/// Ten seconds are enough to take the place of the longest match. With less, a recording takes the
/// place of one that isn't longer.
#[test]
fn ten_seconds_are_enough_to_be_kept() {
    let mut steps = Steps::new();
    let mut now_hns = 0;
    // For how many seconds each window is recorded, and the number of the one that is kept then.
    let windows = [
        (0, 1),
        (2, 2),
        (1, 2),
        (0, 2),
        (2, 5),
        (100, 6),
        (9, 6),
        (10, 8),
    ];
    for (number, (seconds, kept)) in (1..).zip(windows) {
        now_hns += 2 * S;
        steps.world.inside().next = Some(1);
        steps.at(now_hns);
        let recorder = steps.world.recorder(number);
        if seconds > 0 {
            recorder.records_since(now_hns);
        }
        now_hns += seconds * S;
        recorder.is_over(Over::Closed, Some(now_hns));
        steps.at(now_hns);
        let [_, is_kept] = steps.owner.shared.recorders();
        assert_eq!(is_kept.unwrap().number, kept, "after window {number}");
    }
}

/// One encoder session ends before the next begins, and a second lies between them.
#[test]
fn the_next_recording_waits_for_the_end_of_the_last_one() {
    let mut steps = Steps::recording();
    let first = steps.world.recorder(1);
    steps.world.inside().next = Some(2);
    steps.at(10 * S);
    steps.at(12 * S);
    first.is().ended_hns = Some(12 * S);
    steps.at(13 * S - 1);
    assert_eq!(steps.world.done(), ["busy", "sounds 1 gone"]);
    steps.at(13 * S);
    assert_eq!(steps.world.done(), ["start 2"]);

    // One that never ends isn't waited for.
    steps.world.recorder(2).records_since(14 * S);
    steps.world.inside().next = Some(3);
    steps.at(30 * S);
    steps.at(36 * S - 1);
    assert_eq!(steps.world.done(), ["busy", "sounds 2 gone"]);
    steps.at(36 * S);
    assert_eq!(steps.world.done(), ["start 3"]);
}

/// The same if the last one isn't kept. By the time its second is over it can already be gone.
#[test]
fn the_next_recording_waits_for_one_that_is_not_kept_too() {
    let mut steps = Steps::recording();
    steps.world.recorder(1).is_over(Over::Closed, Some(20 * S));
    steps.at(20 * S);
    steps.world.inside().next = Some(2);
    steps.at(21 * S);
    // Another window takes over before there is a picture of it.
    steps.world.inside().next = Some(3);
    steps.at(23 * S);
    steps.world.done();
    steps.at(25 * S);
    let second = steps.world.recorder(2);
    second.is().ended_hns = Some(25 * S);
    second.tells(News::Stopped);
    steps.at(26 * S - 1);
    assert_eq!(second.asked(), ["close", "stop", "dropped"]);
    assert_eq!(steps.world.done(), [] as [&str; 0]);
    steps.at(26 * S);
    assert_eq!(steps.world.done(), ["start 3"]);

    // One that never ends isn't waited for.
    steps.world.inside().next = Some(4);
    steps.at(30 * S);
    steps.at(36 * S - 1);
    assert_eq!(steps.world.done(), ["busy", "sounds 3 gone"]);
    steps.at(36 * S);
    assert_eq!(steps.world.done(), ["start 4"]);
}

#[test]
fn a_hold_reaches_the_recorder_at_once_and_nothing_is_chosen_during_one() {
    let mut steps = Steps::new();
    let hold = |steps: &Steps, why, on| steps.owner.shared.hold(why, on);
    // Before there is anything to record it makes no difference to the state.
    hold(&steps, Hold::Locked, true);
    steps.world.inside().next = Some(1);
    assert_eq!(steps.at(0), []);
    assert_eq!(steps.world.done(), ["rest"]);
    let status = steps.owner.shared.status();
    assert!(status.session_locked && status.display_on);
    hold(&steps, Hold::Locked, false);
    steps.at(S);
    assert_eq!(steps.world.done(), ["free", "start 1"]);

    let first = steps.world.recorder(1);
    hold(&steps, Hold::DisplayOff, true);
    hold(&steps, Hold::DisplayOff, false);
    let asked = ["hold DisplayOff true", "hold DisplayOff false"];
    assert_eq!(first.asked(), asked);
}

/// The hold comes while the recorder is starting, when nobody can tell it yet.
#[test]
fn a_new_recorder_hears_of_a_hold_that_it_missed() {
    let steps = Steps::new();
    let shared = Arc::clone(&steps.owner.shared);
    let tell = Arc::clone(&shared.tell);
    let started = steps.world.clone().start(&1, tell).unwrap();
    shared.hold(Hold::Locked, true);
    shared.put_in(Numbered {
        number: 1,
        recorder: started.recording,
        over_hns: None,
    });
    let first = steps.world.recorder(1);
    assert_eq!(first.asked(), ["hold Locked true", "hold DisplayOff false"]);
}

#[test]
fn a_long_hold_closes_the_sources_of_sound_until_it_ends() {
    let mut steps = Steps::recording();
    let hold = |steps: &Steps, now_hns, why, on| {
        NOW.set(now_hns);
        steps.owner.shared.hold(why, on);
    };
    hold(&steps, 10 * S, Hold::Locked, true);
    steps.at(15 * S);
    // The second reason doesn't start it anew.
    hold(&steps, 15 * S, Hold::DisplayOff, true);
    steps.at(20 * S - 1);
    assert!(!steps.world.done().iter().any(|what| what != "rest"));
    steps.at(20 * S);
    steps.at(21 * S);
    assert_eq!(steps.world.done(), ["rest", "sounds 1 closed", "rest"]);
    hold(&steps, 30 * S, Hold::DisplayOff, false);
    steps.at(30 * S);
    assert_eq!(steps.world.done(), ["rest"]);
    hold(&steps, 31 * S, Hold::Locked, false);
    steps.at(31 * S);
    steps.at(32 * S);
    assert_eq!(steps.world.done(), ["sounds 1 open"]);

    // A short one leaves them open, and each hold has its own ten seconds.
    hold(&steps, 40 * S, Hold::Locked, true);
    steps.at(49 * S);
    hold(&steps, 49 * S, Hold::Locked, false);
    hold(&steps, 49 * S, Hold::Locked, true);
    steps.at(51 * S);
    assert_eq!(steps.world.done(), ["rest", "rest"]);
}

#[test]
fn what_cannot_start_is_tried_again_after_growing_pauses_until_it_is_gone() {
    let mut steps = Steps::new();
    steps.world.inside().next = Some(1);
    steps.world.inside().refuses = Some(Refused::Device("no card".to_owned()));
    assert_eq!(steps.at(0), [Failed]);
    let mut tries = vec![0];
    steps.world.done();
    for half in 1..60 {
        assert_eq!(steps.at(half * S / 2), []);
        if steps.world.done() == ["start 1"] {
            tries.push(half / 2);
        }
    }
    assert_eq!(tries, [0, 1, 3, 7, 15]);
    // On hold it isn't tried, and that is what the state says.
    steps.owner.shared.hold(Hold::Locked, true);
    assert_eq!(steps.at(40 * S), [Paused]);
    steps.owner.shared.hold(Hold::Locked, false);
    assert_eq!(steps.at(41 * S), [Failed]);
    assert_eq!(steps.world.done(), ["rest", "start 1"]);
    // Its window closes.
    steps.world.inside().refuses = Some(Refused::Gone("no window".to_owned()));
    assert_eq!(steps.at(200 * S), [Idle]);
    assert_eq!(steps.world.done(), ["start 1", "over"]);
    assert_eq!(steps.at(300 * S), []);
    assert_eq!(steps.world.done(), [] as [&str; 0]);
    // The next one doesn't wait, and starts its pauses anew.
    steps.world.inside().refuses = Some(Refused::Other("no idea".to_owned()));
    steps.world.inside().next = Some(2);
    assert_eq!(steps.at(301 * S), [Failed]);
    steps.world.inside().refuses = None;
    assert_eq!(steps.at(302 * S), [Idle]);
    assert_eq!(steps.world.done(), ["free", "start 2", "start 2"]);
}

/// The card or the encoder has failed too often.
#[test]
fn what_failed_too_often_waits_for_another_window_or_its_own_end() {
    let mut steps = Steps::recording();
    let first = steps.world.recorder(1);
    first.is_over(Over::GaveUp, Some(9 * S));
    assert_eq!(steps.at(9 * S), [Failed]);
    assert_eq!(steps.world.done(), ["sounds 1 gone"]);
    // What was there before can be saved, for its minute.
    steps.save("a", 20 * S);
    assert_eq!(first.asked(), ["save a 30"]);
    assert_eq!(steps.at(69 * S), []);
    assert_eq!(first.asked(), ["stop"]);
    // Nothing is tried again while its window is there.
    assert_eq!(steps.at(500 * S), []);
    assert_eq!(steps.world.done(), [] as [&str; 0]);
    steps.world.inside().gone = vec![1];
    assert_eq!(steps.at(501 * S), [Idle]);
    assert_eq!(steps.world.done(), ["over"]);

    let mut steps = Steps::recording();
    let first = steps.world.recorder(1);
    first.is_over(Over::GaveUp, Some(9 * S));
    steps.at(9 * S);
    steps.world.inside().next = Some(2);
    steps.at(10 * S);
    assert_eq!(steps.world.done(), ["sounds 1 gone", "busy", "start 2"]);
    steps.world.recorder(2).records_since(11 * S);
    assert_eq!(steps.at(11 * S), [Records]);
}

/// A recorder's thread that broke down: the window is there, so another one takes over.
#[test]
fn a_recorder_that_stops_by_itself_is_replaced() {
    let mut steps = Steps::recording();
    steps.world.recorder(1).tells(News::Stopped);
    assert_eq!(steps.at(10 * S), [Failed]);
    assert_eq!(steps.world.recorder(1).asked(), ["dropped"]);
    steps.at(11 * S);
    assert_eq!(steps.world.done(), ["sounds 1 gone", "start 1"]);
    // A kept one is only gone.
    steps.world.recorder(2).records_since(12 * S);
    steps.world.recorder(2).is_over(Over::Closed, Some(13 * S));
    steps.at(13 * S);
    steps.world.recorder(2).tells(News::Stopped);
    assert_eq!(steps.at(14 * S), [] as [EngineState; 0]);
    steps.save("a", 14 * S);
    assert_eq!(steps.failed().len(), 1);
}

/// A clock that all threads share.
fn real_hns() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let since = START.get_or_init(Instant::now).elapsed();
    i64::try_from(since.as_nanos() / 100).unwrap()
}

/// A whole follower, with `first`.
fn follow(world: &World, first: Option<u32>) -> (Result<Follower, Refused>, Receiver<News>) {
    let (tell, news) = mpsc::channel();
    let tell = Mutex::new(tell);
    let tell = Arc::new(move |news| {
        let _ = tell.lock().unwrap().send(news);
    });
    let follower = Follower::start(world.clone(), first, 30, real_hns, tell);
    (follower, news)
}

fn until_stopped(news: &Receiver<News>) {
    while news.recv_timeout(LIMIT).unwrap() != News::Stopped {}
}

fn until_asked(recorder: &Seen, what: &str) {
    let began = Instant::now();
    while !recorder.asked().iter().any(|asked| asked == what) {
        assert!(began.elapsed() < LIMIT, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn it_has_stopped_when_all_its_recorders_have() {
    let world = World::default();
    let (follower, news) = follow(&world, Some(1));
    let follower = follower.unwrap();
    let first = world.recorder(1);
    first.is_over(Over::Closed, Some(0));
    world.inside().next = Some(2);
    let began = Instant::now();
    while world.inside().recorders.len() < 2 {
        assert!(began.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(1));
    }
    let second = world.recorder(2);
    follower.stop();
    until_asked(&first, "stop");
    until_asked(&second, "stop");
    // What comes now has no recorder any more, and still gets its end.
    follower.save("late".to_owned(), 30, real_hns());
    second.tells(News::Stopped);
    let mut failed = false;
    while let Ok(told) = news.recv_timeout(Duration::from_millis(50)) {
        assert_ne!(told, News::Stopped);
        failed |= matches!(told, News::Failed(_));
    }
    assert!(failed);
    first.tells(News::Stopped);
    until_stopped(&news);
    assert_eq!(follower.exit_code(), None);
    drop(follower);
    // Nothing comes after that.
    assert!(news.try_recv().is_err());
}

#[test]
fn a_program_for_one_window_ends_if_that_never_works() {
    // Not there, or the card can't be used: the program doesn't even start.
    let world = World::default();
    let refused = Refused::Gone("the window isn't there".to_owned());
    world.inside().refuses = Some(refused.clone());
    let (follower, _news) = follow(&world, Some(1));
    assert_eq!(follower.err(), Some(refused));

    // It starts, and gives up before there was a picture.
    let world = World::default();
    let (follower, news) = follow(&world, Some(1));
    let first = world.recorder(1);
    first.is_over(Over::GaveUp, Some(0));
    until_asked(&first, "stop");
    first.tells(News::Stopped);
    until_stopped(&news);
    assert_eq!(follower.unwrap().exit_code(), Some(exit::DEVICE));

    // It had worked: that stays a state, and the program goes on.
    let world = World::default();
    let (follower, news) = follow(&world, Some(1));
    let first = world.recorder(1);
    first.records_since(0);
    first.is_over(Over::GaveUp, Some(0));
    let follower = follower.unwrap();
    loop {
        match news.recv_timeout(LIMIT).unwrap() {
            News::Status(status) if status.state == Failed => break,
            News::Stopped => panic!("it stopped"),
            _ => {}
        }
    }
    assert_eq!(follower.exit_code(), None);
    // Its thread has broken down: nothing can be done about that but to start again.
    first.tells(News::Stopped);
}

#[test]
fn the_exit_codes_are_those_of_the_usage_text() {
    let why = String::new;
    assert_eq!(Refused::Gone(why()).code(), exit::TARGET);
    assert_eq!(Refused::Device(why()).code(), exit::DEVICE);
    assert_eq!(Refused::Other(why()).code(), exit::FAILED);
}
