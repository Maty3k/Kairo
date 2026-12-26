// SPDX-License-Identifier: GPL-3.0-or-later
//! The video thread: from the capture to one picture for every tick, as NV12
//! (docs/research/15-implementation-cookbook.md §2.2; docs/milestones/M3.md, "Threads").
//!
//! **What a tick shows:** the newest picture that had come by the tick's time. So all ticks before
//! a picture's arrival run first, without it, also when the thread was busy and gets to both late.
//! `kairo_core::trace::replay` goes by the same rule. A tick without a new picture shows the last
//! one again, which is drawn once only. The thread sleeps until the next tick or picture.
//!
//! **Ticks without a packet.** Until the first picture is there and the encoder is open, there is
//! nothing to show, so a recording begins with the tick after that. When this thread is more than a
//! second late, it leaves out all ticks until the present one: the PC was asleep or too busy, and
//! the last picture says nothing about that time. What the encoder does when it is behind is in
//! [`crate::encoder`].
//!
//! **Epochs and holds.** Ticks count from one moment through all of them. On hold the capture is
//! closed, and the encoder stays open with nothing to do. After it the pictures are opened again,
//! and the ticks go on at the present one, so there is a hole, at which the ring starts a new
//! segment (`kairo_core::ring`). A clip can begin there at the next keyframe, up to a second later:
//! `VideoEncoder` can't be asked for one.
//!
//! **Sleep.** A hold comes just before it and ends just after it, and this thread may not run in
//! between, although the clock goes on for hours. So a hold counts from the moment when it was
//! ordered, and is remembered until this thread has seen it.
//!
//! **HDR pictures** become SDR ones in the converter, which has to know how bright the monitor is.
//! Asking Windows for that takes too long for this thread, so whoever records does it, as long as
//! [`Told::Hdr`] says that such pictures come, and gives the answers to [`Video::set_hdr_levels`].
//! They hold from the next new picture on. One that stands still isn't drawn again.
//!
//! **Pictures that can't be converted** leave their ticks without a packet, as on hold, and so the
//! footage from before can still be saved. Each new picture is tried once, and [`Told::Unusable`]
//! is told once.

#[cfg(any(windows, test))]
use kairo_capture::mailbox::Stamp;
#[cfg(any(windows, test))]
use kairo_capture::slots::Shape;
#[cfg(any(windows, test))]
use kairo_core::pacer::{Frame, Pacer, SLOTS_NEEDED, Tick};
#[cfg(any(windows, test))]
use kairo_core::timeline::{self, FrameRate, HNS_PER_SECOND};

/// How late a tick can be, in 100 ns. This much is made up for with the last picture.
#[cfg(any(windows, test))]
const MOST_LATE_HNS: i64 = HNS_PER_SECOND;

/// Which picture each tick shows, from the opening of the pictures on.
#[cfg(any(windows, test))]
struct Pace {
    pacer: Pacer,
    start_hns: i64,
    /// The shape of each picture that a tick may still show, by its slot.
    shapes: Vec<(u32, Shape)>,
}

#[cfg(any(windows, test))]
impl Pace {
    /// Its first tick is the next one at `now_hns`. Tick 0 is at `start_hns`.
    fn new(rate: FrameRate, start_hns: i64, now_hns: i64) -> Pace {
        let first = timeline::tick_at_or_after(now_hns, start_hns, rate).max(0);
        Pace {
            pacer: Pacer::new(rate, start_hns, first),
            start_hns,
            shapes: Vec::with_capacity(SLOTS_NEEDED),
        }
    }

    /// The next tick.
    fn next(&self) -> i64 {
        self.pacer.next_tick()
    }

    /// When the next tick is due.
    fn due_hns(&self) -> i64 {
        self.pacer.next_deadline_hns()
    }

    /// Runs the next tick if its time was before `arr_hns`, when a picture came: too late for it.
    fn tick_before(&mut self, arr_hns: i64) -> Option<Tick> {
        let (next, rate) = (self.next(), self.pacer.rate());
        let too_late = !timeline::at_or_before(arr_hns, next, self.start_hns, rate);
        too_late.then(|| self.pacer.tick())
    }

