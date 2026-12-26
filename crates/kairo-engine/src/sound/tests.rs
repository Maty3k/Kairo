// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound with made-up sources and a clock that the tests move. A stand-in for FFmpeg's encoder
//! keeps the blocks it gets, so this runs on every system. `real` has FFmpeg's encoder, a clip's
//! file with its decoder, and the thread.
//!
//! Every time here is in seconds since sample 0.

use std::collections::VecDeque;
use std::mem;
use std::ops::Range;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use kairo_audio::Event;
use kairo_core::ring::AAC_FRAME;
use kairo_core::testsig::{self, Tone};
use kairo_core::timeline::{HNS_PER_SECOND, SAMPLE_RATE};
use kairo_verify::analyze::audio::{Detector, RATE};

use super::mixing::{Mixing, Outlet};
use super::*;

#[cfg(windows)]
mod real;

/// Sample 0, in QPC time.
const START_HNS: i64 = 987_654_321_012;
/// The tracks, by number.
const MIX: usize = 0;
const GAME: usize = 1;
const MIC: usize = 2;
/// The sources' own tracks, and what they beep.
const SOURCES: [(usize, Tone); 2] = [(GAME, Tone::Game), (MIC, Tone::Mic)];

/// A made-up source, which beeps once a second: the game on the second, the microphone a quarter of
/// a second after it.
struct Source {
    to: Sender<Event>,
    tone: Tone,
    /// The channels it records on. The right one is half as loud.
    channels: usize,
    /// When its next frame is recorded.
    at: Option<f64>,
    /// By how many parts in a million its clock is fast.
    ppm: f64,
    /// By how much the times it gives are off, at most.
    jitter: f64,
    /// How long after its last frame a packet comes.
    late: f64,
    /// What its next packet says of the sound before it: Windows' flag, and the frames lost.
    lost: (bool, u32),
    sent: u32,
}

impl Source {
    fn open(&mut self, at: f64, channels: usize) {
        (self.at, self.channels) = (Some(at), channels);
        self.to.send(Event::Open { channels }).unwrap();
    }

    fn close(&mut self, why: &str) {
        self.at = None;
        self.to.send(Event::Closed { why: why.into() }).unwrap();
    }

    fn lose(&mut self, seconds: f64, discontinuity: bool, lost_frames: u32) {
        self.at = self.at.map(|at| at + seconds);
        self.lost = (discontinuity, lost_frames);
    }

    /// Its next packet, if that has come by `now`.
    fn packet(&mut self, now: f64) -> Option<Event> {
        let frame = 1.0 / (RATE * (1.0 + self.ppm / 1e6));
        let first = self.at.filter(|at| at + 480.0 * frame + self.late <= now)?;
        self.at = Some(first + 480.0 * frame);
        self.sent += 1;
        let frames = (0..480).map(|n| sound(self.tone, first + f64::from(n) * frame) as f32);
        let samples = frames.flat_map(|s| [s, 0.5 * s].into_iter().take(self.channels));
        // From one end to the other, in steps that don't repeat soon.
        let off = self.jitter * (f64::from(self.sent * 7 % 19) / 9.0 - 1.0);
        let (discontinuity, lost_frames) = mem::take(&mut self.lost);
        Some(Event::Packet {
            ts_hns: hns(first + off),
            data: samples.collect(),
            discontinuity,
            timestamp_error: false,
            lost_frames,
        })
    }

    fn send(&mut self, now: f64) {
        while let Some(packet) = self.packet(now) {
            self.to.send(packet).unwrap();
        }
    }
}

/// What `tone` sounds like at `t`: a beep of 100 ms every second, at −30 dBFS.
fn sound(tone: Tone, t: f64) -> f64 {
    let t = t - offset(tone);
    testsig::tone_burst_at(f64::from(tone.hz()), testsig::BEEP_MS, t - t.floor())
}

fn offset(tone: Tone) -> f64 {
    f64::from(tone.offset_ms()) / 1_000.0
}

