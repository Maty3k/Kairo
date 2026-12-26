// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole recordings with numbers for packets, so these tests run on the Mac too.

use std::sync::Weak;
use std::sync::atomic::AtomicUsize;

use kairo_encode::settings::{Encoder, Frames};

use super::*;

/// A made-up recording at 60 pictures a second, with a keyframe every second. Tick 0 is at 0.
pub(crate) struct Recording {
    pub(crate) buffer: Arc<Buffer<i64, &'static str>>,
    epoch: u32,
    /// The next picture's tick.
    tick: i64,
    /// Ticks since the last keyframe; a new encoder starts with one.
    since_key: i64,
    /// The next packet of each track, counted from the one before sample 0.
    sound: [i64; 3],
    /// The tracks that get no packets.
    silent: [bool; 3],
}

const PICTURE: usize = 1_000;
const SOUND: usize = 100;
/// A second.
pub(crate) const HNS: i64 = 10_000_000;

fn settings(peak: u32) -> VideoSettings {
    VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size: (1_920, 1_080),
        rate: FrameRate::Fps60,
        bit_rate: peak / 2,
        peak,
    }
}

fn packet(at: i64, dur: i64, key: bool, bytes: usize) -> Pkt<i64> {
    with(at, at, dur, key, bytes)
}

fn with<P>(payload: P, at: i64, dur: i64, key: bool, bytes: usize) -> Pkt<P> {
    Pkt {
        pts: at,
        dts: at,
        dur,
        key,
        bytes,
        payload,
    }
}

impl Recording {
    /// With room for more than it records, unless `peak` is small. Its own pictures and sound make
    /// about 600,000 bits a second.
    pub(crate) fn new(keep_seconds: u32, peak: u32) -> Recording {
        let silent = vec![i64::MIN; 3];
        let buffer = Buffer::with(silent, 0, &settings(peak), keep_seconds).unwrap();
        let recording = Recording {
            buffer: Arc::new(buffer),
            epoch: 0,
            tick: 0,
            since_key: 0,
            sound: [0; 3],
            silent: [false; 3],
        };
        recording.buffer.begin(0, "epoch 0");
        recording
    }

    fn picture(&mut self) {
        let key = self.since_key % 60 == 0;
        let picture = packet(self.tick, 1, key, PICTURE);
        self.buffer.picture(self.epoch, picture);
        self.tick += 1;
        self.since_key += 1;
    }

    /// Pictures and sound for `ticks`.
    pub(crate) fn record(&mut self, ticks: i64) -> &mut Recording {
        for _ in 0..ticks {
            self.picture();
            self.hear();
        }
        self
    }

    /// The sound up to the end of the last picture.
    fn hear(&mut self) {
        for (track, next) in self.sound.iter_mut().enumerate() {
            while (*next - 1) * AAC_FRAME < self.tick * 800 {
                if !self.silent[track] {
                    let at = (*next - 1) * AAC_FRAME;
                    let sound = packet(at, AAC_FRAME, true, SOUND);
                    self.buffer.sound(track, sound);
                }
                *next += 1;
            }
        }
    }

    /// Nothing is recorded for `ticks`: neither picture nor sound.
    pub(crate) fn pause(&mut self, ticks: i64) -> &mut Recording {
        let silent = std::mem::replace(&mut self.silent, [true; 3]);
        self.tick += ticks;
        self.hear();
        self.silent = silent;
        self
    }

    fn new_encoder(&mut self) -> &mut Recording {
        self.epoch += 1;
        self.since_key = 0;
        let names = ["", "epoch 1", "epoch 2", "epoch 3"];
        self.buffer.begin(self.epoch, names[self.epoch as usize]);
        self
    }

    /// The time of the newest picture.
    pub(crate) fn now(&self) -> i64 {
        (self.tick - 1) * HNS / 60
    }

