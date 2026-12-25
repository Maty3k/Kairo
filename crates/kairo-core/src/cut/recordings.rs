// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole recordings, from the encoders' packets to the clip: what a player can run into, a random
//! test, and timings.
//!
//! A [`Recording`] keeps a plain list of every packet it pushed. From that list alone it works
//! out, by brute force, what the ring's rules (cookbook §5.2) say about every plan, wait and
//! clip, and compares them whole. Every packet is named after its stream and pts, so a clip with
//! the wrong packet in a right place fails too. The numbers in the tests come from a separate
//! Python model.

use std::hint::black_box;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use super::{CutError, CutPlan, Snapshot};
use crate::ring::fill::{Id, SILENT, audio, ring, video};
use crate::ring::{AAC_FRAME, MAX_CLIP_SECONDS, Pkt, Ring, keep_ticks};
use crate::timeline::{FrameRate, SAMPLE_RATE};

/// A picture that was pushed.
struct Picture {
    pts: i64,
    key: bool,
    epoch: u32,
    segment: u64,
}

/// A track's source.
struct Sound {
    /// False while its packets get lost.
    on: bool,
    /// How many ticks after the picture its packets come.
    lag: i64,
    /// The next packet's pts.
    next: i64,
    /// The pts of every packet that was pushed.
    pushed: Vec<i64>,
}

/// A recording in progress: a picture every tick, a keyframe every second, and sound 250 ms
/// behind the picture.
struct Recording {
    ring: Ring<Id>,
    hz: i64,
    spt: i64,
    /// The clock's tick.
    now: i64,
    /// False while no picture comes.
    picture: bool,
    epoch: u32,
    /// Pictures since the last keyframe.
    gop: i64,
    pictures: Vec<Picture>,
    sounds: Vec<Sound>,
    saves: u64,
}

/// A key press whose clip isn't taken yet.
#[derive(Debug)]
struct Save {
    id: u64,
    plan: CutPlan,
    pressed: i64,
    pinned: bool,
}

/// What came of a key press.
struct Clip {
    plan: CutPlan,
    snapshot: Snapshot<Id>,
    /// Ticks from the press until the clip was ready.
    waited: i64,
}

impl Recording {
    fn new(rate: FrameRate, tracks: usize, keep: i64, cap_bytes: usize) -> Self {
        let sound = |_| Sound {
            on: true,
            lag: rate.hz() / 4,
            next: -AAC_FRAME,
            pushed: Vec::new(),
        };
        Self {
            ring: ring(rate, tracks, keep, cap_bytes),
            hz: rate.hz(),
            spt: rate.samples_per_tick(),
            now: -1,
            picture: true,
            epoch: 0,
            gop: 0,
            pictures: Vec::new(),
            sounds: (0..tracks).map(sound).collect(),
            saves: 0,
        }
    }

    /// Records for `ticks` more ticks.
    fn run(&mut self, ticks: i64) {
        for _ in 0..ticks {
            self.now += 1;
            if self.picture {
                self.push_picture();
            }
            for (track, sound) in self.sounds.iter_mut().enumerate() {
                while sound.next + AAC_FRAME <= (self.now - sound.lag) * self.spt {
                    if sound.on {
                        let pkt = audio(track, sound.next);
                        self.ring.push_audio(track, pkt).unwrap();
                        sound.pushed.push(sound.next);
                    }
                    sound.next += AAC_FRAME;
                }
            }
        }
    }

    fn push_picture(&mut self) {
        let (pts, epoch, key) = (self.now, self.epoch, self.gop == 0);
        let segment = self.pictures.last().map_or(0, |last| {
            let new = epoch != last.epoch || pts - last.pts > 2 * self.hz;
            last.segment + u64::from(new)
        });
        // Whatever length the encoder gives a picture, in a clip it lasts 1 tick.
        let dur = 0;
        let pkt = Pkt {
            key,
            dur,
            ..video(pts)
        };
        self.ring.push_video(epoch, pkt).unwrap();
        self.pictures.push(Picture {
            pts,
            key,
            epoch,
            segment,
        });
        self.gop = (self.gop + 1) % self.hz;
    }

    /// Replaces the encoder: the next picture is a new epoch's first keyframe.
    fn restart(&mut self) {
        self.epoch += 1;
        self.gop = 0;
    }