fn hns(t: f64) -> i64 {
    START_HNS + (t * HNS_PER_SECOND as f64).round() as i64
}

/// The sound with its sources and its clock.
struct Rig<O: Outlet> {
    mixing: Mixing<O>,
    game: Source,
    mic: Source,
    now: f64,
}

impl<O: Outlet> Rig<O> {
    /// A recording that starts now. Both sources are still to come.
    fn new(outlet: O) -> Rig<O> {
        let source = |tone, channels| {
            let (to, from) = channel();
            let source = Source {
                to,
                tone,
                channels,
                at: None,
                ppm: 0.0,
                jitter: 0.0,
                late: 0.02,
                lost: (false, 0),
                sent: 0,
            };
            (source, from)
        };
        let ((game, from_game), (mic, from_mic)) = (source(Tone::Game, 2), source(Tone::Mic, 1));
        Rig {
            mixing: Mixing::new(START_HNS, from_game, from_mic, outlet).unwrap(),
            game,
            mic,
            now: 0.0,
        }
    }

    /// The same with both sources open since before it.
    fn open(outlet: O) -> Rig<O> {
        let mut rig = Rig::new(outlet);
        rig.game.open(-0.5, 2);
        rig.mic.open(-0.5, 1);
        rig
    }

    /// The clock goes on to `now`. The sound gets its turn each time Windows' timer lets it.
    fn run(&mut self, now: f64) {
        while self.now < now {
            self.stall((self.now + 0.0156).min(now));
            self.mixing.step(hns(self.now));
        }
    }

    /// The clock and the sources go on to `now`, and the sound doesn't get its turn.
    fn stall(&mut self, now: f64) {
        self.now = now;
        self.game.send(now);
        self.mic.send(now);
    }

    fn hold(&mut self, on: bool) {
        self.mixing.hold(hns(self.now), on);
    }

    fn finish(mut self) -> O {
        self.mixing.finish(hns(self.now));
        self.mixing.into_outlet()
    }
}

/// Stands in for FFmpeg's encoders and the store. As `kairo_encode::aac` says, a block's packet
/// comes out with the second block after it, and the first packet is the one before the first block.
#[derive(Default)]
struct Kept {
    /// What came out for each track: where each block starts, and its samples.
    blocks: [Vec<(i64, Vec<f32>)>; 3],
    /// The packets that the store would get, counted from sample 0.
    packets: [Vec<i64>; 3],
    /// How many encoders each track has had.
    encoders: [usize; 3],
    /// A track, and the blocks with which its encoder fails.
    broken: Option<(usize, Range<i64>)>,
    told: Vec<Told>,
}

/// An encoder's first block, and the blocks it holds back.
type Encoder = (i64, VecDeque<(i64, Vec<f32>)>);

impl Outlet for Kept {
    type Encoder = Encoder;

    fn open(&mut self, track: usize) -> Result<Encoder, String> {
        self.encoders[track] += 1;
        Ok((i64::MAX, VecDeque::new()))
    }

    fn encode(
        &mut self,
        track: usize,
        (first, held_back): &mut Encoder,
        block: &[f32],
        pts: i64,
    ) -> Result<(), String> {
        assert_eq!(block.len(), AAC_FRAME as usize * TRACKS[track].channels);
        assert_eq!(pts % AAC_FRAME, 0, "off the grid");
        let follows = |(last, _): &(i64, Vec<f32>)| last + AAC_FRAME == pts;
        assert!(held_back.back().is_none_or(follows));
        let fails = |(of, blocks): &(usize, Range<i64>)| {
            *of == track && blocks.contains(&(pts / AAC_FRAME))
        };
        if self.broken.as_ref().is_some_and(fails) {
            return Err("no".to_owned());
        }
        *first = pts.min(*first);
        held_back.push_back((pts, block.to_vec()));
        let out = pts - 2 * AAC_FRAME;
        if out >= *first - AAC_FRAME {
            self.packets[track].push(out / AAC_FRAME);
        }
        if out >= *first {
            self.blocks[track].extend(held_back.pop_front());
        }
        Ok(())
    }