    /// What a press for `seconds` gives, `later` ticks after the newest picture.
    fn press(&self, seconds: u32, later: i64) -> Clip<i64, &'static str> {
        let pressed = self.now() + later * HNS / 60;
        let plan = self.buffer.plan(seconds, pressed).unwrap();
        plan.take().unwrap()
    }

    /// The pictures in the buffer.
    fn held(&self) -> usize {
        self.buffer.locked(|state| state.ring.len())
    }

    /// How many clips have been planned so far.
    pub(crate) fn planned(&self) -> u64 {
        self.buffer.locked(|state| state.pins)
    }

    /// The epochs whose parameters are there.
    fn epochs(&self) -> Vec<u32> {
        self.buffer
            .locked(|state| state.params.iter().map(|&(epoch, _)| epoch).collect())
    }
}

pub(crate) const PLENTY: u32 = 40_000_000;

fn reason<P, Q>(clip: &Clip<P, Q>) -> Option<ShortenedReason> {
    clip.shortened.map(|shortened| shortened.reason)
}

#[test]
fn a_whole_clip_says_nothing_but_its_length() {
    let mut recording = Recording::new(30, PLENTY);
    recording.record(45 * 60 + 17);
    let clip = recording.press(30, 0);
    // It starts on the keyframe before, 16 ticks earlier than asked, and has the press's own tick.
    assert_eq!(clip.packets.video.len(), 30 * 60 + 17);
    assert_eq!(clip.duration_ms, 30_283);
    assert_eq!((clip.shortened, clip.missing_sound.len()), (None, 0));
    assert_eq!(clip.params, "epoch 0");
    assert_eq!(recording.buffer.counts().refused, 0);
}