    /// Stops the picture for `ticks`, and the sound too unless `sound_runs`.
    fn pause(&mut self, ticks: i64, sound_runs: bool) {
        self.picture = false;
        self.sounds.iter_mut().for_each(|s| s.on = sound_runs);
        self.run(ticks);
        self.picture = true;
        self.sounds.iter_mut().for_each(|s| s.on = true);
    }

    /// The pictures the ring still holds.
    fn held(&self) -> &[Picture] {
        &self.pictures[self.pictures.len() - self.ring.len()..]
    }

    /// Plans a save and pins it.
    fn plan(&mut self, t: i64, pre: i64, post: i64) -> Result<Save, CutError> {
        let plan = self.ring.plan_cut(t, pre, post);
        let what = format!("{pre} + {post} ticks at {t}, now {}", self.now);
        assert_eq!(plan, self.expected_plan(t, pre, post), "{what}");
        let plan = plan?;
        self.saves += 1;
        self.ring.pin(self.saves, plan.start_pts);
        Ok(Save {
            id: self.saves,
            plan,
            pressed: self.now,
            pinned: true,
        })
    }

    /// The mistake [`CutError::StartGone`] is for.
    fn forget_pin(&mut self, save: &mut Save) {
        self.ring.unpin(save.id);
        save.pinned = false;
    }

    /// The save's result once it is ready.
    fn take(&mut self, save: &Save) -> Option<Result<Snapshot<Id>, CutError>> {
        let ready = self.ring.ready(&save.plan, self.now);
        assert_eq!(ready, self.is_ready(&save.plan), "{save:?}, {}", self.now);
        let latest = save.pressed.max(save.plan.end_pts) + 3 * self.hz + 1;
        assert!(ready || self.now < latest, "{save:?} hangs");
        if !ready {
            return None;
        }
        let snapshot = self.ring.snapshot(&save.plan);
        let expected = self.expected_snapshot(&save.plan);
        assert!(snapshot == expected, "{save:?}, now {}", self.now);
        assert!(snapshot.is_ok() || !save.pinned, "{save:?} lost its start");
        self.ring.unpin(save.id);
        Some(snapshot)
    }

    /// Records on until the save's clip is ready.
    fn finish(&mut self, save: Save) -> Clip {
        loop {
            if let Some(snapshot) = self.take(&save) {
                return Clip {
                    plan: save.plan,
                    snapshot: snapshot.unwrap(),
                    waited: self.now - save.pressed,
                };
            }
            self.run(1);
        }
    }

    /// Presses the key for a clip of the last `seconds`.
    fn press(&mut self, seconds: i64) -> Clip {
        let save = self.plan(self.now, seconds * self.hz, 0).unwrap();
        self.finish(save)
    }

    fn expected_plan(&self, t: i64, pre: i64, post: i64) -> Result<CutPlan, CutError> {
        let keys = || self.held().iter().filter(|p| p.key);
        keys().next().ok_or(CutError::Empty)?;
        let key = keys().rfind(|p| p.pts <= t);
        let segment = key.ok_or(CutError::BeforeBuffer(t))?.segment;
        let of_clip = |p: &&Picture| p.segment == segment;
        let last = self.held().iter().rfind(of_clip).unwrap().pts;
        let t = if t - last > 3 * self.hz { last } else { t };
        let early = keys().filter(of_clip).rfind(|p| p.pts <= t - pre);
        Ok(CutPlan {
            segment,
            start_pts: early.or(keys().find(of_clip)).unwrap().pts,
            end_pts: t + post,
            truncated: early.is_none(),
        })
    }

    /// True if the ring no longer holds the plan's first keyframe.
    fn is_gone(&self, plan: &CutPlan) -> bool {
        self.held()[0].pts > plan.start_pts
    }

    fn is_ready(&self, plan: &CutPlan) -> bool {
        if self.is_gone(plan) {
            return true;
        }
        let newest = self.pictures.last().unwrap();
        let picture = newest.pts >= plan.end_pts
            || newest.segment > plan.segment
            || self.now - newest.pts > 3 * self.hz;
        let of_clip = |p: &&Picture| p.segment == plan.segment && p.pts <= plan.end_pts;
        let last = self.pictures.iter().rev().find(of_clip).unwrap();
        let sound = |s: &Sound| match s.pushed.last() {
            None => true,
            Some(pts) => {
                let end = pts + AAC_FRAME;
                end >= (last.pts + 1) * self.spt || self.now * self.spt - end > 3 * SAMPLE_RATE
            }
        };
        picture && self.sounds.iter().all(sound)
    }

