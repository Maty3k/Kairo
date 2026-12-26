// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound without its thread, its clock and FFmpeg, so that it is tested on every system.
//!
//! A [`Feed`] puts one source in its place on the timeline, `kairo_core`'s mixer makes the mix, and
//! a [`Lane`] cuts a track into blocks for its encoder.

use std::mem;
use std::ops::Range;
use std::sync::mpsc::{Receiver, TryRecvError};

use kairo_audio::Event;
use kairo_core::aligner::{AudioPacket, SourceAligner};
use kairo_core::limiter::LOOKAHEAD_FRAMES;
use kairo_core::mix::{BLOCK_FRAMES, Layout, MIX_DELAY_FRAMES, Mixer, StemConfig, blocks_due};
use kairo_core::ring::AAC_FRAME;
use kairo_core::timeline::{SAMPLE_RATE, sample_at};

use super::{Counts, TRACKS, Told};

/// The mixer's step: 10 ms.
const STEP: i64 = BLOCK_FRAMES as i64;
/// How much earlier than its sources the mix starts, which the limiter holds back.
const LOOKAHEAD: i64 = LOOKAHEAD_FRAMES as i64;
/// What an encoder holds back: a block's packet comes out with the second block after it.
const HELD_BACK: i64 = 2 * AAC_FRAME;
/// How long a track waits for a new encoder after one failed: a second.
const RETRY: i64 = SAMPLE_RATE;
/// The most events taken from a source at once, so that none can hold up the other: ten seconds'.
const MOST_EVENTS: usize = 1_000;
/// Long before sample 0, and far enough from the smallest number to count back from it.
const NEVER: i64 = i64::MIN / 2;
/// The end of what hasn't ended.
const GOES_ON: i64 = i64::MAX;

/// Where the tracks' blocks go: FFmpeg's encoders with the store behind them, or a test's own.
pub trait Outlet {
    /// The encoder of one track.
    type Encoder;

    /// A new encoder for a track. It is dropped when the track's sound is missing, or it failed.
    fn open(&mut self, track: usize) -> Result<Self::Encoder, String>;

    /// Encodes 1,024 frames that start at sample `pts`.
    fn encode(
        &mut self,
        track: usize,
        encoder: &mut Self::Encoder,
        block: &[f32],
        pts: i64,
    ) -> Result<(), String>;

    /// Passes on what happened.
    fn tell(&mut self, told: Told);
}

/// Both sources, the mixer and the three tracks.
pub struct Mixing<O: Outlet> {
    /// Sample 0, in QPC time.
    start_hns: i64,
    /// The game and the microphone.
    feeds: [Feed; 2],
    mixer: Mixer,
    /// The mix of one step.
    mixed: Vec<f32>,
    /// One for each of the `TRACKS`.
    lanes: [Lane<O::Encoder>; 3],
    outlet: O,
    /// The sample at which the next step starts.
    next: i64,
    /// Whether a source was there in the last step, whose end is still in the limiter.
    there: bool,
    /// Every hold that the next step isn't past: from which sample to which. The one that goes on
    /// has no end (`GOES_ON`).
    holds: Vec<Range<i64>>,
    skipped: i64,
}

impl<O: Outlet> Mixing<O> {
    pub fn new(
        start_hns: i64,
        game: Receiver<Event>,
        mic: Receiver<Event>,
        outlet: O,
    ) -> Result<Mixing<O>, String> {
        let stem = |layout| StemConfig {
            layout,
            gain_db: 0.0,
            in_mix: true,
        };
        let mixer = Mixer::new(&[stem(Layout::Stereo), stem(Layout::Mono)]);
        Ok(Mixing {
            start_hns,
            feeds: [Feed::new(1, game)?, Feed::new(2, mic)?],
            mixer: mixer.map_err(|e| format!("couldn't set up the mixer: {e}"))?,
            mixed: vec![0.0; BLOCK_FRAMES * TRACKS[0].channels],
            lanes: [Lane::new(0), Lane::new(1), Lane::new(2)],
            outlet,
            next: 0,
            there: false,
            holds: Vec::new(),
            skipped: 0,
        })
    }

