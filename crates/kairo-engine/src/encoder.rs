// SPDX-License-Identifier: GPL-3.0-or-later
//! The encoder's thread, one for each encoder session: from pictures to packets.
//!
//! **The video thread never waits for it.** It puts every tick into a line that has places for
//! three pictures. A tick that shows the last picture again needs no place: the picture at the end
//! of the line is then for one tick more. The same happens to a tick whose own picture finds no
//! place, or can't be drawn since the encoder has all pictures of its pool. So each tick gets its
//! packet, also from an encoder that is slow for a moment.
//!
//! **Two seconds of ticks can wait.** An encoder that is further behind than that has stopped or is
//! too slow for good, and the ticks after that are left out. Otherwise it would go on for minutes
//! with old pictures, and a save, which waits 3 seconds at most, would never see the new ones.
//!
//! **An encoder that hangs can't be ended.** Dropping its [`Session`] gives it up: the thread is left
//! behind with the encoder and a reference to the device. It holds no lock and no place, and it
//! can't reach the store any more, so its packets go nowhere should it wake up, and then it ends.
//! Meanwhile the next session can start. One exception: FFmpeg opens AMD's encoder under a lock for
//! the whole process (`avcodec.c`), so while one hangs in there, no other of AMD's opens.

#[cfg(any(windows, test))]
use std::collections::VecDeque;

/// Places for pictures that wait for the encoder (docs/milestones/M3.md, "Threads").
pub const PLACES: usize = 3;

/// The pictures that wait for the encoder, each with the ticks that show it.
#[cfg(any(windows, test))]
struct Line<F> {
    waiting: VecDeque<Waiting<F>>,
    /// The most ticks that can wait.
    most_ticks: i64,
}

/// A picture for `ticks` ticks, from `tick` on.
#[cfg(any(windows, test))]
struct Waiting<F> {
    picture: F,
    tick: i64,
    ticks: i64,
}

#[cfg(any(windows, test))]
impl<F> Line<F> {
    fn new(most_ticks: i64) -> Line<F> {
        Line {
            waiting: VecDeque::with_capacity(PLACES),
            most_ticks,
        }
    }

    /// Whether a new picture can join.
    fn has_room(&self) -> bool {
        self.waiting.len() < PLACES && self.ticks() < self.most_ticks
    }

    /// `tick` shows `picture`: a `new` one, or the last one again. Returns whether it went in.
    fn put(&mut self, tick: i64, picture: F, new: bool) -> bool {
        if self.ticks() >= self.most_ticks {
            return false;
        }
        let room = self.has_room();
        match self.waiting.back_mut() {
            Some(last) if !new && last.tick + last.ticks == tick => last.ticks += 1,
            _ if room => self.waiting.push_back(Waiting {
                picture,
                tick,
                ticks: 1,
            }),
            _ => return false,
        }
        true
    }

    /// Takes the next tick out, with its picture as `again` makes it: it may be for more ticks.
    fn take(&mut self, again: impl FnOnce(&F) -> F) -> Option<(i64, F)> {
        let first = self.waiting.front_mut()?;
        let next = (first.tick, again(&first.picture));
        first.tick += 1;
        first.ticks -= 1;
        if first.ticks == 0 {
            self.waiting.pop_front();
        }
        Some(next)
    }

    /// How many ticks wait.
    fn ticks(&self) -> i64 {
        self.waiting.iter().map(|waiting| waiting.ticks).sum()
    }
}

#[cfg(windows)]
pub use session::{Encode, OpenEncoder, open_encoder};
#[cfg(windows)]
pub(crate) use session::{Job, Session, Thread, lock};

#[cfg(windows)]
mod session {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use kairo_core::ring::HOLE_SECONDS;
    use kairo_core::timeline;
    use kairo_encode::hw::{Frame, FramePool};
    use kairo_encode::packet::{Params, Pkt};
    use kairo_encode::settings::VideoSettings;
    use kairo_encode::video::{VideoEncoder, open_video};
    use kairo_gpu::Gpu;
    use kairo_gpu::lock::GpuLock;