    /// Runs the next tick if it is due.
    fn tick_due(&mut self, now_hns: i64) -> Option<Tick> {
        self.pacer.is_due(now_hns).then(|| self.pacer.tick())
    }

    /// Runs the next tick if a key that is pressed at `end_hns`, when the pictures end, asks for it.
    /// It may be due half a tick later.
    fn tick_at_end(&mut self, end_hns: i64) -> Option<Tick> {
        let last = timeline::nearest_tick(end_hns, self.start_hns, self.pacer.rate());
        (self.next() <= last).then(|| self.pacer.tick())
    }

    /// Whether the next tick is very late: the PC was asleep, or too busy for this thread.
    fn is_very_late(&self, now_hns: i64) -> bool {
        now_hns.saturating_sub(self.due_hns()) > MOST_LATE_HNS
    }

    /// Leaves out all ticks that are due, if the next one is very late, and says how many.
    fn leave_out_late(&mut self, now_hns: i64) -> u64 {
        let mut left_out = 0;
        if self.is_very_late(now_hns) {
            while self.tick_due(now_hns).is_some() {
                left_out += 1;
            }
        }
        left_out
    }

    /// Takes in a picture, once every tick before its arrival has run.
    fn push(&mut self, stamp: Stamp, slot: u32, shape: Shape) {
        let pacer = &self.pacer;
        let held = |id: u32| pacer.held().any(|held| held == id);
        self.shapes.retain(|&(id, _)| id != slot && held(id));
        self.shapes.push((slot, shape));
        self.pacer.push(Frame {
            ts_hns: stamp.ts_hns,
            id: slot,
        });
    }

    /// Whether a tick may still show the picture in `slot`.
    fn holds(&self, slot: u32) -> bool {
        self.pacer.held().any(|held| held == slot)
    }

    /// The shape of the picture in `slot`. The capture only knows the last picture's, and a tick may
    /// show one from before the window changed its size.
    fn shape(&self, slot: u32) -> Option<Shape> {
        let mut shapes = self.shapes.iter();
        shapes.find(|(id, _)| *id == slot).map(|&(_, shape)| shape)
    }
}

#[cfg(windows)]
pub use recording::{Counts, End, Outside, Setup, Told, Video};

#[cfg(windows)]
mod recording {
    use std::convert::Infallible;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use kairo_capture::report::Ended;
    use kairo_core::pacer::{Frame, Tick};
    use kairo_encode::hw;
    use kairo_encode::settings::VideoSettings;
    use kairo_gpu::Gpu;
    use kairo_gpu::convert::Converter;
    use kairo_gpu::lock::GpuLock;
    use kairo_window::platform::now_hns;

    use super::Pace;
    use crate::encoder::{Job, OpenEncoder, Session, Thread, lock, open_encoder};
    use crate::parts::{OpenPictures, Pictures, Store};

    /// How long the encoder has for its last packets, at the end. Then it is left behind.
    const LAST_PACKETS: Duration = Duration::from_secs(1);
    /// How long stopping takes at most: the encoder's time, and as much for the rest.
    const STOP: Duration = Duration::from_secs(2);

    /// What the video of a recording needs.
    pub struct Setup {
        /// The graphics card that the pictures are on.
        pub gpu: Gpu,
        /// The picture's encoder.
        pub video: VideoSettings,
        /// When tick 0 is: QPC time in 100 ns.
        pub start_hns: i64,
        /// The number of its first encoder session: higher than any that the store knows
        /// ([`Counts::epoch`]).
        pub epoch: u32,
    }

    /// What the video thread takes from outside. Tests bring their own.
    pub struct Outside {
        /// Opens the encoder.
        pub open_encoder: OpenEncoder,
        /// The clock: QPC time in 100 ns.
        pub now_hns: fn() -> i64,
    }

    impl Default for Outside {
        fn default() -> Outside {
            Outside {
                open_encoder: open_encoder(),
                now_hns,
            }
        }
    }