    /// Takes what the sources have sent, and passes on everything that is 200 ms old.
    pub fn step(&mut self, now_hns: i64) {
        let now = sample_at(now_hns, self.start_hns);
        self.receive(now);
        self.run(now, MIX_DELAY_FRAMES);
        self.holds.retain(|hold| hold.end > self.next);
    }

    /// Goes on hold at QPC time `at_hns`, or comes back from it. If the PC sleeps, the next step
    /// comes hours later, so the steps go by these times and not by whether it is on hold just now.
    pub fn hold(&mut self, at_hns: i64, on: bool) {
        let at = sample_at(at_hns, self.start_hns);
        match (self.holds.last_mut(), on) {
            (Some(hold), false) => hold.end = hold.end.min(at),
            (Some(hold), true) if hold.end == GOES_ON => {}
            (_, true) => self.holds.push(at..GOES_ON),
            (None, false) => {}
        }
    }

    /// The end: passes on what was recorded until now, without the 200 ms.
    pub fn finish(&mut self, now_hns: i64) {
        self.step(now_hns);
        self.hold(now_hns, true);
        let now = sample_at(now_hns, self.start_hns);
        // As much silence as it takes for the last sound to come out of the limiter, for its block
        // to be full, wherever in it the sound ends, and for the encoder to give that.
        self.run(now + LOOKAHEAD + 2 * AAC_FRAME + HELD_BACK, 0);
    }

    #[cfg(test)]
    pub fn into_outlet(self) -> O {
        self.outlet
    }

    pub fn counts(&self) -> Counts {
        let [game, mic] = &self.feeds;
        Counts {
            game: game.aligner.stats(),
            mic: mic.aligner.stats(),
            unusable: game.unusable + mic.unusable,
            lost: game.lost + mic.lost,
            mixed: self.next,
            skipped: self.skipped,
            blocks: self.lanes.each_ref().map(|lane| lane.blocks),
            failures: self.lanes.iter().map(|lane| lane.failures).sum(),
        }
    }

    /// Takes the sources' events at sample `now`.
    fn receive(&mut self, now: i64) {
        for feed in &mut self.feeds {
            for _ in 0..MOST_EVENTS {
                let told = match feed.events.try_recv() {
                    Ok(event) => feed.take(event, now, self.start_hns),
                    // Whoever stops a source says no `Closed` (`kairo-audio`).
                    Err(TryRecvError::Disconnected) if feed.channels.is_some() => {
                        feed.close("its recording was stopped".to_owned(), now)
                    }
                    Err(_) => break,
                };
                if let Some(told) = told {
                    self.outlet.tell(told);
                }
            }
        }
    }

    /// Runs every step that is `delay` samples old at sample `now`, or the last second of them.
    fn run(&mut self, now: i64, delay: i64) {
        let due = blocks_due(self.next, now, delay);
        if due.skip_frames > 0 {
            // As `blocks_due` says: a step without sound first, which brings the end of the mix out
            // of the limiter. The lanes see by the next step's place that something is left out.
            let next = self.next + due.skip_frames;
            self.mix(true);
            self.next = next;
            self.skipped += due.skip_frames;
            // The sources had no room for all they recorded, or the PC slept. So where one sent
            // nothing until now, it wasn't silent.
            for feed in &mut self.feeds {
                feed.open.start = feed.open.start.max(now);
            }
        }
        for _ in 0..due.blocks {
            self.mix(false);
        }
    }

    /// One step of all tracks. If it is `left_out` or on hold, the sources aren't there.
    fn mix(&mut self, left_out: bool) {
        let at = self.next;
        let left_out = left_out || self.holds.iter().any(|hold| hold.contains(&at));
        let there = self.feeds.each_mut().map(|feed| feed.read(at, left_out));
        let [game, mic] = &mut self.feeds;
        let stems: &mut [&mut [f32]] = &mut [&mut game.block, &mut mic.block];
        if self.mixer.process(stems, &mut self.mixed).is_err() {
            // It refuses only blocks of another size.
            self.mixed.fill(0.0);
        }

        let [mix, stems @ ..] = &mut self.lanes;
        for ((lane, feed), there) in stems.iter_mut().zip(&self.feeds).zip(there) {
            lane.push(at, &feed.block, there, &mut self.outlet);
        }
        // The mix starts in the step before, and is there where one of its sources was.
        let there = there[0] || there[1];
        let (before, now) = self.mixed.split_at(LOOKAHEAD_FRAMES * mix.channels);
        mix.push(at - LOOKAHEAD, before, self.there, &mut self.outlet);
        mix.push(at, now, there, &mut self.outlet);
        self.there = there;
        self.next = at + STEP;
    }
}