    use super::Line;
    use crate::parts::Store;
    use crate::video::Counts;

    /// What the encoder's thread needs of an encoder: [`VideoEncoder`], or a test's own.
    pub trait Encode {
        /// Encodes `frame` at `tick`, and adds the packets that are ready to `out`.
        fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String>;

        /// Adds the packets that are still missing to `out`. No picture comes after that.
        fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String>;

        /// How the stream is encoded, once there is a packet.
        fn params(&self) -> Option<Params>;

        /// How many pictures went in and never came out.
        fn left_out(&self) -> usize;
    }

    impl Encode for VideoEncoder {
        fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
            VideoEncoder::encode(self, frame, tick, out)
        }

        fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
            VideoEncoder::finish(self, out)
        }

        fn params(&self) -> Option<Params> {
            VideoEncoder::params(self)
        }

        fn left_out(&self) -> usize {
            VideoEncoder::left_out(self)
        }
    }

    /// Opens an encoder session, on the thread that will use it. It may be called again while an
    /// earlier call still hangs.
    pub type OpenEncoder = Arc<
        dyn Fn(&Gpu, &Arc<GpuLock>, &VideoSettings) -> Result<(FramePool, Box<dyn Encode>), String>
            + Send
            + Sync,
    >;

    /// The real one: [`open_video`].
    pub fn open_encoder() -> OpenEncoder {
        Arc::new(|gpu, lock, settings| {
            let (pool, encoder) = open_video(gpu, lock, settings)?;
            Ok((pool, Box::new(encoder)))
        })
    }

    /// What all encoder sessions of a recording have in common.
    #[derive(Clone)]
    pub(crate) struct Job {
        /// The graphics card.
        pub(crate) gpu: Gpu,
        /// The lock around its context.
        pub(crate) lock: Arc<GpuLock>,
        /// The settings of the encoder.
        pub(crate) video: VideoSettings,
        /// When tick 0 is: QPC time in 100 ns.
        pub(crate) start_hns: i64,
        /// What opens the encoder.
        pub(crate) open: OpenEncoder,
        /// The clock: QPC time in 100 ns.
        pub(crate) now_hns: fn() -> i64,
        /// The recording's numbers. Held only to change them.
        pub(crate) counts: Arc<Mutex<Counts>>,
    }

    /// An encoder session, as the video thread has it. Dropping it gives the session up, at once and
    /// whatever its thread is doing.
    pub(crate) struct Session {
        link: Arc<Link>,
        thread: Thread,
        /// The encoder's pictures, once it is open.
        pool: Option<FramePool>,
    }

    /// What the video thread and the encoder's thread share.
    struct Link {
        /// Held only to look, to put something in or to take it out.
        state: Mutex<State>,
        /// Tells the encoder's thread that `state` has changed.
        changed: Condvar,
        /// Where the packets go; nowhere once the session is given up. Held while packets are handed
        /// over, so that not one comes after that.
        store: Mutex<Option<Arc<dyn Store>>>,
    }

    struct State {
        line: Line<Frame>,
        /// The encoder's pictures, on their way to the video thread.
        pool: Option<FramePool>,
        /// No more pictures come.
        closed: bool,
        /// Why the encoder can't go on.
        failed: Option<String>,
    }

    impl Session {
        /// Starts a session. It doesn't wait until the encoder is open: [`Session::take`] gives no
        /// picture until then.
        pub(crate) fn start(
            job: &Job,
            epoch: u32,
            store: Arc<dyn Store>,
        ) -> Result<Session, String> {
            let link = Arc::new(Link {
                state: Mutex::new(State {
                    line: Line::new(HOLE_SECONDS * job.video.rate.hz()),
                    pool: None,
                    closed: false,
                    failed: None,
                }),
                changed: Condvar::new(),
                store: Mutex::new(Some(store)),
            });
            let mut worker = Worker {
                link: Arc::clone(&link),
                job: job.clone(),
                epoch,
                begun: false,
                left_out: 0,
            };
            let thread = Thread::start("encoder", move || {
                let ended = catch_unwind(AssertUnwindSafe(|| worker.run()));
                let ended = ended.unwrap_or_else(|_| Err("a bug in the encoder's thread".into()));
                lock(&worker.link.state).failed = ended.err();
            })?;
            lock(&job.counts).epoch = epoch;
            Ok(Session {
                link,
                thread,
                pool: None,
            })
        }

        /// Why the encoder can't go on, if it can't.
        pub(crate) fn failed(&self) -> Option<String> {
            lock(&self.link.state).failed.clone()
        }

        /// A picture to draw the next new one into. None while the encoder is opening, and while no
        /// place is free. An error if the pool has none to give.
        pub(crate) fn take(&mut self) -> Result<Option<Frame>, String> {
            let (room, pool) = {
                let mut state = lock(&self.link.state);
                (state.line.has_room(), state.pool.take())
            };
            if pool.is_some() {
                self.pool = pool;
            }
            match &self.pool {
                Some(pool) if room => pool.take().map(Some),
                _ => Ok(None),
            }
        }

        /// `tick` shows `picture`: a `new` one, which [`Session::take`] gave, or the last one again.
        /// Returns how many pictures wait now, or none if the tick is left out.
        pub(crate) fn put(&self, tick: i64, picture: Frame, new: bool) -> Option<usize> {
            let mut state = lock(&self.link.state);
            let went_in = state.line.put(tick, picture, new);
            let waiting = state.line.waiting.len();
            drop(state);
            self.link.changed.notify_one();
            went_in.then_some(waiting)
        }

        /// Ends the session: waits until its last packet is in the store, but at most `limit`. After
        /// that it is given up.
        pub(crate) fn finish(self, limit: Duration) {
            lock(&self.link.state).closed = true;
            self.link.changed.notify_one();
            self.thread.wait(limit);
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // In this order: the thread may be on its way from the encoder to the store.
            let store = lock(&self.link.store).take();
            let mut state = lock(&self.link.state);
            state.closed = true;
            let pictures = std::mem::take(&mut state.line.waiting);
            drop(state);
            self.link.changed.notify_one();
            drop((pictures, store));
        }
    }

    impl Link {
        /// Waits for the next tick and its picture. None: no more will come. Whoever has the
        /// [`Session`] ends this wait at the latest by dropping it.
        fn next(&self) -> Option<(i64, Frame)> {
            let mut state = lock(&self.state);
            loop {
                if let Some(next) = state.line.take(Frame::again) {
                    return Some(next);
                }
                if state.closed {
                    return None;
                }
                let changed = self.changed.wait(state);
                state = changed.unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// The encoder's thread. It holds no lock while it is in the encoder, which may hang.
    struct Worker {
        link: Arc<Link>,
        job: Job,
        epoch: u32,
        /// The store knows this epoch.
        begun: bool,
        /// How many of the pictures that the encoder left out are in the recording's numbers.
        left_out: usize,
    }

    impl Worker {
        fn run(&mut self) -> Result<(), String> {
            let job = &self.job;
            let (pool, mut encoder) = (job.open)(&job.gpu, &job.lock, &job.video)?;
            lock(&self.link.state).pool = Some(pool);
            let mut packets = Vec::new();
            while let Some((tick, picture)) = self.link.next() {
                let encoded = encoder.encode(picture, tick, &mut packets);
                // It may have given some before it failed.
                self.hand_over(&*encoder, &mut packets)?;
                encoded?;
            }
            if self.job.gpu.lost().is_some() {
                // This might never return, and what it would free is lost with the card.
                return Ok(());
            }
            // Also after it was given up: AMD's encoder would keep its last pictures for good
            // (`VideoEncoder::finish`).
            let finished = encoder.finish(&mut packets);
            self.hand_over(&*encoder, &mut packets)?;
            finished
        }

        /// Gives the packets to the store, the epoch's parameters before the first one, and counts
        /// what the encoder left out.
        fn hand_over(&mut self, encoder: &dyn Encode, out: &mut Vec<Pkt>) -> Result<(), String> {
            let store = lock(&self.link.store);
            let Some(store) = &*store else {
                out.clear();
                return Ok(());
            };
            for packet in out.drain(..) {
                if !self.begun {
                    let params = encoder.params();
                    let params = params.ok_or("the encoder's first packet has no parameters")?;
                    store.begin(self.epoch, params);
                    self.begun = true;
                }
                let tick = packet.pts;
                store.picture(self.epoch, packet);
                let due_hns = timeline::deadline_hns(tick, self.job.start_hns, self.job.video.rate);
                let now_hns = (self.job.now_hns)();
                lock(&self.job.counts).packet(tick, due_hns, now_hns);
            }
            let left_out = encoder.left_out();
            if left_out > self.left_out {
                lock(&self.job.counts).skipped += (left_out - self.left_out) as u64;
                self.left_out = left_out;
            }
            Ok(())
        }
    }

    /// A thread that is waited for with a limit, since a driver may hang in it.
    pub(crate) struct Thread {
        handle: JoinHandle<()>,
        /// Nothing comes through it. It closes when the thread has nothing left to do. The lock is
        /// only there so that several threads can have the [`crate::video::Video`].
        running: Mutex<Receiver<()>>,
    }

    impl Thread {
        pub(crate) fn start(
            name: &str,
            run: impl FnOnce() + Send + 'static,
        ) -> Result<Thread, String> {
            let (alive, running) = channel();
            let thread = thread::Builder::new().name(name.to_owned());
            let handle = thread.spawn(move || {
                let _alive: Sender<()> = alive;
                run();
            });
            Ok(Thread {
                handle: handle.map_err(|e| format!("couldn't start the {name} thread: {e}"))?,
                running: Mutex::new(running),
            })
        }

        /// Ends its [`thread::park`], this one or the next.
        pub(crate) fn unpark(&self) {
            self.handle.thread().unpark();
        }

        /// Waits until it has nothing left to do, but at most `limit`. After that it is left behind.
        pub(crate) fn wait(&self, limit: Duration) {
            // It isn't joined: what drivers do when a thread of theirs ends has no limit.
            let _ = lock(&self.running).recv_timeout(limit);
        }
    }

    /// Takes a lock that nobody holds for long. What a panic leaves in ours is still right.
    pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes everything that waits: each tick with its picture, which is a number here.
    fn rest(line: &mut Line<u32>) -> Vec<(i64, u32)> {
        std::iter::from_fn(|| line.take(|picture| *picture)).collect()
    }

    #[test]
    fn a_tick_whose_picture_finds_no_place_shows_the_one_before() {
        let mut line = Line::new(120);
        for (tick, picture) in [(7, 1), (8, 2), (9, 3)] {
            assert!(line.has_room());
            assert!(line.put(tick, picture, true));
        }
        assert!(!line.has_room());
        // Picture 4 was never drawn, so picture 3 is the last one.
        assert!(line.put(10, 3, false));
        assert_eq!(line.take(|picture| *picture), Some((7, 1)));
        assert!(line.has_room());
        assert!(line.put(11, 5, true));
        assert_eq!(rest(&mut line), [(8, 2), (9, 3), (10, 3), (11, 5)]);
        assert_eq!(line.take(|picture| *picture), None);
    }

    #[test]
    fn the_last_picture_again_needs_no_place() {
        let mut line = Line::new(120);
        for tick in 0..50 {
            assert!(line.put(tick, 1, tick == 0));
        }
        assert_eq!(line.waiting.len(), 1);
        // The encoder has taken all of them, so there is nothing to add the next one to.
        assert_eq!(rest(&mut line).len(), 50);
        assert!(line.put(50, 1, false));
        assert_eq!(rest(&mut line), [(50, 1)]);
    }

    /// An encoder that stands still, and then goes on.
    #[test]
    fn at_most_so_many_ticks_wait_and_the_next_one_is_no_repeat_of_a_picture_before_the_hole() {
        let mut line = Line::new(120);
        let went_in = (0..500).filter(|&tick| line.put(tick, 1, tick == 0));
        assert!(went_in.eq(0..120));
        // Not even a new picture, although two places are free.
        assert!(!line.has_room());
        assert_eq!(line.take(|picture| *picture), Some((0, 1)));
        // With a place of its own, so that ticks 120 to 499 stay left out.
        assert!(line.put(500, 1, false));
        assert_eq!(line.waiting.len(), 2);
        let ticks = rest(&mut line).into_iter().map(|(tick, _)| tick);
        assert!(ticks.eq((1..120).chain([500])));
    }

    /// Whatever the two threads do in which order: each tick that went in comes out once, in order,
    /// with the last picture that had been drawn by then.
    #[test]
    fn every_tick_comes_out_once_with_its_picture() {
        let mut random = 1_u32;
        let mut below = |n: u32| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 16) % n
        };
        let (mut filled, mut left_out) = (0, 0);
        for round in 0..200 {
            let mut line = Line::new(40);
            let (mut due, mut out, mut drawn) = (Vec::new(), Vec::new(), 0);
            for tick in 0..300 {
                // From an encoder that keeps up to one that is far behind.
                if below(200) < round {
                    out.extend(line.take(|picture| *picture));
                }
                let comes = below(3) > 0;
                let new = comes && line.has_room();
                drawn += u32::from(new);
                filled += u32::from(comes && !new);
                if line.put(tick, drawn, new) {
                    due.push((tick, drawn));
                } else {
                    assert!(!new);
                    left_out += 1;
                }
                assert!(line.waiting.len() <= PLACES && line.ticks() <= 40);
            }
            out.extend(rest(&mut line));
            assert_eq!(out, due);
        }
        // Both happened, or this test would show nothing.
        assert!(filled > 1_000 && left_out > 1_000, "{filled}, {left_out}");
    }

    /// Two sessions with Windows' own encoder, of which the first hangs. PR 14 needs the second one to
    /// work all the same.
    #[cfg(windows)]
    mod hanging {
        use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
        use std::sync::{Arc, Mutex};
        use std::thread;
        use std::time::{Duration, Instant};

        use kairo_core::timeline::FrameRate;
        use kairo_encode::hw::Frame;
        use kairo_encode::packet::{Params, Pkt};
        use kairo_encode::settings::{Encoder, Frames, VideoSettings};
        use kairo_gpu::Gpu;
        use kairo_gpu::lock::GpuLock;
        use kairo_window::platform::now_hns;

        use super::super::*;
        use crate::parts::Store;
        use crate::video::Counts;

        const LIMIT: Duration = Duration::from_secs(20);

        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Where {
            Opening,
            Encoding,
            Ending,
        }

        /// Windows' encoder, which hangs at one place until the test lets it go on.
        struct Hangs {
            encoder: Box<dyn Encode>,
            at: Where,
            hang: Hang,
        }

        struct Hang {
            begins: Sender<()>,
            ends: Receiver<()>,
        }

        impl Hang {
            fn here(&self) {
                self.begins.send(()).unwrap();
                self.ends.recv_timeout(LIMIT).unwrap();
            }
        }

        impl Encode for Hangs {
            fn encode(
                &mut self,
                frame: Frame,
                tick: i64,
                out: &mut Vec<Pkt>,
            ) -> Result<(), String> {
                self.encoder.encode(frame, tick, out)?;
                // By now it has given some packets, and has some more to give.
                if self.at == Where::Encoding && tick == 20 {
                    self.hang.here();
                }
                Ok(())
            }

            fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
                if self.at == Where::Ending {
                    self.hang.here();
                }
                self.encoder.finish(out)
            }

            fn params(&self) -> Option<Params> {
                self.encoder.params()
            }

            fn left_out(&self) -> usize {
                self.encoder.left_out()
            }
        }

        /// The epoch and the tick of each packet that came, and when each epoch began.
        #[derive(Default)]
        struct Came(Mutex<Vec<(u32, i64)>>, Mutex<Vec<Instant>>);

        impl Store for Came {
            fn begin(&self, _: u32, _: Params) {
                lock(&self.1).push(Instant::now());
            }

            fn picture(&self, epoch: u32, packet: Pkt) {
                lock(&self.0).push((epoch, packet.pts));
            }

            fn sound(&self, _: usize, _: Pkt) {}
        }

        /// Gives `session` a picture for each of these ticks, as fast as it takes them.
        fn feed(session: &mut Session, ticks: std::ops::Range<i64>) {
            let began = Instant::now();
            for tick in ticks {
                let picture = loop {
                    assert_eq!(session.failed(), None);
                    match session.take().unwrap() {
                        Some(picture) => break picture,
                        None => thread::sleep(Duration::from_millis(1)),
                    }
                    assert!(began.elapsed() < LIMIT, "tick {tick}");
                };
                assert!(session.put(tick, picture, true).is_some());
            }
        }

        #[test]
        fn the_next_session_works_while_the_last_one_hangs_and_nothing_comes_from_that_any_more() {
            for at in [Where::Opening, Where::Encoding, Where::Ending] {
                let (begins, began) = channel();
                let (let_go, ends) = channel();
                let hang = Mutex::new(Some(Hang { begins, ends }));
                let open: OpenEncoder = Arc::new(move |gpu, gpu_lock, settings| {
                    // Only the first session gets it.
                    let hang = lock(&hang).take();
                    if let (Some(hang), Where::Opening) = (&hang, at) {
                        hang.here();
                    }
                    let (pool, encoder) = open_encoder()(gpu, gpu_lock, settings)?;
                    Ok(match hang {
                        Some(hang) => (pool, Box::new(Hangs { encoder, at, hang })),
                        None => (pool, encoder),
                    })
                });
                let job = Job {
                    gpu: Gpu::software().unwrap(),
                    lock: GpuLock::new(),
                    video: VideoSettings {
                        encoder: Encoder::MediaFoundation,
                        frames: Frames::Memory,
                        size: (320, 180),
                        rate: FrameRate::Fps60,
                        bit_rate: 1_000_000,
                        peak: 1_500_000,
                    },
                    start_hns: now_hns(),
                    open,
                    now_hns,
                    counts: Arc::new(Mutex::new(Counts::default())),
                };
                let came = Arc::new(Came::default());
                let store = || Arc::clone(&came) as Arc<dyn Store>;

                let mut hung = Session::start(&job, 0, store()).unwrap();
                if at != Where::Opening {
                    feed(&mut hung, 0..21);
                }
                let given_up = if at == Where::Ending {
                    let asked = Instant::now();
                    hung.finish(Duration::from_millis(300));
                    asked.elapsed()
                } else {
                    began.recv_timeout(LIMIT).unwrap();
                    let asked = Instant::now();
                    drop(hung);
                    asked.elapsed()
                };
                assert!(given_up < Duration::from_millis(500), "{given_up:?}");
                let before = lock(&came.0).clone();
                assert!(before.iter().all(|&(epoch, tick)| epoch == 0 && tick < 21));
                assert_eq!(before.is_empty(), at == Where::Opening);

                let started = Instant::now();
                let mut next = Session::start(&job, 1, store()).unwrap();
                feed(&mut next, 50..110);
                next.finish(LIMIT);
                let begun = lock(&came.1).last().map(|begun| *begun - started);
                eprintln!(
                    "NUMBERS hangs while {at:?}: the next session's first packet took {begun:?}, \
                     all 60 {:?}",
                    started.elapsed()
                );
                let after = lock(&came.0).split_off(before.len());
                assert!(after.into_iter().eq((50..110).map(|tick| (1, tick))));

                // The first one wakes up, and ends by itself without a word.
                let_go.send(()).unwrap();
                drop(let_go);
                assert_eq!(
                    began.recv_timeout(LIMIT).ok(),
                    (at == Where::Ending).then_some(())
                );
                let gone = began.recv_timeout(LIMIT);
                assert_eq!(gone, Err(RecvTimeoutError::Disconnected));
                assert_eq!(*lock(&came.0), before);
                assert_eq!(lock(&job.counts).epoch, 1);
            }
        }
    }
}