    fn expected_snapshot(&self, plan: &CutPlan) -> Result<Snapshot<Id>, CutError> {
        if self.is_gone(plan) {
            return Err(CutError::StartGone(plan.start_pts));
        }
        let of_clip = |p: &&Picture| {
            p.segment == plan.segment && (plan.start_pts..=plan.end_pts).contains(&p.pts)
        };
        let pictures: Vec<&Picture> = self.pictures.iter().filter(of_clip).collect();
        let (first, last) = (pictures[0], pictures[pictures.len() - 1]);
        let (a0, end) = (first.pts * self.spt, (last.pts + 1) * self.spt);
        let rebased = |pkt: Pkt<Id>, by: i64| Pkt {
            pts: pkt.pts - by,
            dts: pkt.pts - by,
            ..pkt
        };
        let video = pictures.iter().map(|p| {
            let pkt = Pkt {
                key: p.key,
                ..video(p.pts)
            };
            rebased(pkt, first.pts)
        });
        let mut filled = vec![0; self.sounds.len()];
        let mut tracks = Vec::new();
        for (track, sound) in self.sounds.iter().enumerate() {
            // One packet before the last place at or before K on the first packet's grid.
            let grid = sound.pushed.first().copied().unwrap_or(0);
            let on_grid = |at: &i64| (at - grid) % AAC_FRAME == 0;
            let mut place = (a0 - AAC_FRAME + 1..=a0).find(on_grid).unwrap() - AAC_FRAME;
            let mut packets = Vec::new();
            while place < end {
                let mut pkt = audio(track, place);
                if sound.pushed.binary_search(&place).is_err() {
                    filled[track] += 1;
                    pkt.bytes = 0;
                    pkt.payload.1 = SILENT;
                }
                packets.push(rebased(pkt, a0));
                place += AAC_FRAME;
            }
            tracks.push(packets);
        }
        Ok(Snapshot {
            epoch: first.epoch,
            rate: self.ring.rate(),
            video: video.collect(),
            audio: tracks,
            filled,
            end_truncated: last.pts < plan.end_pts,
        })
    }
}

/// A 60 fps recording for a 30-second key.
fn recording(tracks: usize) -> Recording {
    let rate = FrameRate::Fps60;
    Recording::new(rate, tracks, keep_ticks(30, 0, rate), usize::MAX)
}

#[test]
fn the_pc_is_locked_for_20_seconds_or_10_minutes() {
    // The last picture before the pause is tick 3,629, half a second into a GOP. An encoder that
    // isn't restarted goes on from there, so its next keyframe comes half a second after the
    // resume. Until then a press gives what the ring still has from before the pause.
    let cases = [
        // Pause, encoder restarted, press after the resume → K, pictures, shortened.
        (1_200, false, 10, 2_940, 690, true),
        (1_200, false, 600, 4_860, 570, true),
        (1_200, false, 2_400, 5_400, 1_830, false),
        (1_200, true, 10, 4_830, 10, true),
        (1_200, true, 600, 4_830, 600, true),
        (1_200, true, 2_400, 5_370, 1_860, false),
        (36_000, false, 10, 3_540, 90, true),
        (36_000, false, 600, 39_660, 570, true),
        (36_000, true, 10, 39_630, 10, true),
        (36_000, true, 600, 39_630, 600, true),
    ];
    for (pause, restarted, after, start, pictures, shortened) in cases {
        for sound_runs in [false, true] {
            let mut rec = recording(3);
            rec.run(3_630);
            rec.pause(pause, sound_runs);
            if restarted {
                rec.restart();
            }
            rec.run(after);
            let clip = rec.press(30);
            let what = format!("{pause}, {restarted}, {after}, sound {sound_runs}");
            assert_eq!(clip.plan.start_pts, start, "{what}");
            assert_eq!(clip.snapshot.video.len(), pictures, "{what}");
            assert_eq!(clip.plan.truncated, shortened, "{what}");
            // Sound that stops with the picture takes its last 250 ms with it.
            let lost = if start < 3_630 && !sound_runs { 13 } else { 0 };
            assert_eq!(clip.snapshot.filled, [lost; 3], "{what}");
            // Nothing to wait for if the clip is from before the pause.
            assert_eq!(clip.waited == 0, start < 3_630, "{what}");
        }
    }
}