/// One source on its way to the mixer.
struct Feed {
    /// Its own track.
    track: usize,
    events: Receiver<Event>,
    aligner: SourceAligner,
    /// The channels of its packets; `None` while it is closed.
    channels: Option<usize>,
    /// From which sample to which it was open, last. While it still is, that has no end
    /// (`GOES_ON`).
    open: Range<i64>,
    /// Its next packet doesn't follow the last one, so its time alone says where it goes. The
    /// aligner sees that by itself only if they are more than 50 ms apart, and would take less
    /// for a clock that drifts.
    apart: bool,
    /// Its sound for one step, on its track's channels.
    block: Vec<f32>,
    unusable: u64,
    lost: u64,
}

impl Feed {
    fn new(track: usize, events: Receiver<Event>) -> Result<Feed, String> {
        let channels = TRACKS[track].channels;
        let aligner = SourceAligner::new(channels);
        Ok(Feed {
            track,
            events,
            aligner: aligner.map_err(|e| format!("couldn't set up the sound: {e}"))?,
            channels: None,
            open: 0..0,
            apart: false,
            block: vec![0.0; BLOCK_FRAMES * channels],
            unusable: 0,
            lost: 0,
        })
    }

    /// Takes an event at sample `now`. Returns what there is to tell.
    fn take(&mut self, event: Event, now: i64, start_hns: i64) -> Option<Told> {
        match event {
            Event::Open {
                channels: channels @ 1..=2,
            } => {
                self.channels = Some(channels);
                self.open = now..GOES_ON;
                self.apart = true;
                Some(Told::Open(TRACKS[self.track].track))
            }
            Event::Open { channels } => self.close(format!("it has {channels} channels"), now),
            Event::Closed { why } => self.close(why, now),
            Event::Packet {
                ts_hns,
                data,
                discontinuity,
                timestamp_error,
                lost_frames,
            } => {
                let channels = self.channels?;
                self.lost += u64::from(lost_frames);
                let apart = self.apart || discontinuity;
                let data = fitted(data, channels, TRACKS[self.track].channels);
                let taken = data.is_some_and(|data| {
                    let packet = AudioPacket {
                        ts: sample_at(ts_hns, start_hns),
                        data: &data,
                        discontinuity: apart,
                        timestamp_error,
                        lost_frames: if apart { 0 } else { lost_frames },
                    };
                    self.aligner.push(&packet).is_ok()
                });
                self.unusable += u64::from(!taken);
                self.apart = !taken;
                None
            }
        }
    }

    fn close(&mut self, why: String, now: i64) -> Option<Told> {
        self.channels = None;
        self.open.end = self.open.end.min(now);
        Some(Told::Closed(TRACKS[self.track].track, why))
    }

    /// Gets its sound for the step at sample `at`, or drops it if that is `left_out`. Says whether
    /// it is there: it sent some, or it was open and had nothing to send.
    fn read(&mut self, at: i64, left_out: bool) -> bool {
        let without = self.aligner.stats().underrun_frames + BLOCK_FRAMES as u64;
        if self.aligner.read_block(at, &mut self.block).is_err() || left_out {
            self.block.fill(0.0);
            return false;
        }
        let sent = self.aligner.stats().underrun_frames < without;
        sent || self.open.contains(&at)
    }
}

/// `data` on as many channels as its track has: one becomes two equal ones, two become their mean.
/// `None` if it isn't a whole number of frames, or none.
fn fitted(data: Vec<f32>, from: usize, to: usize) -> Option<Vec<f32>> {
    if data.is_empty() || !data.len().is_multiple_of(from) {
        return None;
    }
    match (from, to) {
        (1, 2) => Some(data.into_iter().flat_map(|s| [s, s]).collect()),
        (2, 1) => {
            let frames = data.as_chunks::<2>().0.iter();
            Some(frames.map(|[l, r]| 0.5 * l + 0.5 * r).collect())
        }
        _ => (from == to).then_some(data),
    }
}

