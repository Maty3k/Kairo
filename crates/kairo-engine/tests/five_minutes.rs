// SPDX-License-Identifier: GPL-3.0-or-later
//! The longest clip at the buffer's byte limit, 1.6 GB, saved while the recording goes on. It is
//! alone in this file, so that nothing else runs while it measures.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::ring::AAC_FRAME;
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND, nearest_tick};
use kairo_encode::packet::{Params, Pkt, picture};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_engine::parts::Store;
use kairo_engine::pipeline::News;
use kairo_engine::save::Saver;
use kairo_engine::store::Replay;
use kairo_verify::ipcm::{BitWriter, Ipcm, nal};
use kairo_verify::profile::{Plan, Profile};
use kairo_window::platform::now_hns;

const RATE: FrameRate = FrameRate::Fps60;
const PEAK: u32 = 40_000_000;
/// Bytes of picture a second. With the sound that is just below the limit, which is a tenth more
/// than the peak.
const PER_SECOND: usize = PEAK as usize / 8 * 107 / 100;
const KEY: usize = 500_000;
const SOUND: usize = 430;

/// Makes packets like an encoder's: a readable header, and then noise that looks like nothing.
struct Loops {
    store: Arc<dyn Store>,
    start_hns: i64,
    noise: Vec<u8>,
    tick: i64,
    sound: i64,
    /// The longest that a call of the store has taken.
    longest: Duration,
}

impl Loops {
    fn bytes(&self, at: i64, length: usize) -> &[u8] {
        let from = at.unsigned_abs() as usize * 7_919 % (self.noise.len() - length);
        &self.noise[from..from + length]
    }

    fn picture(&self) -> Pkt {
        let place = self.tick % 60;
        let (key, mut header) = (place == 0, BitWriter::default());
        // The slice's first block, its type, its parameters, and the picture's number.
        header.ue(0).ue(if key { 7 } else { 5 }).ue(0);
        header.u(4, place as u64 % 16);
        if key {
            header.ue((self.tick / 60 % 2) as u32);
        }
        let length = if key { KEY } else { (PER_SECOND - KEY) / 59 };
        let slice = nal(if key { 0x65 } else { 0x41 }, &header.finish());
        let bytes = [&[0, 0, 0, 1], &slice[..], self.bytes(self.tick, length)].concat();
        picture(&bytes, self.tick, key).unwrap()
    }

    /// Everything until now.
    fn catch_up(&mut self) {
        while self.tick <= nearest_tick(now_hns(), self.start_hns, RATE) {
            let packet = self.picture();
            let store = Arc::clone(&self.store);
            self.timed(|| store.picture(1, packet));
            self.tick += 1;
            while self.sound * AAC_FRAME < self.tick * RATE.samples_per_tick() {
                for track in 0..3 {
                    let bytes = self.bytes(self.sound + track, SOUND);
                    let packet = Pkt {
                        pts: self.sound * AAC_FRAME,
                        dts: self.sound * AAC_FRAME,
                        dur: AAC_FRAME,
                        ..picture(bytes, 0, true).unwrap()
                    };
                    self.timed(|| store.sound(track as usize, packet));
                }
                self.sound += 1;
            }
        }
    }

    fn timed(&mut self, call: impl FnOnce()) {
        let since = Instant::now();
        call();
        self.longest = self.longest.max(since.elapsed());
    }
}