    fn tell(&mut self, told: Told) {
        self.told.push(told);
    }
}

impl Kept {
    /// These seconds of one channel of a track, with silence where it is missing.
    fn track(&self, track: usize, channel: usize, seconds: Range<f64>) -> Vec<f32> {
        let [from, to] = [seconds.start, seconds.end].map(|t| (t * RATE) as i64);
        let mut all = vec![0.0; (to - from) as usize];
        for (start, block) in &self.blocks[track] {
            let samples = block.iter().skip(channel).step_by(TRACKS[track].channels);
            for (n, sample) in (start - from..).zip(samples) {
                if let Some(place) = usize::try_from(n).ok().and_then(|n| all.get_mut(n)) {
                    *place = *sample;
                }
            }
        }
        all
    }

    /// Asserts that each track is there for these seconds and no others, with every beep where it
    /// was recorded, on its own track and in the mix.
    fn assert_there(&self, there: [&[Range<f64>]; 3]) {
        let end = there[MIX].last().unwrap().end;
        for (track, there) in there.into_iter().enumerate() {
            self.assert_packets(track, there);
        }
        for (own, tone) in SOURCES {
            for track in [own, MIX] {
                beeps(&self.track(track, 0, 0.0..end), tone, there[own]);
            }
        }
        self.assert_mixed(0.0..end);
    }

    /// Asserts that the store gets a track's packets for these seconds and no others. They may be
    /// one packet off, since a source is looked at every 16 ms, but no packet may be missing
    /// between two others.
    fn assert_packets(&self, track: usize, there: &[Range<f64>]) {
        let mut stretches: Vec<Range<i64>> = Vec::new();
        for &packet in &self.packets[track] {
            match stretches.last_mut() {
                Some(last) if packet <= last.end => {
                    assert_eq!(packet, last.end, "back in time");
                    last.end += 1;
                }
                _ => stretches.push(packet..packet + 1),
            }
        }
        let block = |t: f64| (t * RATE) as i64 / AAC_FRAME;
        // A block needs the packet before it too.
        let due = there.iter().map(|s| block(s.start) - 1..block(s.end) + 1);
        let due: Vec<Range<i64>> = due.collect();
        let near = |(a, b): (&Range<i64>, &Range<i64>)| {
            a.start.abs_diff(b.start) <= 1 && a.end.abs_diff(b.end) <= 1
        };
        let same = stretches.len() == due.len() && stretches.iter().zip(&due).all(near);
        assert!(same, "track {track}: {stretches:?}, not {due:?}");
    }

    /// Asserts that the mix is the sum of the other two, sample by sample: everything here is far
    /// below the level at which the limiter turns it down.
    fn assert_mixed(&self, seconds: Range<f64>) {
        for channel in 0..2 {
            let mix = self.track(MIX, channel, seconds.clone());
            let game = self.track(GAME, channel, seconds.clone());
            let mic = self.track(MIC, 0, seconds.clone());
            let sum = game.iter().zip(&mic).map(|(game, mic)| game + mic);
            let off = mix.iter().zip(sum).position(|(m, s)| (m - s).abs() > 1e-6);
            assert_eq!(off, None, "channel {channel}, from {}", seconds.start);
        }
    }
}