/// One track on its way to its encoder, in blocks of 1,024 samples counted from sample 0.
///
/// It has an encoder only while its sound is there. So nothing is encoded for a source that is
/// missing, and nothing comes out late once it is back.
struct Lane<E> {
    track: usize,
    channels: usize,
    encoder: Option<E>,
    /// Where `block` starts.
    start: i64,
    /// The samples since then, less than a whole block.
    block: Vec<f32>,
    /// Whether a source was there in any of them.
    there: bool,
    /// The last block in which one was.
    last: i64,
    /// The last block with which an encoder failed.
    failed: i64,
    blocks: u64,
    failures: u64,
}

impl<E> Lane<E> {
    fn new(track: usize) -> Lane<E> {
        let channels = TRACKS[track].channels;
        Lane {
            track,
            channels,
            encoder: None,
            start: 0,
            block: Vec::with_capacity(AAC_FRAME as usize * channels),
            there: false,
            last: NEVER,
            failed: NEVER,
            blocks: 0,
            failures: 0,
        }
    }

    /// Where the next sample goes.
    fn end(&self) -> i64 {
        self.start + (self.block.len() / self.channels) as i64
    }

    /// Takes the samples from sample `at` on; `there` says whether one of the track's sources was.
    /// What was left out before them is missing. Samples before sample 0, where the mix starts, are
    /// dropped.
    fn push(
        &mut self,
        at: i64,
        samples: &[f32],
        there: bool,
        outlet: &mut impl Outlet<Encoder = E>,
    ) {
        self.miss(at, outlet);
        let early = (self.end() - at) as usize * self.channels;
        self.add(samples.get(early..).unwrap_or_default(), there, outlet);
    }

    /// Goes on to sample `at` in silence that isn't there. An encoder gets what it needs to end.
    /// Without one whole blocks are left out, so an hour takes no time.
    fn miss(&mut self, at: i64, outlet: &mut impl Outlet<Encoder = E>) {
        const SILENCE: &[f32] = &[0.0; 2 * AAC_FRAME as usize];
        while let left @ 1.. = at - self.end() {
            if self.encoder.is_none() && self.block.is_empty() && left >= AAC_FRAME {
                self.start += left - left % AAC_FRAME;
            } else {
                let room = self.start + AAC_FRAME - self.end();
                let samples = left.min(room) as usize * self.channels;
                self.add(&SILENCE[..samples], false, outlet);
            }
        }
    }

    fn add(&mut self, mut samples: &[f32], there: bool, outlet: &mut impl Outlet<Encoder = E>) {
        let whole = AAC_FRAME as usize * self.channels;
        while !samples.is_empty() {
            let room = whole - self.block.len();
            let (now, later) = samples.split_at(room.min(samples.len()));
            self.block.extend_from_slice(now);
            self.there |= there;
            samples = later;
            if self.block.len() == whole {
                self.finish(outlet);
            }
        }
    }

    /// The block is full: the track's encoder gets it, if there is one or has to be one.
    fn finish(&mut self, outlet: &mut impl Outlet<Encoder = E>) {
        let pts = self.start;
        if mem::take(&mut self.there) {
            self.last = pts;
            if self.encoder.is_none() && pts >= self.failed + RETRY {
                let opened = outlet.open(self.track);
                self.encoder = opened.map_err(|why| self.fail(why, outlet)).ok();
            }
        }
        if let Some(mut encoder) = self.encoder.take() {
            match outlet.encode(self.track, &mut encoder, &self.block, pts) {
                Ok(()) => {
                    self.blocks += 1;
                    // Two blocks after the last sound the encoder has given everything.
                    self.encoder = (pts < self.last + HELD_BACK).then_some(encoder);
                }
                Err(why) => self.fail(why, outlet),
            }
        }
        self.block.clear();
        self.start += AAC_FRAME;
    }

    /// An encoder failed. One that fails every time is told once, not every second.
    fn fail(&mut self, why: String, outlet: &mut impl Outlet) {
        if self.start > self.failed + 10 * RETRY {
            outlet.tell(Told::Failed(TRACKS[self.track].track, why));
        }
        self.failed = self.start;
        self.failures += 1;
    }
}