#[test]
fn a_press_during_a_pause_gives_the_last_30_seconds_before_it() {
    let mut rec = recording(3);
    rec.run(3_630);
    rec.picture = false;
    rec.run(18_000);
    let clip = rec.press(30);
    assert_eq!((clip.plan.start_pts, clip.plan.end_pts), (1_800, 3_629));
    assert_eq!((clip.plan.truncated, clip.waited), (false, 0));
}

#[test]
fn a_lost_packet_is_21_ms_of_silence() {
    let mut rec = recording(3);
    rec.run(3_600);
    assert_eq!(rec.sounds[1].next, 2_867_200);
    rec.sounds[1].next += AAC_FRAME;
    rec.run(600);
    let clip = rec.press(30);
    assert_eq!((clip.plan.start_pts, clip.waited), (2_340, 17));
    assert_eq!(clip.snapshot.filled, [0, 1, 0]);
    let mut silent = clip.snapshot.audio[1]
        .iter()
        .filter(|p| p.payload == (2, SILENT));
    assert_eq!(silent.next().map(|p| p.pts), Some(995_200));
}

#[test]
fn a_track_that_dies_costs_one_wait_of_3_seconds() {
    let mut rec = recording(3);
    rec.run(3_600);
    rec.sounds[2].on = false;
    // 1 s later its last packet, which ended at tick 3,584, could still be followed by more.
    rec.run(60);
    let clip = rec.press(30);
    assert_eq!((clip.snapshot.video.len(), clip.waited), (1_860, 106));
    assert_eq!(clip.snapshot.filled, [0, 0, 60]);
    rec.run(6_000);
    let clip = rec.press(30);
    assert_eq!((clip.snapshot.video.len(), clip.waited), (1_846, 17));
    assert_eq!(clip.snapshot.filled, [0, 0, 1_444]);
    assert_eq!(clip.snapshot.audio[2].len(), 1_444);
}

#[test]
fn a_track_that_starts_late_is_silent_until_then() {
    let mut rec = recording(3);
    rec.sounds[1].on = false;
    rec.sounds[2].on = false;
    rec.run(600);
    // Track 1 starts after 10 s, on a grid of its own. Track 2 never does.
    rec.sounds[1].on = true;
    rec.sounds[1].next += 300;
    rec.run(600);
    let clip = rec.press(15);
    assert_eq!((clip.plan.start_pts, clip.waited), (240, 18));
    assert_eq!(clip.snapshot.filled, [0, 270, 752]);
    let first = clip.snapshot.audio.iter().map(|track| track[0].pts);
    assert_eq!(first.collect::<Vec<_>>(), [-1_536, -1_236, -1_536]);
}

#[test]
fn a_press_after_the_game_closed_gives_its_last_30_seconds() {
    // The last picture is tick 3,599. The game's own sound (track 1) ends with it.
    let cases = [
        // 0.5 s later the picture may still come back, so the save waits until it is 3 s old.
        (30, 1_800, 1_800, true, 151),
        (300, 1_740, 1_860, false, 0),
        (3_600, 1_740, 1_860, false, 0),
    ];
    for (after, start, pictures, end_truncated, waited) in cases {
        let mut rec = recording(3);
        rec.run(3_600);
        rec.picture = false;
        rec.sounds[1].on = false;
        rec.run(after);
        let clip = rec.press(30);
        assert_eq!((clip.plan.start_pts, clip.waited), (start, waited));
        assert_eq!(clip.snapshot.video.len(), pictures);
        assert_eq!(clip.snapshot.end_truncated, end_truncated);
        assert_eq!(clip.snapshot.filled, [0, 13, 0]);
    }
}

#[test]
fn the_picture_stops_just_as_the_key_is_pressed() {
    let mut rec = recording(3);
    rec.run(3_600);
    rec.picture = false;
    rec.run(3);
    let clip = rec.press(30);
    assert_eq!((clip.plan.start_pts, clip.plan.end_pts), (1_800, 3_602));
    // Ready 3 s and a tick after the last picture, 3 ticks before the press.
    assert_eq!((clip.snapshot.video.len(), clip.waited), (1_800, 178));
    assert!(clip.snapshot.end_truncated);
}