/// Asserts that `sound`, which begins on a whole second, has every beep of `tone` that is whole in
/// these seconds of it and no other, each within a millisecond of where it was recorded. Returns by
/// how many ms each is off.
fn beeps(sound: &[f32], tone: Tone, there: &[Range<f64>]) -> Vec<f64> {
    let found = Detector::new(f64::from(tone.hz())).scan(sound);
    let found: Vec<f64> = found.iter().map(|beep| beep.at / RATE).collect();
    // The detector needs some quiet before a beep, so it can't see one at the very start.
    let holds = |t: &Range<f64>, at: f64| t.start < at - 0.005 && at + 0.1 < t.end;
    let whole = |at: &f64| there.iter().any(|t| holds(t, *at));
    let seconds = 0..=(sound.len() as i64 / SAMPLE_RATE);
    let due = seconds.map(|second| second as f64 + offset(tone));
    let due: Vec<f64> = due.filter(whole).collect();
    assert_eq!(found.len(), due.len(), "{tone:?}: {found:?}, not {due:?}");
    let off = found.iter().zip(&due).map(|(at, due)| 1_000.0 * (at - due));
    let off: Vec<f64> = off.collect();
    assert!(off.iter().all(|off| off.abs() < 1.0), "{tone:?}: {off:?}");
    off
}

/// Everything that can happen to a recording, in 24 seconds: two clocks that drift apart, a
/// microphone that comes late, goes, comes back in stereo and does that again during a hold, a game
/// that goes on in mono and ends early, and a thread that gets no turn when it is held and
/// released, and none for four seconds later. No beep is cut.
fn eventful<O: Outlet>(outlet: O) -> O {
    let mut rig = Rig::new(outlet);
    (rig.game.ppm, rig.mic.ppm, rig.mic.jitter) = (50.0, -100.0, 0.000_3);
    rig.game.open(-0.5, 2);
    rig.mic.close("there is no microphone");
    rig.run(2.5);
    rig.mic.open(2.5, 1);
    rig.run(5.5);
    rig.mic.close("unplugged");
    rig.run(7.6);
    rig.mic.open(7.6, 2);
    rig.run(9.5);
    rig.game.open(9.5, 1);
    rig.run(10.5);
    rig.stall(10.6);
    rig.hold(true);
    rig.run(11.1);
    rig.mic.close("unplugged");
    rig.run(11.6);
    rig.mic.open(11.6, 1);
    rig.run(12.5);
    rig.stall(12.61);
    rig.hold(false);
    rig.run(15.9);
    rig.stall(20.0);
    rig.run(21.5);
    rig.game.close("the game ended");
    rig.run(23.5);
    rig.finish()
}

/// The seconds for which each track of `eventful` is there. When the thread stops getting its turn,
/// it has mixed what is 200 ms old. When it gets it back, it goes on a second before that.
fn eventful_there() -> [Vec<Range<f64>>; 3] {
    let [first, second, third] = [0.0..10.6, 12.61..15.7, 18.8..23.5];
    [
        vec![first.clone(), second.clone(), third.clone()],
        vec![first, second.clone(), 18.8..21.5],
        vec![2.5..5.5, 7.6..10.6, second, third],
    ]
}

#[test]
fn a_sound_is_at_its_moment_on_its_own_track_and_in_the_mix() {
    let mut rig = Rig::open(Kept::default());
    // The error is largest after some 10 s, and gone after 40.
    (rig.game.ppm, rig.mic.ppm, rig.mic.jitter) = (50.0, -100.0, 0.000_3);
    rig.run(60.5);
    let kept = rig.finish();
    let there = &[0.0..60.5];
    kept.assert_there([there; 3]);
    let [game, mic] = SOURCES.map(|(own, tone)| beeps(&kept.track(own, 0, 0.0..60.5), tone, there));
    // The game's first beep can't be seen, the microphone's can.
    let apart = game.iter().zip(&mic[1..]).map(|(a, b)| (a - b).abs());
    let apart = apart.fold(0.0, f64::max);
    eprintln!("off by, in ms: the game {game:.2?}, the microphone {mic:.2?}; apart {apart:.2}");
    assert!(apart < 1.0);
    assert_eq!(kept.encoders, [1; 3]);
    assert_eq!(kept.told, [Told::Open(Track::Game), Told::Open(Track::Mic)]);
}