    /// What the video tells. [`Told::Ended`] comes once, as the last.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Told {
        /// Pictures are being recorded: the first one's packet is in the store. Told again after a
        /// hold, and after [`Told::Unusable`].
        Records,
        /// The pictures that come now can't be converted, so nothing is recorded. It goes on by
        /// itself with the first one that can.
        Unusable(String),
        /// From here on the pictures are in HDR, and [`Video::set_hdr_levels`] should be called; or
        /// they no longer are. At the start they count as SDR ones, and a hold changes nothing.
        Hdr(bool),
        /// It has ended. Every packet that came is in the store.
        Ended(End),
    }

    /// Why it has ended.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum End {
        /// [`Video::stop`], or it was dropped.
        Stopped,
        /// The window or the monitor is gone.
        Closed,
        /// The graphics card is gone or was reset: everything on it has to be made again.
        DeviceLost(String),
        /// The capture or the conversion can't go on.
        Pictures(String),
        /// The encoder can't be opened, or can't go on.
        Encoder(String),
    }

    impl From<Ended> for End {
        fn from(ended: Ended) -> End {
            match ended {
                Ended::Closed => End::Closed,
                Ended::DeviceLost(why) => End::DeviceLost(why),
                Ended::Failed(why) => End::Pictures(why),
            }
        }
    }

    /// What it has done so far, holds and encoder sessions together. After the end, every tick was
    /// empty, left out or skipped, or has its packet, unless the encoder failed or hung.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Counts {
        /// The number of the encoder session.
        pub epoch: u32,
        /// Ticks, without those on hold.
        pub ticks: u64,
        /// Ticks for which a new picture had come.
        pub fresh: u64,
        /// Ticks with nothing to show: no picture yet, no open encoder, or an unusable picture.
        pub empty: u64,
        /// Ticks that show an older picture than their own, since the encoder is behind: there was no
        /// place in the line to it, or it still had all pictures of its pool.
        pub filled: u64,
        /// Ticks that get no packet, since the encoder was two seconds behind or the PC asleep.
        pub left_out: u64,
        /// Ticks whose picture went into the encoder and never came out (`VideoEncoder::left_out`).
        pub skipped: u64,
        /// The most pictures that waited for the encoder at once, of [`crate::encoder::PLACES`].
        pub fullest: usize,
        /// Packets in the store.
        pub packets: u64,
        /// The last packet's tick.
        pub last_tick: Option<i64>,
        /// The time from a tick to its packet in the store, in 100 ns, without holds: all packets
        /// together.
        pub delay_hns: i64,
        /// The longest of them.
        pub longest_delay_hns: i64,
        /// When it began, or when the last hold or the PC's sleep was over: QPC time in 100 ns.
        pub resumed_hns: i64,
    }

    impl Counts {
        /// The packet for `tick`, which was due at `due_hns`, is in the store at `now_hns`.
        pub(crate) fn packet(&mut self, tick: i64, due_hns: i64, now_hns: i64) {
            // An encoder keeps its last pictures until more come, so also for a whole hold.
            let delay_hns = now_hns.saturating_sub(due_hns.max(self.resumed_hns));
            self.packets += 1;
            self.last_tick = Some(tick);
            self.delay_hns = self.delay_hns.saturating_add(delay_hns);
            self.longest_delay_hns = self.longest_delay_hns.max(delay_hns);
        }
    }

    /// The video of a recording: from pictures to packets, on threads of its own. Dropping it does
    /// what [`Video::stop`] does.
    pub struct Video {
        orders: Arc<Mutex<Orders>>,
        counts: Arc<Mutex<Counts>>,
        now_hns: fn() -> i64,
        thread: Thread,
    }

    impl Video {
        /// Starts to record `pictures` into `store`. What fails from here on goes to `tell`, which is
        /// called on the video thread: it must not wait, and not stop the video itself.
        pub fn start(
            setup: Setup,
            pictures: OpenPictures,
            store: Arc<dyn Store>,
            tell: impl Fn(Told) + Send + Sync + 'static,
        ) -> Result<Video, String> {
            Video::start_with(Outside::default(), setup, pictures, store, tell)
        }

        /// [`Video::start`] with another encoder or clock than the real one.
        pub fn start_with(
            outside: Outside,
            setup: Setup,
            pictures: OpenPictures,
            store: Arc<dyn Store>,
            tell: impl Fn(Told) + Send + Sync + 'static,
        ) -> Result<Video, String> {
            let orders = Arc::new(Mutex::new(Orders::default()));
            let counts = Arc::new(Mutex::new(Counts::default()));
            let job = Job {
                gpu: setup.gpu,
                lock: GpuLock::new(),
                video: setup.video,
                start_hns: setup.start_hns,
                open: outside.open_encoder,
                now_hns: outside.now_hns,
                counts: Arc::clone(&counts),
            };
            let theirs = Arc::clone(&orders);
            let thread = Thread::start("video", move || {
                let record = || record(job, setup.epoch, pictures, store, &theirs, &tell);
                let end = catch_unwind(AssertUnwindSafe(record));
                let bug = |_| End::Pictures("a bug in the video thread".to_owned());
                tell(Told::Ended(end.unwrap_or_else(bug)));
            })?;
            Ok(Video {
                orders,
                counts,
                now_hns: outside.now_hns,
                thread,
            })
        }

        /// Puts recording on hold from now on, or lets it go on. It doesn't wait for that. After every
        /// hold, however short, [`Told::Records`] comes again, unless something else is told.
        pub fn hold(&self, on: bool) {
            let now = (self.now_hns)();
            let mut orders = lock(&self.orders);
            orders.hold = on;
            if on {
                orders.held_hns.get_or_insert(now);
            }
            drop(orders);
            self.thread.unpark();
        }

        /// How bright the monitor is that HDR pictures come from, in nits: white in programs without
        /// HDR, and the most it can show. See `Converter::set_hdr_levels` for when to ask Windows. It
        /// can be called at any time and doesn't wait. 0 means unknown: the number from before stays.
        pub fn set_hdr_levels(&self, sdr_white_nits: f64, max_luminance_nits: f64) {
            let known = |nits: f64| nits.is_finite() && nits > 0.0;
            let mut orders = lock(&self.orders);
            // One by one: two calls can come before the next picture.
            if known(sdr_white_nits) {
                orders.sdr_white_nits = sdr_white_nits;
            }
            if known(max_luminance_nits) {
                orders.max_luminance_nits = max_luminance_nits;
            }
        }

        /// What it has done so far.
        pub fn counts(&self) -> Counts {
            *lock(&self.counts)
        }

        /// Stops recording, and says what it has done. When it returns, the last packet is in the
        /// store and both threads have ended, unless a driver hangs: then it returns after two
        /// seconds and leaves them behind.
        pub fn stop(self) -> Counts {
            let counts = Arc::clone(&self.counts);
            drop(self);
            *lock(&counts)
        }
    }

    impl Drop for Video {
        fn drop(&mut self) {
            lock(&self.orders).stop = true;
            self.thread.unpark();
            self.thread.wait(STOP);
        }
    }

    /// What the video thread is told to do. It looks after every wait, and is unparked on hold.
    #[derive(Clone, Copy, Default)]
    struct Orders {
        hold: bool,
        /// When the first hold since the pictures were opened was ordered. It may be over by now.
        held_hns: Option<i64>,
        stop: bool,
        /// For the converter, before each picture: 0 as long as it isn't known.
        sdr_white_nits: f64,
        max_luminance_nits: f64,
    }

    /// The video thread, from its start to its end.
    fn record(
        job: Job,
        epoch: u32,
        mut open: OpenPictures,
        store: Arc<dyn Store>,
        orders: &Mutex<Orders>,
        tell: &dyn Fn(Told),
    ) -> End {
        // The encoder opens on its own thread while this one compiles the converter's shaders.
        let session = match Session::start(&job, epoch, store) {
            Ok(session) => session,
            Err(why) => return End::Encoder(why),
        };
        let converter = match Converter::new(&job.gpu, &job.lock, job.video.size) {
            Ok(converter) => converter,
            Err(why) => return lost_or(&job.gpu, End::Pictures(why)),
        };
        let mut recorder = Recorder {
            job: &job,
            orders,
            tell,
            converter,
            session,
            tried: None,
            drawn: None,
            hdr: false,
            said: Said::Nothing,
            since: 0,
        };
        let Err(end) = recorder.record(&mut open);
        // A failed encoder has nothing to give any more, and one on a lost card would only hang.
        if !matches!(end, End::Encoder(_) | End::DeviceLost(_)) {
            recorder.session.finish(LAST_PACKETS);
        }
        end
    }

    /// `end`, or the loss of the card, if that is what is behind it.
    fn lost_or(gpu: &Gpu, end: End) -> End {
        gpu.lost().map_or(end, End::DeviceLost)
    }

    /// What the video thread works with.
    struct Recorder<'a> {
        job: &'a Job,
        orders: &'a Mutex<Orders>,
        tell: &'a dyn Fn(Told),
        converter: Converter,
        session: Session,
        /// The last captured picture that it has tried to draw, since the pictures were opened.
        tried: Option<Frame>,
        /// What was drawn last, also before a hold. None if that picture can't be converted.
        drawn: Option<hw::Frame>,
        /// Whether the last picture was in HDR.
        hdr: bool,
        said: Said,
        /// The first tick whose packet means that it records (again).
        since: i64,
    }

    /// What was told last.
    #[derive(PartialEq)]
    enum Said {
        Nothing,
        Records,
        Unusable,
    }

    impl Recorder<'_> {
        /// Records, with all holds, until something ends it.
        fn record(&mut self, open: &mut OpenPictures) -> Result<Infallible, End> {
            loop {
                while !self.may_open()? {
                    thread::park();
                }
                let mut pictures = open(&self.job.gpu)?;
                self.record_until_hold(&mut *pictures)?;
            }
        }

        /// Whether the pictures can be opened now. Not while it is on hold.
        fn may_open(&self) -> Result<bool, End> {
            let mut orders = lock(self.orders);
            if orders.stop {
                self.goes_on((self.job.now_hns)());
                return Err(End::Stopped);
            }
            orders.held_hns = None;
            Ok(!orders.hold)
        }

        /// After a hold or sleep. The encoder kept its last pictures meanwhile, and they aren't late.
        fn goes_on(&self, now: i64) {
            lock(&self.job.counts).resumed_hns = now;
        }

        /// Leaves out the ticks that are due, if the next one is very late.
        fn leave_out_late(&self, pace: &mut Pace, now: i64) {
            let late = pace.leave_out_late(now);
            if late > 0 {
                let mut counts = lock(&self.job.counts);
                counts.ticks += late;
                counts.left_out += late;
            }
        }

        /// Records until the next hold, or until something ends it.
        fn record_until_hold(&mut self, pictures: &mut dyn Pictures) -> Result<(), End> {
            let now = (self.job.now_hns)();
            self.goes_on(now);
            let mut pace = Pace::new(self.job.video.rate, self.job.start_hns, now);
            self.tried = None;
            self.said = Said::Nothing;
            self.since = pace.next();
            let (ended, end_hns) = loop {
                let next = pictures.next(pace.due_hns(), &|slot| pace.holds(slot));
                let orders = *lock(self.orders);
                let now = (self.job.now_hns)();
                if pace.is_very_late(now) {
                    self.goes_on(now);
                }
                if let Some(held_hns) = orders.held_hns {
                    break (Ok(()), held_hns);
                }
                if orders.stop {
                    break (Err(End::Stopped), now);
                }
                self.leave_out_late(&mut pace, now);
                match next {
                    // One tick only: a picture may have come before the one after it.
                    Ok(None) => {
                        if let Some(tick) = pace.tick_due(now) {
                            self.show(tick, &pace, pictures)?;
                        }
                    }
                    Ok(Some(received)) => {
                        while let Some(tick) = pace.tick_before(received.stamp.arr_hns) {
                            self.show(tick, &pace, pictures)?;
                        }
                        if let Some(slot) = received.slot {
                            let shape = pictures.shape();
                            if shape.hdr != self.hdr {
                                self.hdr = shape.hdr;
                                (self.tell)(Told::Hdr(shape.hdr));
                            }
                            pace.push(received.stamp, slot, shape);
                        }
                    }
                    Err(ended) => break (Err(ended.into()), now),
                }
            };
            // So that a key that was pressed until then finds the last tick of its clip.
            self.leave_out_late(&mut pace, end_hns);
            while let Some(tick) = pace.tick_at_end(end_hns) {
                self.show(tick, &pace, pictures)?;
            }
            ended
        }

        /// Gives the encoder what `tick` shows.
        fn show(&mut self, tick: Tick, pace: &Pace, pictures: &dyn Pictures) -> Result<(), End> {
            if let Some(why) = self.session.failed() {
                // PR 14's place, for this and for its limits on how long an encoder may take to open
                // and to give a packet: a new `Session` for the next epoch in place of this one, which
                // may go on hanging, and nothing `tried` or `drawn`, since that was its pool's.
                return Err(lost_or(&self.job.gpu, End::Encoder(why)));
            }
            let (mut new, mut no_place) = (false, false);
            if let Some(captured) = tick.frame
                && self.tried != Some(captured)
            {
                match self.session.take() {
                    Ok(Some(mut picture)) => {
                        let drawn = self.draw(captured, pace, pictures, &mut picture);
                        new = drawn.is_ok();
                        if let Err(why) = drawn {
                            self.cannot_use(why, tick.tick)?;
                        }
                        self.tried = Some(captured);
                        self.drawn = new.then_some(picture);
                    }
                    Ok(None) => no_place = true,
                    // The encoder has them all, and only gives some back when it gets more ticks.
                    Err(_) if self.drawn.is_some() && self.job.gpu.lost().is_none() => {
                        no_place = true;
                    }
                    Err(why) => return Err(lost_or(&self.job.gpu, End::Encoder(why))),
                }
            }
            let shown = tick.frame.and(self.drawn.as_ref());
            let put = shown.map(|picture| self.session.put(tick.tick, picture.again(), new));

            let mut counts = lock(&self.job.counts);
            counts.ticks += 1;
            counts.fresh += u64::from(tick.fresh);
            match put {
                None => counts.empty += 1,
                Some(None) => counts.left_out += 1,
                Some(Some(waiting)) => {
                    counts.filled += u64::from(no_place);
                    counts.fullest = counts.fullest.max(waiting);
                }
            }
            let last = counts.last_tick;
            drop(counts);
            if self.said != Said::Records && last.is_some_and(|last| last >= self.since) {
                self.said = Said::Records;
                (self.tell)(Told::Records);
            }
            Ok(())
        }

        /// Draws a captured picture into `picture`.
        fn draw(
            &mut self,
            captured: Frame,
            pace: &Pace,
            pictures: &dyn Pictures,
            picture: &mut hw::Frame,
        ) -> Result<(), String> {
            let (slot, nv12) = (captured.id, picture.nv12()?);
            match (pictures.texture(slot), pace.shape(slot)) {
                (Some(texture), Some(shape)) => {
                    let orders = *lock(self.orders);
                    let (white, peak) = (orders.sdr_white_nits, orders.max_luminance_nits);
                    self.converter.set_hdr_levels(white, peak);
                    self.converter.convert(texture, shape, nv12)
                }
                _ => Err("a captured picture is gone".to_owned()),
            }
        }

        /// `tick`'s picture can't be converted. That ends the recording only if the card is lost.
        fn cannot_use(&mut self, why: String, tick: i64) -> Result<(), End> {
            if let Some(lost) = self.job.gpu.lost() {
                return Err(End::DeviceLost(lost));
            }
            self.since = tick + 1;
            if self.said != Said::Unusable {
                self.said = Said::Unusable;
                (self.tell)(Told::Unusable(why));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::trace::{Replay, Trace, TraceFrame, replay};

    const START: i64 = 5_000_000_000;
    const RATE: FrameRate = FrameRate::Fps60;
    const SMALL: Shape = Shape {
        width: 640,
        height: 360,
        hdr: false,
    };
    const LARGE: Shape = Shape {
        width: 1_920,
        height: 1_080,
        hdr: false,
    };

    /// When `tick` is due.
    fn at(tick: i64) -> i64 {
        timeline::deadline_hns(tick, START, RATE)
    }

    /// The times of a picture that came as soon as it was on the screen.
    fn stamp(hns: i64) -> Stamp {
        Stamp {
            ts_hns: hns,
            arr_hns: hns,
        }
    }

    /// The tick's number and the slot of the picture that it shows.
    fn shown(tick: Option<Tick>) -> Option<(i64, Option<u32>)> {
        tick.map(|tick| (tick.tick, tick.frame.map(|frame| frame.id)))
    }

    #[test]
    fn a_tick_shows_the_newest_picture_that_had_come_by_its_time() {
        let mut pace = Pace::new(RATE, START, at(3) - 1);
        assert_eq!((pace.next(), pace.due_hns()), (3, at(3)));
        // Exactly at tick 3's time, so tick 3 still shows it.
        assert!(pace.tick_before(at(3)).is_none());
        pace.push(stamp(at(3)), 0, SMALL);
        assert_eq!(shown(pace.tick_due(at(3))), Some((3, Some(0))));
        assert!(pace.tick_due(at(4) - 1).is_none());
        // The thread was busy: the picture came after tick 5's time, and tick 6 is due by now.
        assert_eq!(shown(pace.tick_before(at(5) + 1)), Some((4, Some(0))));
        assert_eq!(shown(pace.tick_before(at(5) + 1)), Some((5, Some(0))));
        assert!(pace.tick_before(at(5) + 1).is_none());
        pace.push(stamp(at(5) + 1), 1, SMALL);
        assert_eq!(shown(pace.tick_due(at(6) + 9)), Some((6, Some(1))));
    }

    #[test]
    fn ticks_go_on_at_the_present_one_after_a_hold_and_show_nothing_until_a_picture_comes() {
        let hour = 3_600 * HNS_PER_SECOND;
        let mut pace = Pace::new(RATE, START, START + hour + 1);
        assert_eq!(pace.next(), 3_600 * 60 + 1);
        assert_eq!(
            shown(pace.tick_due(pace.due_hns())),
            Some((3_600 * 60 + 1, None))
        );
        // Nobody starts before tick 0.
        assert_eq!(Pace::new(RATE, START, START - hour).next(), 0);
    }

    #[test]
    fn more_than_a_second_is_left_out_and_not_made_up_for() {
        let mut pace = Pace::new(RATE, START, START);
        pace.push(stamp(START), 0, SMALL);
        // Tick 0 is a second late, and nothing is lost.
        assert_eq!(pace.leave_out_late(START + HNS_PER_SECOND), 0);
        assert_eq!(shown(pace.tick_due(at(60))), Some((0, Some(0))));
        // The next one is later than that.
        assert_eq!(pace.leave_out_late(at(1) + HNS_PER_SECOND), 0);
        assert_eq!(pace.leave_out_late(at(1) + HNS_PER_SECOND + 1), 61);
        // The PC slept for a night. The window still shows the same.
        let night = 8 * 3_600 * 60;
        assert_eq!(pace.leave_out_late(at(night)), night as u64 - 61);
        assert!(pace.tick_due(at(night)).is_none());
        assert_eq!(
            shown(pace.tick_due(at(night + 1))),
            Some((night + 1, Some(0)))
        );
    }

    #[test]
    fn a_key_pressed_until_the_end_finds_its_tick() {
        let mut pace = Pace::new(RATE, START, START);
        let last_press = at(4) + 90_000;
        let ticks: Vec<_> = std::iter::from_fn(|| pace.tick_at_end(last_press)).collect();
        assert_eq!(ticks.len(), 6);
        let asked_for = timeline::nearest_tick(last_press, START, RATE);
        assert_eq!(ticks.last().map(|tick| tick.tick), Some(asked_for));
    }

    #[test]
    fn a_picture_keeps_the_shape_it_came_with() {
        let mut pace = Pace::new(RATE, START, START);
        pace.push(stamp(at(0)), 0, SMALL);
        assert_eq!(shown(pace.tick_due(at(0))), Some((0, Some(0))));
        // The window has changed its size, but the next tick still shows the last picture.
        let ahead = Stamp {
            ts_hns: at(2) - 1,
            arr_hns: at(1) - 1,
        };
        pace.push(ahead, 7, LARGE);
        assert_eq!(shown(pace.tick_due(at(1))), Some((1, Some(0))));
        assert_eq!((pace.shape(0), pace.shape(7)), (Some(SMALL), Some(LARGE)));
        assert!(pace.holds(0) && pace.holds(7));
        assert_eq!(shown(pace.tick_due(at(2))), Some((2, Some(7))));
        assert!(!pace.holds(0));
        // The slot is used again, for a picture of another shape.
        pace.push(stamp(at(2) + 1), 0, LARGE);
        assert_eq!(pace.shape(0), Some(LARGE));
        assert_eq!(pace.shapes.len(), 2);
    }

    /// Pictures at random times, for a thread that is often late: each tick shows what it shows in the
    /// pacer's replay of the same pictures, which is never late.
    #[test]
    fn a_busy_thread_shows_the_same_as_a_replay() {
        let mut random = 7_u64;
        let mut below = |n: i64| {
            random = random.wrapping_mul(6_364_136_223_846_793_005);
            random = random.wrapping_add(1_442_695_040_888_963_407);
            (random >> 33) as i64 % n
        };
        for round in 0..60 {
            // 200 to 35 pictures a second, up to 8 ms late or ahead of their time. The last first.
            let mut coming = Vec::new();
            let mut arr_hns = START;
            for _ in 0..400 {
                arr_hns += 1 + below(2 * (50_000 + 4_000 * round));
                let ts_hns = arr_hns - 80_000 + below(160_000);
                coming.insert(0, Stamp { ts_hns, arr_hns });
            }
            // A trace counts from its first picture's time.
            let (zero, end_hns) = (coming[399].ts_hns, arr_hns + 500_000);
            let (mut frames, mut seen) = (Vec::new(), Vec::new());
            let mut show = |tick: Tick| seen.extend(tick.frame.map(|frame| frame.ts_hns - zero));

            let mut pace = Pace::new(RATE, START, START);
            let mut now = START;
            loop {
                // Like the capture: it sleeps until a picture comes or the tick is due, and gives the
                // newest picture.
                let comes_hns = coming.last().map_or(end_hns, |stamp| stamp.arr_hns);
                now = now.max(pace.due_hns().min(comes_hns));
                if now >= end_hns {
                    break;
                }
                let came = coming.partition_point(|stamp| stamp.arr_hns > now);
                let came = coming.split_off(came);
                frames.extend(came.iter().enumerate().rev().map(|(at, stamp)| TraceFrame {
                    ts_hns: stamp.ts_hns - zero,
                    arr_hns: stamp.arr_hns - zero,
                    ready_hns: (at == 0).then_some(stamp.arr_hns - zero),
                }));
                // Like `record_until_hold`.
                if let Some(&newest) = came.first() {
                    while let Some(tick) = pace.tick_before(newest.arr_hns) {
                        show(tick);
                    }
                    pace.push(newest, frames.len() as u32, SMALL);
                } else if let Some(tick) = pace.tick_due(now) {
                    show(tick);
                }
                // It is busy for a while.
                now += below([1, 100_000, 400_000][round as usize % 3]);
            }
            while let Some(tick) = pace.tick_due(end_hns) {
                show(tick);
            }
            let trace = Trace::from_frames(frames, Some(end_hns - zero)).unwrap();
            let Replay::Whole(numbers) = replay(&trace, RATE, START - zero) else {
                panic!("the trace has an end");
            };
            assert_eq!(seen, numbers.shown_hns, "round {round}");
        }
    }
}