#[test]
fn an_encoder_restart_ends_one_clip_and_starts_the_next() {
    let mut rec = recording(3);
    rec.run(3_600);
    // 2 s of post-roll, and the encoder is replaced after 0.5 s of it.
    let save = rec.plan(3_599, 1_800, 120).unwrap();
    rec.run(30);
    rec.restart();
    let clip = rec.finish(save);
    assert_eq!((clip.plan.start_pts, clip.plan.end_pts), (1_740, 3_719));
    assert_eq!((clip.snapshot.epoch, clip.snapshot.video.len()), (0, 1_890));
    assert_eq!((clip.snapshot.end_truncated, clip.waited), (true, 47));
    // 5 s after the restart there are 5 s to save.
    rec.run(283);
    let clip = rec.press(30);
    assert_eq!((clip.plan.start_pts, clip.plan.end_pts), (3_630, 3_929));
    assert_eq!((clip.snapshot.epoch, clip.snapshot.video.len()), (1, 300));
    assert!(clip.plan.truncated);
}

#[test]
fn sound_that_arrives_after_the_plan_is_in_the_clip() {
    // The encoder restarts at tick 600 and the hotkey comes 5 ticks later, so K = 600 before any
    // sound covering it has reached the ring.
    let mut rec = recording(1);
    rec.sounds[0].lag = 12;
    rec.run(600);
    rec.restart();
    rec.run(6);
    let clip = rec.press(30);
    assert_eq!((clip.plan.start_pts, clip.plan.truncated), (600, true));
    assert_eq!((clip.waited, &clip.snapshot.filled[..]), (14, &[0][..]));
    // The packet covering K and the one before, as P8 asks.
    let pts = clip.snapshot.audio[0].iter().map(|p| p.pts);
    assert_eq!(pts.take(2).collect::<Vec<_>>(), [-1_792, -768]);
}

#[test]
fn two_saves_at_once_both_get_their_clip() {
    let mut rec = recording(3);
    rec.run(3_600);
    // 5 s of post-roll, and a second press after 1 s of it.
    let first = rec.plan(3_599, 1_800, 300).unwrap();
    rec.run(60);
    let second = rec.press(15);
    assert_eq!(second.plan.start_pts, 2_700);
    assert_eq!(second.snapshot.video.len(), 960);
    // By now only the first save's own pin still holds its K, tick 1,740.
    let first = rec.finish(first);
    assert_eq!(first.plan.start_pts, 1_740);
    assert_eq!(first.snapshot.video.len(), 2_160);
}

#[test]
fn a_forgotten_pin_is_an_error_and_not_a_broken_clip() {
    let mut rec = recording(3);
    rec.run(3_600);
    let mut save = rec.plan(3_599, 1_800, 300).unwrap();
    rec.forget_pin(&mut save);
    // K, tick 1,740, is evicted once the keyframe after it is 31 s old.
    rec.run(60);
    assert_eq!(rec.take(&save), None);
    rec.run(1);
    assert_eq!(rec.take(&save), Some(Err(CutError::StartGone(1_740))));
}

#[test]
fn a_five_minute_clip_fits_the_ring_made_for_it() {
    // Rate, K, pictures and packets per track. K is the last keyframe 5 minutes before the key,
    // which comes at the last tick of 320 s.
    let cases = [
        (FrameRate::Fps60, 1_140, 18_060, 14_111),
        (FrameRate::Fps120, 2_280, 36_120, 14_111),
    ];
    for (rate, start, pictures, packets) in cases {
        let keep = keep_ticks(MAX_CLIP_SECONDS, 0, rate);
        let mut rec = Recording::new(rate, 5, keep, usize::MAX);
        rec.run(320 * rate.hz());
        assert!(rec.ring.retained_ticks() >= keep);
        let Clip { plan, snapshot, .. } = rec.press(300);
        assert_eq!((plan.start_pts, plan.truncated), (start, false));
        assert_eq!(snapshot.video.len(), pictures);
        assert!(snapshot.audio.iter().all(|track| track.len() == packets));
        assert_eq!(snapshot.filled, [0; 5]);
        // The muxer gets every packet once, in order, on its own stream.
        let order = snapshot.interleaved();
        assert_eq!(order.len(), pictures + 5 * packets);
        assert!(order.iter().all(|&(stream, p)| p.payload.0 == stream));
        let time = |&(stream, p): &(usize, &Pkt<Id>)| match stream {
            0 => (p.pts * rec.spt, 0),
            _ => (p.pts, stream),
        };
        assert!(order.is_sorted_by_key(time));
    }
}