#[test]
fn what_is_missing_is_left_out_and_everything_else_stays_where_it_was() {
    let kept = eventful(Kept::default());
    kept.assert_there(eventful_there().each_ref().map(|there| &there[..]));
    let loudest = |track, channel, seconds| {
        let sound = kept.track(track, channel, seconds);
        sound.into_iter().fold(0.0, f32::max)
    };
    // A source's right channel is half as loud as its left one. The microphone's track is the mean
    // of both, and a game in mono is on both sides.
    let [mono, stereo] = [3.0..5.0, 8.0..10.0].map(|seconds| loudest(MIC, 0, seconds));
    let [left, right] = [0, 1].map(|channel| loudest(GAME, channel, 8.0..9.5));
    let both = loudest(GAME, 1, 13.0..15.0);
    for (one, other, ratio) in [(stereo, mono, 0.75), (right, left, 0.5), (both, left, 1.0)] {
        let is = one / other;
        assert!((is - ratio).abs() < 0.01, "{is}, not {ratio}");
    }
    let closed = |track, why: &str| Told::Closed(track, why.to_owned());
    let due = [
        Told::Open(Track::Game),
        closed(Track::Mic, "there is no microphone"),
        Told::Open(Track::Mic),
        closed(Track::Mic, "unplugged"),
        Told::Open(Track::Mic),
        Told::Open(Track::Game),
        closed(Track::Mic, "unplugged"),
        Told::Open(Track::Mic),
        closed(Track::Game, "the game ended"),
    ];
    assert_eq!(kept.told, due);
}

#[test]
fn without_a_microphone_there_is_not_one_packet_of_it() {
    let begin: [fn(&mut Rig<Kept>); 3] = [
        |_| {},
        |rig| rig.mic.close("there is no microphone"),
        // Nobody is at the other end, as for the game when a whole monitor is recorded.
        |rig| rig.mic.to = channel().0,
    ];
    for begin in begin {
        let mut rig = Rig::new(Kept::default());
        rig.game.open(-0.5, 2);
        begin(&mut rig);
        rig.run(3.5);
        let kept = rig.finish();
        kept.assert_there([&[0.0..3.5], &[0.0..3.5], &[]]);
        assert_eq!(kept.encoders, [1, 1, 0]);
    }
}

#[test]
fn a_game_that_plays_nothing_is_silent_and_not_missing() {
    let mut rig = Rig::new(Kept::default());
    // Open, but not one packet comes. Whoever stops a source then says no `Closed`.
    rig.game.to.send(Event::Open { channels: 2 }).unwrap();
    rig.run(3.0);
    rig.game.to = channel().0;
    rig.run(5.0);
    let kept = rig.finish();
    kept.assert_packets(MIX, &[0.0..3.0]);
    kept.assert_packets(GAME, &[0.0..3.0]);
    let mut samples = kept.blocks[GAME].iter().flat_map(|(_, block)| block);
    assert!(samples.all(|sample| *sample == 0.0));
    let why = "its recording was stopped".to_owned();
    assert_eq!(kept.told[1..], [Told::Closed(Track::Game, why)]);
}

#[test]
fn a_gap_or_a_burst_in_a_source_moves_nothing() {
    let mut rig = Rig::open(Kept::default());
    rig.run(2.5);
    // The microphone's channel had no room for 30 ms. Windows lost 30 ms of the game, and later
    // more. The aligner would take 30 ms for a clock that drifts.
    rig.mic.lose(0.03, false, 1_440);
    rig.game.lose(0.03, true, 0);
    rig.run(4.5);
    rig.game.lose(0.4, true, 0);
    rig.run(5.95);
    // For a while the game's packets come 150 ms late, and then all at once.
    rig.game.late = 0.15;
    rig.run(6.1);
    rig.game.late = 0.02;
    rig.run(7.5);
    assert_eq!(rig.mixing.counts().lost, 1_440);
    rig.finish().assert_there([&[0.0..7.5]; 3]);
}

