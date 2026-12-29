// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound's thread, with FFmpeg's encoders and the store behind it.

#![cfg(windows)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kairo_audio::Event;
use kairo_encode::aac::AacEncoder;
use kairo_encode::packet::Pkt;
use kairo_window::platform::now_hns;

use super::mixing::{Mixing, Outlet};
use super::{Counts, TRACKS, Told};
use crate::parts::Store;

/// How long the thread waits between two looks at the sources. Windows may make 16 ms of it, which
/// is fine 200 ms behind the clock.
const LOOK: Duration = Duration::from_millis(10);
/// How long to wait for the thread's end. It takes a few milliseconds, unless the store hangs.
const LIMIT: Duration = Duration::from_secs(2);

pub type Tell = Arc<dyn Fn(Told) + Send + Sync>;

/// The sound of one recording, from its two sources to the store. Dropping it is the same as
/// [`Sound::stop`].
pub struct Sound {
    /// Each call of [`Sound::hold`] with its QPC time. The thread ends when this does.
    hold: Option<Sender<(i64, bool)>>,
    now_hns: fn() -> i64,
    counts: Arc<Mutex<Counts>>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// Starts it. Sample 0 is at `start_hns`, which is QPC time in 100 ns and the same for the
    /// picture and the store. If that is long ago, because the sound broke down and starts again,
    /// the time in between is missing.
    ///
    /// `game` and `mic` are the ends of `kairo_audio::start`'s channels. They need room for 125
    /// events or more, or a second in which this thread doesn't get its turn costs sound. A source
    /// that doesn't exist, like the game of a whole monitor, is a channel whose other end is gone.
    ///
    /// `tell` is called on the sound's thread and must not wait.
    pub fn start(
        start_hns: i64,
        game: Receiver<Event>,
        mic: Receiver<Event>,
        store: Arc<dyn Store>,
        tell: impl Fn(Told) + Send + Sync + 'static,
    ) -> Result<Sound, String> {
        Sound::start_with(now_hns, start_hns, game, mic, store, tell)
    }

    /// [`Sound::start`] with another clock than Windows' QPC, for a test in which the PC sleeps.
    pub fn start_with(
        now_hns: fn() -> i64,
        start_hns: i64,
        game: Receiver<Event>,
        mic: Receiver<Event>,
        store: Arc<dyn Store>,
        tell: impl Fn(Told) + Send + Sync + 'static,
    ) -> Result<Sound, String> {
        let tell: Tell = Arc::new(tell);
        let aac = Aac::new(store, Arc::clone(&tell));
        let mixing = Mixing::new(start_hns, game, mic, aac)?;
        let (hold, holds) = mpsc::channel();
        let counts = Arc::default();
        let shared = Arc::clone(&counts);
        let thread = thread::Builder::new().name("mixer".to_owned());
        let thread = thread.spawn(move || {
            let ran = catch_unwind(AssertUnwindSafe(|| run(mixing, &holds, now_hns, &shared)));
            if ran.is_err() {
                tell(Told::Ended("the sound's thread broke down".to_owned()));
            }
        });
        Ok(Sound {
            hold: Some(hold),
            now_hns,
            counts,
            thread: Some(thread.map_err(|e| format!("couldn't start the sound's thread: {e}"))?),
        })
    }

    /// Records no sound from now on, or records it again. The tracks keep their grid. The time of
    /// the call counts, to 10 ms, however late the thread hears of it: the PC may sleep between two
    /// calls. What was recorded until now still reaches the store, in 0.3 s. If the PC sleeps
    /// before that, the rest is missing.
    pub fn hold(&self, on: bool) {
        if let Some(hold) = &self.hold {
            // It fails only if the thread is gone, which `tell` has said.
            let _ = hold.send(((self.now_hns)(), on));
        }
    }

    /// What it has done so far, as of its last look at the sources.
    pub fn counts(&self) -> Counts {
        *lock(&self.counts)
    }

    /// Ends it. When this returns, the store has everything that was recorded until now.
    pub fn stop(self) {}
}

impl Drop for Sound {
    fn drop(&mut self) {
        // What is recorded while the thread ends doesn't belong to it any more.
        self.hold(true);
        self.hold = None;
        let Some(thread) = self.thread.take() else {
            return;
        };
        let until = Instant::now() + LIMIT;
        while !thread.is_finished() {
            if Instant::now() > until {
                // Left behind. It ends by itself if the store ever answers.
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let _ = thread.join();
    }
}

fn run(
    mut mixing: Mixing<Aac>,
    holds: &Receiver<(i64, bool)>,
    now_hns: fn() -> i64,
    counts: &Mutex<Counts>,
) {
    loop {
        match holds.recv_timeout(LOOK) {
            Ok((at_hns, on)) => {
                mixing.hold(at_hns, on);
                // If the PC slept, the release waits here too. The next step has to know of it.
                for (at_hns, on) in holds.try_iter() {
                    mixing.hold(at_hns, on);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        mixing.step(now_hns());
        *lock(counts) = mixing.counts();
    }
    mixing.finish(now_hns());
    *lock(counts) = mixing.counts();
}

/// The counts, also if a thread that held them panicked: they are only ever replaced as a whole.
fn lock(counts: &Mutex<Counts>) -> MutexGuard<'_, Counts> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

/// FFmpeg's encoders, and the store.
pub struct Aac {
    store: Arc<dyn Store>,
    tell: Tell,
    /// What came out of an encoder just now.
    packets: Vec<Pkt>,
}

impl Aac {
    pub fn new(store: Arc<dyn Store>, tell: Tell) -> Aac {
        Aac {
            store,
            tell,
            packets: Vec::new(),
        }
    }
}

impl Outlet for Aac {
    type Encoder = AacEncoder;

    fn open(&mut self, track: usize) -> Result<AacEncoder, String> {
        AacEncoder::new(TRACKS[track].channels, TRACKS[track].bit_rate)
    }

    fn encode(
        &mut self,
        track: usize,
        encoder: &mut AacEncoder,
        block: &[f32],
        pts: i64,
    ) -> Result<(), String> {
        // After an error, packets may be left in it whose times can't be trusted.
        self.packets.clear();
        encoder.encode(block, pts, &mut self.packets)?;
        for packet in self.packets.drain(..) {
            self.store.sound(track, packet);
        }
        Ok(())
    }

    fn tell(&mut self, told: Told) {
        (self.tell)(told);
    }
}