/// Random numbers from a seed, by a linear congruential generator.
struct Lcg(u64);

impl Lcg {
    /// A number from `range`.
    fn pick(&mut self, range: Range<i64>) -> i64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        range.start + (self.0 >> 33) as i64 % (range.end - range.start)
    }

    /// True once in `n` times.
    fn one_in(&mut self, n: i64) -> bool {
        self.pick(0..n) == 0
    }
}

#[test]
fn random_recordings_give_the_clips_the_rules_ask_for() {
    for seed in 0..80 {
        random_recording(seed);
    }
}

/// 30 s of recording in which everything goes wrong now and then, with about 2 presses a second.
fn random_recording(seed: u64) {
    println!("seed {seed}");
    let mut random = Lcg(seed);
    let rates = [FrameRate::Fps30, FrameRate::Fps60, FrameRate::Fps120];
    let rate = rates[random.pick(0..3) as usize];
    let hz = rate.hz();
    let longest = random.pick(1..7);
    let keep = keep_ticks(longest as u32, 1, rate);
    // Usually enough memory, sometimes for half of it or for nothing.
    let cap = match random.pick(0..6) {
        0 => 0,
        1 => 25_000 * keep as usize,
        _ => usize::MAX,
    };
    let mut rec = Recording::new(rate, random.pick(0..6) as usize, keep, cap);
    // The ticks at which the picture and each track come back.
    let mut picture = if random.one_in(4) {
        random.pick(0..5 * hz)
    } else {
        0
    };
    let mut tracks = vec![0; rec.sounds.len()];
    for (sound, back) in rec.sounds.iter_mut().zip(&mut tracks) {
        // A grid of its own, and up to 0.5 s behind the picture or ahead of it.
        sound.next += random.pick(0..AAC_FRAME);
        sound.lag = random.pick(-hz / 2..hz / 2 + 1);
        if random.one_in(3) {
            *back = random.pick(0..20 * hz);
        }
    }
    let mut saves: Vec<(i64, Save)> = Vec::new();
    for tick in 0..30 * hz {
        if tick > picture && random.one_in(5 * hz) {
            // The picture stops for about the longest hole a clip may have, for about as long as
            // a save waits, or for up to 12 s; with or without the sound and the encoder.
            let stops = [2 * hz, 3 * hz, random.pick(2..12 * hz)];
            picture = rec.now + stops[random.pick(0..3) as usize] + random.pick(-1..3);
            if random.one_in(2) {
                tracks.iter_mut().for_each(|back| *back = picture);
            }
            if random.one_in(2) {
                rec.restart();
            }
        }
        if random.one_in(15 * hz) {
            rec.restart();
        }
        for back in &mut tracks {
            // A packet or a few get lost, or the track dies for a while.
            if random.one_in(2 * hz) {
                *back = tick + random.pick(1..hz / 8);
            } else if random.one_in(20 * hz) {
                *back = tick + random.pick(1..20 * hz);
            }
        }
        rec.picture = tick >= picture;
        for (sound, back) in rec.sounds.iter_mut().zip(&tracks) {
            sound.on = tick >= *back;
        }
        rec.run(1);
        saves.retain(|(from, save)| tick < *from || rec.take(save).is_none());
        if random.one_in(hz / 2) {
            check_memory(&rec, keep, cap, !saves.is_empty());
            // The press may reach the ring late or be ahead of the encoder.
            let t = tick + random.pick(-hz / 4..3);
            let pre = if random.one_in(8) {
                1
            } else {
                random.pick(1..longest * hz + 1)
            };
            let post = random.pick(0..2) * random.pick(0..hz + 1);
            if let Ok(mut save) = rec.plan(t, pre, post) {
                if random.one_in(10) {
                    rec.forget_pin(&mut save);
                }
                // The save's thread may be busy with another one.
                saves.push((tick + random.pick(0..3) * random.pick(0..hz), save));
            }
        }
    }
    // The game closes. Every save still comes to an end, or `take` panics.
    rec.picture = false;
    while !saves.is_empty() {
        rec.run(1);
        saves.retain(|(_, save)| rec.take(save).is_none());
    }
}