#[test]
fn nothing_that_was_recorded_on_hold_is_in_any_track() {
    let mut rig = Rig::open(Kept::default());
    rig.run(1.2);
    // Two holds, and the thread gets no turn from before them until after them. The first begins in
    // a beep of the microphone, and the second ends in one of the game.
    for (at, on) in [(1.3, true), (1.6, false), (1.7, true), (2.05, false)] {
        rig.stall(at);
        rig.hold(on);
    }
    rig.stall(2.1);
    rig.run(4.5);
    let kept = rig.finish();
    for track in [MIX, GAME, MIC] {
        kept.assert_packets(track, &[0.0..1.3, 1.6..1.7, 2.05..4.5]);
        // But for the step of 10 ms in which a hold begins.
        for on_hold in [1.31..1.6, 1.71..2.05] {
            let sound = kept.track(track, 0, on_hold);
            assert!(sound.iter().all(|sample| *sample == 0.0));
        }
    }
    for (track, seconds) in [(MIC, 1.29..1.3), (GAME, 2.06..2.07)] {
        let mut sound = kept.track(track, 0, seconds).into_iter();
        assert!(sound.any(|sample| sample > 0.01), "track {track}");
    }
    kept.assert_mixed(0.0..4.5);
}

#[test]
fn a_thread_that_is_a_second_late_changes_nothing() {
    let [in_time, late] = [2.3, 3.25].map(|turn| {
        let mut rig = Rig::open(Kept::default());
        rig.run(2.3);
        rig.stall(turn);
        rig.run(5.5);
        rig.finish()
    });
    for (track, channel) in [(MIX, 0), (MIX, 1), (GAME, 0), (GAME, 1), (MIC, 0)] {
        let [in_time, late] = [&in_time, &late].map(|kept| kept.track(track, channel, 0.0..5.5));
        assert!(in_time == late, "track {track}, channel {channel}");
    }
    late.assert_there([&[0.0..5.5]; 3]);
}

/// The clock goes on while the PC sleeps, and nothing else does. The engine is put on hold just
/// before and released first thing after, but nobody promises the thread a turn in between.
#[test]
fn a_pc_that_slept_goes_on_where_the_clock_is() {
    for (slept, on_hold) in [(3.0 * 3_600.0, true), (7.0 * 86_400.0, false)] {
        let mut rig = Rig::open(Kept::default());
        rig.run(5.7);
        let before = rig.mixing.counts();
        if on_hold {
            rig.hold(true);
        }
        rig.now += slept;
        (rig.game.at, rig.mic.at) = (Some(rig.now), Some(rig.now));
        if on_hold {
            rig.hold(false);
        }
        let awake = Instant::now();
        rig.run(rig.now + 0.01);
        let took = awake.elapsed();
        assert!(took < Duration::from_secs(1), "{took:?}");
        // A second at most.
        let counts = rig.mixing.counts();
        let mixed = counts.mixed - before.mixed - counts.skipped;
        assert!(mixed <= SAMPLE_RATE, "{mixed} samples");
        rig.run(slept + 9.7);

        let kept = rig.finish();
        for track in [MIX, GAME, MIC] {
            // What wasn't 200 ms old when it fell asleep is lost.
            kept.assert_packets(track, &[0.0..5.5, slept + 5.7..slept + 9.7]);
        }
        for (own, tone) in SOURCES {
            for track in [own, MIX] {
                beeps(&kept.track(track, 0, 0.0..6.0), tone, &[0.0..5.5]);
                beeps(&kept.track(track, 0, slept..slept + 9.7), tone, &[5.7..9.7]);
            }
        }
        kept.assert_mixed(0.0..6.0);
        kept.assert_mixed(slept..slept + 9.7);
    }
}