/// (what was recorded, the length asked for, the clip's length in ticks, why)
type Case = (&'static str, fn(&mut Recording), u32, i64, ShortenedReason);

#[test]
fn a_short_clip_says_what_cost_the_most() {
    use ShortenedReason::{JustStarted, MemoryLimit, Paused, Restarted, Stopped};
    let cases: [Case; 12] = [
        ("10 s", |r| _ = r.record(600), 30, 600, JustStarted),
        (
            "a pause of 20 s",
            |r| _ = r.record(3_600).pause(1_200).record(630),
            30,
            // The encoder goes on, so the clip starts at its next keyframe.
            630,
            Paused,
        ),
        (
            "a new encoder",
            |r| _ = r.record(3_600).new_encoder().record(600),
            30,
            600,
            Restarted,
        ),
        (
            "a new encoder after 3 s without a picture",
            |r| _ = r.record(3_600).pause(180).new_encoder().record(600),
            30,
            600,
            Restarted,
        ),
        (
            "10 s, a pause of 3 s, 5 s: the start cost 42 s, the pause 13",
            |r| _ = r.record(600).pause(180).record(300),
            60,
            300,
            JustStarted,
        ),
        (
            "the same: the start cost 2 s, the pause 13",
            |r| _ = r.record(600).pause(180).record(300),
            20,
            300,
            Paused,
        ),
        (
            "a pause, then a new encoder: 5 s and 20",
            |r| {
                r.record(3_600).pause(180).record(1_020);
                r.new_encoder().record(300);
            },
            27,
            300,
            Restarted,
        ),
        (
            "the same: 25 s and 17",
            |r| {
                r.record(3_600).pause(180).record(1_020);
                r.new_encoder().record(300);
            },
            47,
            300,
            Paused,
        ),
        (
            "two pauses, 10 and 11 s, and a new encoder between, 15 s",
            |r| {
                r.record(480).pause(120 + 1).record(900);
                r.new_encoder().record(480).pause(181).record(300);
            },
            41,
            300,
            Paused,
        ),
        (
            "the picture ended 2 s before the press",
            |r| _ = r.record(601).pause(0),
            10,
            481,
            Stopped,
        ),
        (
            "a buffer of 10 s, and 30 asked",
            |r| _ = r.record(3_600),
            30,
            // The ring keeps ten seconds and one more behind its second keyframe.
            720,
            MemoryLimit,
        ),
        (
            "the first picture of a new encoder",
            |r| _ = r.record(3_600).new_encoder().record(1),
            30,
            1,
            Restarted,
        ),
    ];
    for (what, record, asked, ticks, why) in cases {
        let keep = if why == MemoryLimit { 10 } else { 60 };
        let mut recording = Recording::new(keep, PLENTY);
        record(&mut recording);
        let later = if why == Stopped { 120 } else { 0 };
        let clip = recording.press(asked, later);
        assert_eq!(clip.packets.video.len() as i64, ticks, "{what}");
        assert_eq!(clip.duration_ms, to_ms(ticks, 60), "{what}");
        let shortened = Shortened {
            asked_ms: asked * 1_000,
            reason: why,
        };
        assert_eq!(clip.shortened, Some(shortened), "{what}");
        assert_eq!(recording.buffer.counts().refused, 0, "{what}");
    }
}

/// Pressing in a pause, long after the game has closed too, gives the whole clip before it.
#[test]
fn a_press_in_a_pause_or_before_a_restart_gives_what_was_before() {
    let mut recording = Recording::new(30, PLENTY);
    recording.record(3_600);
    for later in [181, 6_000] {
        let clip = recording.press(30, later);
        assert_eq!(clip.duration_ms, 30_000 + 1_000, "{later}");
        assert_eq!(clip.shortened, None);
    }
    // The key was pressed at the old encoder's last picture, but the clip is planned after the new
    // one has begun.
    let pressed = recording.now();
    recording.new_encoder().record(30);
    let clip = recording.buffer.plan(30, pressed).unwrap().take().unwrap();
    assert_eq!((clip.params, clip.shortened), ("epoch 0", None));
}

#[test]
fn before_the_first_picture_there_is_nothing_to_save() {
    let mut recording = Recording::new(30, PLENTY);
    let press = |r: &Recording, at| r.buffer.plan(30, at).map(|_| ()).unwrap_err();
    assert_eq!(press(&recording, 0), CutError::Empty);
    recording.tick = 60;
    recording.record(60);
    assert_eq!(press(&recording, HNS / 2), CutError::BeforeBuffer(30));
    assert!(matches!(
        recording.buffer.plan(0, HNS).map(|_| ()),
        Err(CutError::BadLength { .. })
    ));
}

/// The trap: without the store's own pin, the first picture after a pause would drop all five
/// minutes at once.
#[test]
fn one_picture_never_drops_more_than_one_gop() {
    let mut recording = Recording::new(300, PLENTY);
    recording.record(302 * 60);
    assert_eq!(recording.held(), 302 * 60);
    recording.pause(600 * 60);
    for _ in 0..400 {
        let before = recording.held();
        recording.record(1);
        assert!(recording.held() > before - 60, "{before}");
    }
    // All that was before the pause is gone but for its last GOP, which stays until the one after
    // it is old enough.
    assert_eq!(recording.held(), 400 + 60);
    let pictures = |gops: &VecDeque<Gop<i64>>| gops.iter().map(|gop| gop.pictures.len()).sum();
    let ours: usize = recording.buffer.locked(|state| pictures(&state.gops));
    assert_eq!(ours, 460);
}

/// A packet that notices whether the lock is held when its memory goes.
struct Watched {
    buffer: Weak<Buffer<Arc<Watched>, ()>>,
    /// Freed after the lock, and under it.
    freed: Arc<[AtomicUsize; 2]>,
}

impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.upgrade() {
            let under = usize::from(buffer.state.try_lock().is_err());
            self.freed[under].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Windows can take 28 ms to take memory back, so no picture's memory goes under the lock.
#[test]
fn memory_is_freed_after_the_lock() {
    let buffer = Buffer::with(vec![], 0, &settings(PLENTY), 10).unwrap();
    let (buffer, freed) = (Arc::new(buffer), Arc::<[AtomicUsize; 2]>::default());
    let push = |epoch, tick| {
        let packet = Arc::new(Watched {
            buffer: Arc::downgrade(&buffer),
            freed: Arc::clone(&freed),
        });
        buffer.picture(epoch, with(packet, tick, 1, tick % 60 == 0, PICTURE));
    };
    let count = || freed.each_ref().map(|n| n.load(Ordering::Relaxed));
    buffer.begin(1, ());
    (0..1_200).for_each(|tick| push(1, tick));
    // Old pictures go while new ones come,
    assert_eq!(count(), [480, 0]);
    let plan = buffer.plan(10, 20 * HNS).unwrap();
    let clip = plan.take().unwrap();
    assert_eq!(clip.packets.video.len(), 600);
    (72_000..73_200).for_each(|tick| push(1, tick));
    // after a pause of 20 minutes, except for the clip's,
    assert_eq!(count(), [600 + 480, 0]);
    drop(clip);
    assert_eq!(count(), [1_200 + 480, 0]);
    // when a plan is dropped that had kept them,
    let plan = buffer.plan(5, 1_220 * HNS).unwrap();
    (73_200..74_400).for_each(|tick| push(1, tick));
    let before = count();
    drop(plan);
    assert_eq!(count(), [before[0] + 60, 0]);
    // and when they don't fit in.
    push(1, 0);
    push(7, 80_000);
    assert_eq!(count(), [before[0] + 62, 0]);
}

#[test]
fn a_planned_clip_keeps_its_footage_and_then_lets_it_go_bit_by_bit() {
    let mut recording = Recording::new(30, PLENTY);
    recording.record(3_600);
    let plan = recording.buffer.plan(30, recording.now()).unwrap();
    recording.record(3_600);
    let clip = plan.take().unwrap();
    assert_eq!(clip.duration_ms, 31_000);
    assert_eq!(clip.packets.video.first().map(|p| p.payload), Some(1_740));
    let mut held = recording.held();
    assert!(held > 5_300, "{held}");
    // One that is dropped without a clip lets go too, and nobody frees more than a GOP.
    let plan = recording.buffer.plan(30, recording.now()).unwrap();
    drop(plan);
    for _ in 0..90 {
        assert!(recording.held() + 60 >= held);
        held = recording.held();
        recording.record(1);
    }
    assert!((1_860..=1_920).contains(&held), "{held}");
}

#[test]
fn an_epochs_parameters_live_as_long_as_its_pictures() {
    let mut recording = Recording::new(10, PLENTY);
    recording.record(600).new_encoder();
    assert_eq!(recording.epochs(), [0, 1]);
    recording.record(300).new_encoder().record(300);
    assert_eq!(recording.epochs(), [0, 1, 2]);
    // The first two epochs' pictures go, and a clip that was planned before keeps them.
    let plan = recording.buffer.plan(3, 14 * HNS).unwrap();
    recording.record(1_800);
    assert_eq!(recording.epochs(), [1, 2]);
    assert_eq!(plan.take().unwrap().params, "epoch 1");
    recording.record(61);
    assert_eq!(recording.epochs(), [2]);
}

#[test]
fn what_does_not_fit_in_is_counted_and_changes_nothing() {
    let mut recording = Recording::new(10, PLENTY);
    recording.record(120).new_encoder().record(120);
    let (held, status) = (recording.held(), recording.buffer.status());
    let buffer = &recording.buffer;
    // An encoder that was given up wakes up, and one that never said how it encodes.
    buffer.picture(0, packet(240, 1, true, PICTURE));
    let counts = buffer.counts();
    assert_eq!(counts.refusal.as_deref(), Some("epoch 0 follows epoch 1"));
    buffer.picture(7, packet(240, 1, true, PICTURE));
    let counts = buffer.counts();
    assert_eq!(counts.refusal.as_deref(), Some("epoch 7 has no parameters"));
    buffer.sound(3, packet(0, AAC_FRAME, true, SOUND));
    assert_eq!(buffer.counts().refused, 3);
    assert!(buffer.counts().longest_hold > Duration::ZERO);
    assert_eq!((recording.held(), buffer.status()), (held, status));
    recording.record(60);
    assert_eq!(recording.buffer.counts().refused, 3);
}

#[test]
fn lost_sound_is_told_for_each_track() {
    let mut recording = Recording::new(30, PLENTY);
    recording.record(1_200);
    recording.silent = [false, false, true];
    recording.record(240);
    recording.silent = [false; 3];
    recording.record(1_200);
    let clip = recording.press(30, 0);
    // 4 seconds are 187.5 packets, and the first one was half there.
    let mic = MissingSound {
        track: Track::Mic,
        missing_ms: 3_989,
    };
    assert_eq!(clip.missing_sound, [mic]);

    // Without a microphone all of its track is missing, from the first picture on.
    let mut recording = Recording::new(30, PLENTY);
    recording.silent = [false, false, true];
    recording.record(600);
    let clip = recording.press(10, 0);
    // 10 seconds are 468.75 packets.
    let mic = MissingSound {
        track: Track::Mic,
        missing_ms: 10_005,
    };
    assert_eq!(clip.missing_sound, [mic]);

    // A track that begins with the first picture lacks only the packet before it, which nobody
    // would hear.
    let mut recording = Recording::new(30, PLENTY);
    recording.sound = [1; 3];
    recording.record(600);
    let clip = recording.press(10, 0);
    assert_eq!(clip.packets.filled, [1; 3]);
    assert_eq!(clip.missing_sound, []);
}

#[test]
fn the_byte_limit_is_the_peak_and_a_tenth() {
    let mbps = 1_000_000;
    let cap = |peak, seconds, rate| cap_bytes(peak, keep_ticks(seconds, 0, rate), rate);
    // 40 Mbps for 301 seconds are 1,505 MB.
    assert_eq!(cap(40 * mbps, 300, FrameRate::Fps60), 1_655_500_000);
    assert_eq!(cap(40 * mbps, 300, FrameRate::Fps120), 1_655_500_000);
    assert_eq!(cap(20 * mbps, 30, FrameRate::Fps30), 85_250_000);
    assert!(cap(u32::MAX, 599, FrameRate::Fps60) > 300_000_000_000);
}

#[test]
fn the_status_says_how_long_a_clip_can_be() {
    let mut recording = Recording::new(30, PLENTY);
    let status = |r: &Recording| {
        let BufferStatus {
            buffered_ms,
            capacity_ms,
            bytes,
        } = r.buffer.status();
        (buffered_ms, capacity_ms, bytes)
    };
    assert_eq!(status(&recording), (0, 30_000, 0));
    recording.record(600);
    // 600 pictures, and 470 packets for each track.
    assert_eq!(status(&recording), (10_000, 30_000, 741_000));
    recording.record(1_800);
    assert_eq!(status(&recording).0, 30_000);
    // The newest stretch counts. It begins with the first picture after a pause.
    recording.pause(600);
    assert_eq!(status(&recording).0, 30_000);
    recording.record(60);
    assert_eq!(status(&recording).0, 1_000);

    // An encoder that makes twice what it was asked for: 60 s become 27.
    let bits = (60 * PICTURE + 3 * 47 * SOUND) as u32 * 8;
    let mut recording = Recording::new(60, bits / 2 * 10 / 11);
    recording.record(3_600);
    let (buffered, capacity, bytes) = status(&recording);
    assert!((29_000..=31_000).contains(&capacity), "{capacity}");
    assert!((29_000..=31_000).contains(&buffered), "{buffered}");
    assert!(bytes <= recording.buffer.cap as u64);
    let clip = recording.press(60, 0);
    assert_eq!(reason(&clip), Some(ShortenedReason::MemoryLimit));
}

/// A plan that nobody takes for a while: the clock says when nothing more will come.
#[test]
fn a_clip_is_ready_with_its_last_packets_or_three_seconds_after_the_press() {
    let mut recording = Recording::new(30, PLENTY);
    recording.record(1_800);
    let (pressed, tick) = (recording.now() + HNS / 60, HNS / 60);
    let plan = recording.buffer.plan(10, pressed).unwrap();
    assert!(!plan.ready(pressed));
    recording.picture();
    assert!(!plan.ready(pressed + tick), "the sound isn't there");
    recording.hear();
    assert!(plan.ready(pressed + tick));

    let plan = recording.buffer.plan(10, pressed + 60 * tick).unwrap();
    assert!(!plan.ready(pressed + 180 * tick));
    assert!(plan.ready(pressed + 182 * tick));
}