/// The ring holds whole GOPs, as many as it was asked for and no more. Of the sound it holds what
/// belongs to these pictures, and at most 3 s (141 packets) from before the first one and from
/// each time they stopped.
fn check_memory(rec: &Recording, keep: i64, cap: usize, pinned: bool) {
    // Only a picture evicts, so sound without one may come on top of the byte cap.
    let sound_alone = 141 * rec.sounds.len();
    let Some(newest) = rec.pictures.last() else {
        assert!(rec.ring.bytes() <= 400 * sound_alone);
        return;
    };
    let held = rec.held();
    assert!(held[0].key);
    let keys: Vec<i64> = held.iter().filter(|p| p.key).map(|p| p.pts).collect();
    if keys.len() > 2 && !pinned {
        assert!(newest.pts - keys[1] < keep);
        assert!(rec.ring.bytes() <= cap.saturating_add(400 * sound_alone));
    }
    if held.len() < rec.pictures.len() {
        assert!(keys.len() >= 2);
        assert!(cap < usize::MAX || newest.pts - keys[0] >= keep);
    }
    let mut packets = sound_alone;
    for pictures in held.chunk_by(|a, b| a.segment == b.segment) {
        let (first, last) = (pictures[0].pts, pictures[pictures.len() - 1].pts);
        packets += sound_alone;
        for sound in &rec.sounds {
            // Sound comes up to 0.5 s after its picture.
            let before = |tick| sound.pushed.partition_point(|&pts| pts < tick * rec.spt);
            packets += before(last + 1) - before(first - rec.hz);
        }
    }
    assert!(rec.ring.bytes() <= 50_000 * held.len() + 400 * packets);
}

/// Prints how long a 5-minute clip takes at 120 fps with 5 tracks:
/// `cargo test --release -p kairo-core --lib timings -- --ignored --nocapture`
#[test]
#[ignore = "prints timings; run it alone in a release build"]
fn timings_of_a_five_minute_clip() {
    // As in the engine, each packet has a reference count of its own, on a cache line of its own.
    let shared = |pkt: Pkt<Id>| Pkt {
        pts: pkt.pts,
        dts: pkt.dts,
        dur: pkt.dur,
        key: pkt.key,
        bytes: pkt.bytes,
        payload: Arc::new([pkt.pts; 32]),
    };
    let rate = FrameRate::Fps120;
    let keep = keep_ticks(MAX_CLIP_SECONDS, 0, rate);
    let silent = (0..5).map(|_| Arc::new([0; 32])).collect();
    let mut ring = Ring::new(rate, silent, keep, usize::MAX).unwrap();
    for tick in 0..keep + 240 {
        let key = tick % 120 == 0;
        ring.push_video(0, shared(Pkt { key, ..video(tick) }))
            .unwrap();
        for track in 0..5 {
            let mut next = ring.audio()[track].last.map_or(0, |last| last + AAC_FRAME);
            while next + AAC_FRAME <= (tick + 1) * rate.samples_per_tick() {
                ring.push_audio(track, shared(audio(track, next))).unwrap();
                next += AAC_FRAME;
            }
        }
    }
    let now = keep + 230;
    let plan = ring.plan_cut(now, 300 * rate.hz(), 0).unwrap();
    let snapshot = ring.snapshot(&plan).unwrap();
    let sound: usize = snapshot.audio.iter().map(Vec::len).sum();
    println!("{} pictures, {sound} audio packets", snapshot.video.len());
    time("plan_cut", || ring.plan_cut(now, 300 * rate.hz(), 0));
    time("ready", || ring.ready(&plan, now));
    time("snapshot", || ring.snapshot(&plan));
    time("interleaved", || snapshot.interleaved().len());
}

/// Prints how long `work` takes, without the time to drop its result. Each run first fills the
/// CPU's caches with something else, as a game does between two saves.
fn time<T>(name: &str, work: impl Fn() -> T) {
    let mut other = vec![0_u8; 128 << 20];
    let mut took: Vec<f64> = Vec::new();
    for _ in 0..21 {
        black_box(&mut other)
            .iter_mut()
            .step_by(64)
            .for_each(|byte| *byte += 1);
        let start = Instant::now();
        let result = black_box(work());
        took.push(start.elapsed().as_secs_f64() * 1e6);
        drop(result);
    }
    took.sort_by(f64::total_cmp);
    println!(
        "{name}: median {:.1} µs, worst {:.1} µs",
        took[10], took[20]
    );
}