#[test]
fn a_packet_that_cannot_be_used_costs_only_itself() {
    let mut rig = Rig::new(Kept::default());
    // Sound that comes before the source is open, and a source with six channels.
    rig.game.at = Some(0.0);
    rig.run(0.2);
    rig.game.at = None;
    rig.game.to.send(Event::Open { channels: 6 }).unwrap();
    rig.run(0.5);
    rig.game.open(0.5, 2);
    let changes: [fn(&mut Vec<f32>); 3] = [
        |data| data.truncate(959),
        |data| data.clear(),
        |data| data[99..102].copy_from_slice(&[f32::NAN, f32::INFINITY, -1e30]),
    ];
    for change in changes {
        rig.run(rig.now + 1.0);
        rig.now += 0.01;
        let mut packet = rig.game.packet(rig.now).unwrap();
        if let Event::Packet { data, .. } = &mut packet {
            change(data);
        }
        rig.game.to.send(packet).unwrap();
    }
    rig.run(5.5);
    assert_eq!(rig.mixing.counts().unusable, 2);
    let kept = rig.finish();
    kept.assert_there([&[0.5..5.5], &[0.5..5.5], &[]]);
    let mut samples = kept.blocks.iter().flatten().flat_map(|(_, block)| block);
    assert!(samples.all(|sample| sample.abs() <= 1.0));
    let why = "it has 6 channels".to_owned();
    let due = [Told::Closed(Track::Game, why), Told::Open(Track::Game)];
    assert_eq!(kept.told, due);
}

#[test]
fn a_track_that_cannot_be_encoded_is_missing_and_the_others_go_on() {
    let mut rig = Rig::open(Kept {
        broken: Some((GAME, 110..210)),
        ..Kept::default()
    });
    rig.run(8.0);
    assert_eq!(rig.mixing.counts().failures, 3);
    let kept = rig.finish();
    // Blocks 110, 157 and 204 fail, each a second after the one before. The two blocks that an
    // encoder holds back are lost with it.
    let [lost, back] = [108, 251].map(|block| (block * AAC_FRAME) as f64 / RATE);
    let there = [0.0..lost, back..8.0];
    kept.assert_packets(GAME, &there);
    beeps(&kept.track(GAME, 0, 0.0..8.0), Tone::Game, &there);
    for track in [MIX, MIC] {
        kept.assert_packets(track, &[0.0..8.0]);
    }
    beeps(&kept.track(MIX, 0, 0.0..8.0), Tone::Game, &[0.0..8.0]);
    assert_eq!(kept.encoders, [1, 4, 1]);
    // Told once, not every second.
    assert_eq!(kept.told[2..], [Told::Failed(Track::Game, "no".to_owned())]);
}

#[test]
fn a_sound_is_whole_up_to_the_end_and_up_to_a_break() {
    // At any place in a block, in the middle of a beep.
    for n in 0..12 {
        let at = 1.26 + 0.002 * f64::from(n);
        let rig = || {
            let mut rig = Rig::open(Kept::default());
            // One of the microphone's packets ends just before it, and comes at once.
            (rig.mic.at, rig.mic.late) = (Some(at - 1.7601), 0.0);
            rig
        };
        let mut ends = rig();
        ends.run(at);
        let kept = ends.finish();
        kept.assert_mixed(0.0..3.0);
        for track in [MIX, MIC] {
            let sound = kept.track(track, 0, 0.0..3.0);
            let last = sound.iter().rposition(|s| s.abs() > 1e-3).unwrap();
            let last = last as f64 / RATE;
            // The aligner fades the last 2 ms out.
            assert!((at - 0.003..at).contains(&last), "{last} of {at}");
        }
        // It has mixed what is 200 ms old. Then it gets no turn for so long that it leaves out a
        // step or two, although it has their sound.
        let mut breaks = rig();
        breaks.run(at + 0.2);
        breaks.stall(at + 1.2);
        breaks.run(at + 2.0);
        assert!((480..=960).contains(&breaks.mixing.counts().skipped));
        breaks.finish().assert_mixed(0.0..3.0);
    }
}

#[test]
fn a_recording_that_ends_before_it_starts_is_empty() {
    let mut rig = Rig::new(Kept::default());
    rig.game.open(-1.0, 2);
    for now in [-1.0, -0.5, 0.0] {
        rig.now = now;
        rig.mixing.step(hns(now));
    }
    assert!(rig.finish().packets.iter().all(Vec::is_empty));
}