#[test]
fn five_minutes_at_the_byte_limit() {
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: it takes 3 GB of memory and 2 GB of the disk (KAIRO_CI_DESKTOP)");
        return;
    }
    let folder = std::env::temp_dir().join(format!("kairo-five-{}", std::process::id()));
    let settings = VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size: (1_920, 1_080),
        rate: RATE,
        bit_rate: PEAK / 2,
        peak: PEAK,
    };
    // The buffer has been full for a while.
    let start_hns = now_hns() - 330 * HNS_PER_SECOND;
    let replay = Arc::new(Replay::new(start_hns, &settings, 300).unwrap());
    let headers = Ipcm::new(1_920, 1_080, 60, 60).unwrap().headers();
    replay.begin(1, Params::h264(&headers, 1_920, 1_080).unwrap());
    // Without 0, so that no start code is in it, and without 255, with which another kind of AAC
    // begins that FFmpeg warns of.
    let mut chance = 1_u32;
    let noise = std::iter::repeat_with(|| {
        chance = chance.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (chance >> 16) as u8 & 127 | 1
    });
    let mut loops = Loops {
        store: Arc::clone(&replay) as _,
        start_hns,
        noise: noise.take(4_000_000).collect(),
        tick: 0,
        sound: -1,
        longest: Duration::ZERO,
    };
    loops.catch_up();
    let full = replay.status();
    let hold = || replay.counts().longest_hold;
    let filled = (std::mem::take(&mut loops.longest), hold());

    let (tell, news) = mpsc::channel();
    let tell = move |news| _ = tell.send(news);
    let saver = Saver::start(Arc::clone(&replay), folder.clone(), "Kairo", tell).unwrap();
    let done = AtomicBool::new(false);
    let (clip, took, during) = thread::scope(|scope| {
        let (done, loops) = (&done, &mut loops);
        let recording = scope.spawn(move || {
            while !done.load(Ordering::Relaxed) {
                loops.catch_up();
                thread::sleep(Duration::from_millis(5));
            }
            std::mem::take(&mut loops.longest)
        });
        let pressed = Instant::now();
        saver.save("five".to_owned(), 300, now_hns());
        let end = news.recv_timeout(Duration::from_secs(280));
        let took = pressed.elapsed();
        done.store(true, Ordering::Relaxed);
        let during = (recording.join().unwrap(), hold());
        match end.unwrap() {
            News::Saved(clip) => (clip, took, during),
            other => panic!("{other:?}"),
        }
    });
    saver.stop();
    let file = folder.join(&clip.file_name);
    let length = fs::metadata(&file).unwrap().len();
    let mut again = File::open(&file).unwrap();
    let plan = Plan::new(Profile::Engine, false, None).unwrap();
    let check = kairo_verify::check(&mut again, "clip", &plan)
        .timings_ms
        .parse;
    drop(again);
    fs::remove_dir_all(&folder).unwrap();

    // Ten minutes' pause: the old footage has to go, while new pictures come.
    loops.tick += 600 * 60;
    loops.sound = loops.tick * 800 / AAC_FRAME;
    loops.start_hns -= 610 * HNS_PER_SECOND;
    loops.catch_up();
    let after_pause = (loops.longest, hold());
    let refusal = replay.counts().refusal;
    let mb = |bytes: u64| bytes / 1_000_000;
    eprintln!(
        "{} s and {} MB in the buffer, {} MB in the file, saved in {took:.2?}, its check took {check} ms",
        full.buffered_ms / 1_000,
        mb(full.bytes),
        mb(length),
    );
    eprintln!(
        "the longest call, and the longest hold of the lock so far: {filled:.2?} while the buffer \
         filled, {during:.2?} during the save, {after_pause:.2?} after a pause",
    );
    drop(loops);
    let since = Instant::now();
    drop(replay);
    eprintln!("letting the buffer go took {:.2?}", since.elapsed());

    assert_eq!(refusal, None);
    assert_eq!((full.buffered_ms, full.capacity_ms), (300_000, 300_000));
    assert!((300_000..=301_100).contains(&clip.duration_ms), "{clip:?}");
    assert_eq!((clip.shortened, clip.missing_sound.len()), (None, 0));
    assert!(length > 1_600_000_000, "{length}");
    // The rule is 10 ms. This build isn't optimised in CI, and the machine is a shared one.
    let limit = Duration::from_millis(if cfg!(debug_assertions) { 100 } else { 10 });
    assert!(after_pause.1 < limit, "{after_pause:?}");
    // A call also frees what is old. All five minutes at once would take 200 ms.
    let longest = during.0.max(after_pause.0);
    assert!(longest < Duration::from_millis(100), "{longest:?}");
}
