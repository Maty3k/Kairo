// SPDX-License-Identifier: GPL-3.0-or-later
//! The replay ring (docs/PLAN.md §2.2, Ring; docs/research/15-implementation-cookbook.md §5.1
//! and §5.2): the encoded video and audio of the last few minutes, indexed by keyframe, evicted
//! a whole GOP at a time, with pins that keep a save's packets until it has copied them.
//!
//! Video pts is the pacer tick (time base 1/fps) and audio pts the 48 kHz sample index, both on
//! [`crate::timeline`]'s clock. Ticks keep counting across encoder epochs and pauses, so video
//! pts rises strictly through the whole ring.
//!
//! A key press must always give a clip, so the ring takes streams as they come:
//!
//! - **Segments.** A clip shows one unbroken stretch of picture, and the ring numbers these
//!   stretches. An encoder epoch starts a new one, and so does a hole of more than
//!   [`HOLE_SECONDS`], which is what a pause leaves (PC locked, screen off, paused from the
//!   tray). The engine announces nothing and may resume without a new epoch: packets before the
//!   next keyframe are then kept, but no clip starts there.
//! - **Sound.** A track may skip any number of packets: one got lost, the mic was unplugged, the
//!   PC was locked. [`Ring::snapshot`] puts the track's silent packet in every empty place. Each
//!   track stays on one 1,024-sample grid, so a place is always exactly one packet long.
//! - **Memory.** Old footage goes as new pictures come. While none comes, each track keeps just
//!   the newest [`STALL_SECONDS`] of the sound that has no picture yet.
//!
//! The ring is generic over the payload: the tests store a packet's name. [`Ring::snapshot`]
//! clones each payload of a clip while the caller holds the ring's lock, so the payload's
//! `Clone` must only add a reference: the engine stores `Arc<ffmpeg_next::Packet>`, never
//! `ffmpeg_next::Packet`, whose `clone` copies the data (research 09 §1.3).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::timeline::{FrameRate, SAMPLE_RATE};

/// AAC frame length in samples: every audio packet is this long and starts on its track's grid of
/// such frames (research 10 §5.8).
pub const AAC_FRAME: i64 = 1_024;
/// The longest clip a hotkey binding may ask for in version 1: 5 minutes.
pub const MAX_CLIP_SECONDS: u32 = 300;
/// The longest a ring may keep: 10 minutes, so [`MAX_CLIP_SECONDS`] and its post-roll fit.
pub const MAX_KEEP_SECONDS: i64 = 600;
/// A stream that has delivered nothing for this long is not waited for. It is longer than the
/// encoder watchdog's 2 s (docs/PLAN.md §2.2, Governor), so a stalled encoder has usually been
/// replaced by then.
pub const STALL_SECONDS: i64 = 3;
/// A longer hole than this in the picture starts a new segment.
pub const HOLE_SECONDS: i64 = 2;
/// The largest video pts the ring accepts, so that ticks × samples per tick can't overflow.
pub const MAX_VIDEO_PTS: i64 = 1 << 48;
/// The largest audio pts the ring accepts, so that pts plus duration can't overflow.
pub const MAX_AUDIO_PTS: i64 = 1 << 59;
/// The most audio tracks a ring takes. PLAN §2.3 has five tracks, T1 to T5.
pub const MAX_AUDIO_TRACKS: usize = 8;

// A clip may span a hole of HOLE_SECONDS, so the ring must still hold the sound under it when the
// picture comes back.
const _: () = assert!(STALL_SECONDS > HOLE_SECONDS);

/// One encoded packet, as the encoder produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkt<P> {
    /// Presentation time: a tick for video, a sample index for audio.
    pub pts: i64,
    /// Decode time, equal to `pts` (no B-frames: research 09's summary).
    pub dts: i64,
    /// Duration in the same unit: 1 tick for video, 1,024 samples for AAC.
    pub dur: i64,
    /// A keyframe (an IDR for video; every AAC packet is one).
    pub key: bool,
    /// Memory the packet holds, as the engine counts it (size plus padding, research 09 §5.1).
    pub bytes: usize,
    /// The packet itself. A snapshot clones it under the ring's lock, so cloning must only add
    /// a reference.
    pub payload: P,
}

/// A video packet, the encoder epoch that made it and the segment it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VideoPkt<P> {
    pub(crate) epoch: u32,
    pub(crate) segment: u64,
    pub(crate) pkt: Pkt<P>,
}

/// An audio track.
#[derive(Debug, Clone)]
pub(crate) struct Track<P> {
    /// The payload of its silent packet.
    pub(crate) silent: P,
    /// The pts of its last packet, `None` before the first. It outlives the packet itself, so the
    /// track can neither go back nor leave its grid once its packets have been dropped.
    pub(crate) last: Option<i64>,
    /// Its retained packets, oldest first.
    pub(crate) packets: VecDeque<Pkt<P>>,
}

/// The ring.
#[derive(Debug, Clone)]
pub struct Ring<P> {
    rate: FrameRate,
    keep_ticks: i64,
    cap_bytes: usize,
    video: VecDeque<VideoPkt<P>>,
    /// Pts and segment of every retained video keyframe, oldest first.
    keys: VecDeque<(i64, u64)>,
    audio: Vec<Track<P>>,
    bytes: usize,
    /// Save id → the oldest video pts that save still needs.
    pins: BTreeMap<u64, i64>,
}

/// Why the ring refused a setting or a packet. A refused packet leaves the ring unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingError {
    /// `keep_ticks` must be 1 tick to 10 minutes of ticks.
    BadKeep(i64),
    /// More than [`MAX_AUDIO_TRACKS`] audio tracks.
    TooManyTracks(usize),
    /// No such audio track.
    UnknownTrack(usize),
    /// A packet's pts is not above the previous packet's on the same stream.
    NotIncreasing {
        /// The previous packet's pts.
        last: i64,
        /// The refused packet's pts.
        got: i64,
    },
    /// pts and dts differ (for video, the encoder made B-frames).
    PtsNotDts {
        /// The packet's pts.
        pts: i64,
        /// The packet's dts.
        dts: i64,
    },
    /// The encoder epoch went back.
    EpochWentBack {
        /// The previous video packet's epoch.
        last: u32,
        /// The refused packet's epoch.
        got: u32,
    },
    /// An epoch's first video packet is not a keyframe; every encoder session opens with an IDR.
    EpochWithoutKeyframe(u32),
    /// An audio packet's duration is not [`AAC_FRAME`].
    BadDuration(i64),
    /// An audio packet is off its track's grid: it doesn't start a whole number of
    /// [`AAC_FRAME`]s after the previous one. That includes one that overlaps it.
    OffGrid {
        /// The previous packet's pts.
        last: i64,
        /// The refused packet's pts.
        got: i64,
    },
    /// A pts beyond ±2⁴⁸ ticks for video or ±2⁵⁹ samples for audio.
    OutOfRange {
        /// The refused packet's pts.
        pts: i64,
        /// The limit for its stream.
        max: i64,
    },
}

impl fmt::Display for RingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadKeep(ticks) => {
                write!(
                    f,
                    "keep must be 1 tick to {MAX_KEEP_SECONDS} s of ticks, not {ticks}"
                )
            }
            Self::TooManyTracks(tracks) => write!(
                f,
                "a ring takes at most {MAX_AUDIO_TRACKS} audio tracks, not {tracks}"
            ),
            Self::UnknownTrack(track) => write!(f, "there is no audio track {track}"),
            Self::NotIncreasing { last, got } => {
                write!(f, "pts {got} is not above the previous packet's {last}")
            }
            Self::PtsNotDts { pts, dts } => write!(f, "pts {pts} and dts {dts} differ"),
            Self::EpochWentBack { last, got } => write!(f, "epoch {got} follows epoch {last}"),
            Self::EpochWithoutKeyframe(epoch) => {
                write!(f, "epoch {epoch} must start with a keyframe")
            }
            Self::BadDuration(dur) => {
                write!(
                    f,
                    "an audio packet must last {AAC_FRAME} samples, not {dur}"
                )
            }
            Self::OffGrid { last, got } => write!(
                f,
                "an audio packet must start a multiple of {AAC_FRAME} samples after {last}, not at {got}"
            ),
            Self::OutOfRange { pts, max } => write!(f, "pts {pts} is outside ±{max}"),
        }
    }
}

impl std::error::Error for RingError {}

/// Ticks to keep: the longest binding plus the post-roll plus one 1-second GOP (cookbook §5.1).
pub fn keep_ticks(longest_binding_s: u32, post_roll_s: u32, rate: FrameRate) -> i64 {
    (i64::from(longest_binding_s) + i64::from(post_roll_s) + 1).saturating_mul(rate.hz())
}

impl<P> Ring<P> {
    /// A ring that keeps at least `keep_ticks` ticks in whole GOPs, and drops the oldest GOPs
    /// while it holds more than `cap_bytes`, but never below two GOPs or past a pin (cookbook
    /// §5.1). It does so when a picture arrives or a pin goes. It has one audio track per payload
    /// in `silent` (none for a video-only ring): the payload of one packet of digital silence,
    /// encoded with that track's settings, for the places where a clip finds no sound.
    ///
    /// It reserves room for `keep_ticks` plus two 1-second GOPs of video, the same plus
    /// [`STALL_SECONDS`] of audio, and 8 more keyframes for encoder restarts. So pushing doesn't
    /// allocate while video arrives every tick in 1-second GOPs and nothing is pinned, nor while
    /// it stops. A pin or many restarts can grow the deques, which then keep their size.
    pub fn new(
        rate: FrameRate,
        silent: Vec<P>,
        keep_ticks: i64,
        cap_bytes: usize,
    ) -> Result<Self, RingError> {
        if !(1..=MAX_KEEP_SECONDS * rate.hz()).contains(&keep_ticks) {
            return Err(RingError::BadKeep(keep_ticks));
        }
        if silent.len() > MAX_AUDIO_TRACKS {
            return Err(RingError::TooManyTracks(silent.len()));
        }
        // keep_ticks is at most 10 minutes at 120 fps and the tracks at most 8, so these fit.
        let ticks = usize::try_from(keep_ticks + 2 * rate.hz()).unwrap_or(0);
        let gops = ticks / usize::try_from(rate.hz()).unwrap_or(1) + 2 + 8;
        let audio_ticks = ticks + usize::try_from(STALL_SECONDS * rate.hz()).unwrap_or(0);
        let audio_packets =
            audio_ticks * usize::try_from(rate.samples_per_tick()).unwrap_or(0) / 1_024 + 4;
        Ok(Self {
            rate,
            keep_ticks,
            cap_bytes,
            video: VecDeque::with_capacity(ticks + 1),
            keys: VecDeque::with_capacity(gops),
            audio: silent
                .into_iter()
                .map(|silent| Track {
                    silent,
                    last: None,
                    packets: VecDeque::with_capacity(audio_packets),
                })
                .collect(),
            bytes: 0,
            pins: BTreeMap::new(),
        })
    }

    /// Adds a video packet from encoder epoch `epoch`, then evicts what has aged out. A new epoch
    /// starts a new segment, and so does a hole of more than [`HOLE_SECONDS`].
    pub fn push_video(&mut self, epoch: u32, pkt: Pkt<P>) -> Result<(), RingError> {
        if !(-MAX_VIDEO_PTS..=MAX_VIDEO_PTS).contains(&pkt.pts) {
            return Err(RingError::OutOfRange {
                pts: pkt.pts,
                max: MAX_VIDEO_PTS,
            });
        }
        if pkt.pts != pkt.dts {
            return Err(RingError::PtsNotDts {
                pts: pkt.pts,
                dts: pkt.dts,
            });
        }
        let (segment, new_epoch) = match self.video.back() {
            Some(last) if pkt.pts <= last.pkt.pts => {
                return Err(RingError::NotIncreasing {
                    last: last.pkt.pts,
                    got: pkt.pts,
                });
            }
            Some(last) if epoch < last.epoch => {
                return Err(RingError::EpochWentBack {
                    last: last.epoch,
                    got: epoch,
                });
            }
            Some(last) => {
                let new_epoch = epoch > last.epoch;
                let hole = pkt.pts - last.pkt.pts > HOLE_SECONDS * self.rate.hz();
                // At most one more per packet, so 64 bits can't overflow.
                (last.segment + u64::from(new_epoch || hole), new_epoch)
            }
            None => (0, true),
        };
        if new_epoch && !pkt.key {
            return Err(RingError::EpochWithoutKeyframe(epoch));
        }
        if pkt.key {
            self.keys.push_back((pkt.pts, segment));
        }
        self.bytes = self.bytes.saturating_add(pkt.bytes);
        self.video.push_back(VideoPkt {
            epoch,
            segment,
            pkt,
        });
        self.evict();
        Ok(())
    }

    /// Adds a packet to audio track `track`, at any whole number of [`AAC_FRAME`]s after its last
    /// one: a clip gets silence for the gap. The track's first packet sets its grid for good, so
    /// an audio encoder that restarts must go on with the same grid.
    ///
    /// Sound under a retained picture goes only when that picture does. Of the sound that starts
    /// once the newest picture has ended, the track keeps the newest [`STALL_SECONDS`], so a
    /// night with the screen off can't fill the memory.
    pub fn push_audio(&mut self, track: usize, pkt: Pkt<P>) -> Result<(), RingError> {
        let Some(track) = self.audio.get_mut(track) else {
            return Err(RingError::UnknownTrack(track));
        };
        if !(-MAX_AUDIO_PTS..=MAX_AUDIO_PTS).contains(&pkt.pts) {
            return Err(RingError::OutOfRange {
                pts: pkt.pts,
                max: MAX_AUDIO_PTS,
            });
        }
        if pkt.pts != pkt.dts {
            return Err(RingError::PtsNotDts {
                pts: pkt.pts,
                dts: pkt.dts,
            });
        }
        if pkt.dur != AAC_FRAME {
            return Err(RingError::BadDuration(pkt.dur));
        }
        if let Some(last) = track.last {
            if pkt.pts <= last {
                return Err(RingError::NotIncreasing { last, got: pkt.pts });
            }
            if (pkt.pts - last) % AAC_FRAME != 0 {
                return Err(RingError::OffGrid { last, got: pkt.pts });
            }
        }
        let picture_end = self.video.back().map_or(i64::MIN, |newest| {
            (newest.pkt.pts + 1) * self.rate.samples_per_tick()
        });
        let too_old = pkt.pts - STALL_SECONDS * SAMPLE_RATE;
        track.last = Some(pkt.pts);
        self.bytes = self.bytes.saturating_add(pkt.bytes);
        track.packets.push_back(pkt);
        // Never true while pictures come, so normal running doesn't search the track.
        if picture_end <= too_old {
            let from = track.packets.partition_point(|p| p.pts < picture_end);
            let to = track.packets.partition_point(|p| p.pts <= too_old);
            for dropped in track.packets.drain(from..to) {
                self.bytes = self.bytes.saturating_sub(dropped.bytes);
            }
        }
        Ok(())
    }

    /// Keeps every GOP from video pts `from_pts` on until [`Ring::unpin`]`(save)`, past the byte
    /// cap if need be. A save pins its plan's `start_pts` in the same lock as
    /// [`Ring::plan_cut`] (cookbook §5.3, step 2), and unpins on every way out, timeout included.
    pub fn pin(&mut self, save: u64, from_pts: i64) {
        self.pins.insert(save, from_pts);
    }

    /// Releases a save's pin, then evicts what has aged out meanwhile.
    pub fn unpin(&mut self, save: u64) {
        self.pins.remove(&save);
        self.evict();
    }

    /// Bytes held by every retained packet.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// How long a clip pressed now could be, in ticks: from the newest segment's first retained
    /// keyframe to the newest picture, or 0 if it has none yet. The UI shows the shorter of this
    /// and the binding's length (docs/PLAN.md §2.2).
    pub fn retained_ticks(&self) -> i64 {
        self.video.back().map_or(0, |newest| {
            self.first_key(newest.segment)
                .map_or(0, |first| newest.pkt.pts - first + 1)
        })
    }

    /// Retained video packets.
    pub fn len(&self) -> usize {
        self.video.len()
    }

    /// True if no video packet is retained.
    pub fn is_empty(&self) -> bool {
        self.video.is_empty()
    }

    /// The output frame rate, which sets the samples per tick.
    pub fn rate(&self) -> FrameRate {
        self.rate
    }

    pub(crate) fn video(&self) -> &VecDeque<VideoPkt<P>> {
        &self.video
    }

    pub(crate) fn keys(&self) -> &VecDeque<(i64, u64)> {
        &self.keys
    }

    /// The pts of a segment's first retained keyframe.
    pub(crate) fn first_key(&self, segment: u64) -> Option<i64> {
        let mut keys = self.keys.iter();
        keys.find(|&&(_, of)| of == segment).map(|&(pts, _)| pts)
    }

    pub(crate) fn audio(&self) -> &[Track<P>] {
        &self.audio
    }

    /// Drops whole GOPs from the front while the second GOP alone covers `keep_ticks` or the
    /// ring is over its byte cap, always keeping at least 2 GOPs and every pinned GOP. Audio
    /// keeps two AAC packets of pre-roll before the new first keyframe.
    fn evict(&mut self) {
        let spt = self.rate.samples_per_tick();
        while self.keys.len() >= 3 {
            let (Some(&(second, _)), Some(newest)) =
                (self.keys.get(1), self.video.back().map(|v| v.pkt.pts))
            else {
                break;
            };
            if newest - second < self.keep_ticks && self.bytes <= self.cap_bytes {
                break;
            }
            if self.pins.values().any(|&pin| pin < second) {
                break;
            }
            let gop = self.video.partition_point(|v| v.pkt.pts < second);
            for v in self.video.drain(..gop) {
                self.bytes = self.bytes.saturating_sub(v.pkt.bytes);
            }
            self.keys.pop_front();
            let keep_from = second * spt - 2 * AAC_FRAME;
            for track in &mut self.audio {
                while let Some(front) = track
                    .packets
                    .pop_front_if(|p| p.pts + AAC_FRAME <= keep_from)
                {
                    self.bytes = self.bytes.saturating_sub(front.bytes);
                }
            }
        }
    }
}

/// Test packets and fills shared with `cut`'s tests.
#[cfg(test)]
pub(crate) mod fill {
    use super::*;

    /// A packet's name, so that no two can be mixed up: its stream (0 for video, `i + 1` for
    /// audio track `i`) and its pts.
    pub(crate) type Id = (usize, i64);
    /// The pts in the name of a track's silent packet.
    pub(crate) const SILENT: i64 = i64::MIN;

    /// An empty ring.
    pub(crate) fn ring(rate: FrameRate, tracks: usize, keep: i64, cap_bytes: usize) -> Ring<Id> {
        let silent = (1..=tracks).map(|stream| (stream, SILENT)).collect();
        Ring::new(rate, silent, keep, cap_bytes).unwrap()
    }

    /// A video packet of 50,000 bytes, a keyframe every 60 ticks.
    pub(crate) fn video(tick: i64) -> Pkt<Id> {
        Pkt {
            pts: tick,
            dts: tick,
            dur: 1,
            key: tick % 60 == 0,
            bytes: 50_000,
            payload: (0, tick),
        }
    }

    /// An AAC packet of 400 bytes for audio track `track`.
    pub(crate) fn audio(track: usize, pts: i64) -> Pkt<Id> {
        Pkt {
            pts,
            dts: pts,
            dur: AAC_FRAME,
            key: true,
            bytes: 400,
            payload: (track + 1, pts),
        }
    }

    /// Pushes video ticks `from..from + ticks` of `epoch`. After each tick `t`, every track gets
    /// the AAC packets complete by sample `t × 800`, on the 1,024 grid from `audio_from`, as a
    /// real encoder only emits a packet once it has its samples. (corecheck's fill pushed a
    /// packet as soon as it started.)
    pub(crate) fn fill(ring: &mut Ring<Id>, epoch: u32, from: i64, ticks: i64, audio_from: i64) {
        let spt = ring.rate().samples_per_tick();
        for tick in from..from + ticks {
            ring.push_video(epoch, video(tick)).unwrap();
            for track in 0..ring.audio().len() {
                let last = ring.audio()[track].last;
                let mut next = last.map_or(audio_from, |last| last + AAC_FRAME);
                while next + AAC_FRAME <= tick * spt {
                    ring.push_audio(track, audio(track, next)).unwrap();
                    next += AAC_FRAME;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fill::{Id, audio, fill, ring, video};
    use super::*;

    // Expected values come from an independent Python model of the ring.

    fn retained_bytes(ring: &Ring<Id>) -> usize {
        let audio = ring.audio.iter().flat_map(|track| &track.packets);
        ring.video.iter().map(|v| v.pkt.bytes).sum::<usize>()
            + audio.map(|p| p.bytes).sum::<usize>()
    }

    /// The packets a track holds, by their number on the grid from sample 0.
    fn held(ring: &Ring<Id>, track: usize) -> Vec<i64> {
        let packets = ring.audio[track].packets.iter();
        packets.map(|p| p.pts / AAC_FRAME).collect()
    }

    #[test]
    fn evicts_whole_gops_once_the_second_covers_keep() {
        // corecheck's case: 2 minutes at 60 fps into a 31-second ring.
        let mut ring = ring(FrameRate::Fps60, 2, 1_860, usize::MAX);
        fill(&mut ring, 0, 0, 7_200, 0);
        assert!(ring.video.front().unwrap().pkt.key);
        assert_eq!(ring.video.front().unwrap().pkt.pts, 5_280);
        assert_eq!((ring.len(), ring.retained_ticks()), (1_920, 1_920));
        // Audio keeps two packets of pre-roll before the first keyframe's sample time.
        for track in &ring.audio {
            assert_eq!(track.packets.front().unwrap().pts, 4_221_952);
            assert_eq!(track.packets.len(), 1_501);
        }
        assert_eq!(ring.bytes(), 97_200_800);
        assert_eq!(ring.bytes(), retained_bytes(&ring));
    }

    #[test]
    fn running_without_pins_never_reallocates() {
        let mut ring = ring(FrameRate::Fps60, 2, 1_860, usize::MAX);
        let capacities = |ring: &Ring<Id>| {
            let audio = ring.audio.iter().map(|track| track.packets.capacity());
            let audio: Vec<usize> = audio.collect();
            (ring.video.capacity(), ring.keys.capacity(), audio)
        };
        let reserved = capacities(&ring);
        fill(&mut ring, 0, 0, 7_200, 0);
        assert_eq!(capacities(&ring), reserved);
        // The picture stops for a minute, with audio still coming, then a new encoder epoch.
        for _ in 0..2_812 {
            for track in 0..2 {
                let next = ring.audio[track].last.unwrap() + AAC_FRAME;
                ring.push_audio(track, audio(track, next)).unwrap();
            }
        }
        fill(&mut ring, 1, 10_800, 3_000, 0);
        // Then the encoder restarts 8 times in a row, each time with a keyframe.
        for restart in 0..8 {
            let tick = 13_800 + i64::from(restart);
            let first = Pkt {
                key: true,
                ..video(tick)
            };
            ring.push_video(2 + restart, first).unwrap();
        }
        assert_eq!(capacities(&ring), reserved);
    }

    #[test]
    fn the_byte_cap_keeps_two_gops_and_pins() {
        // corecheck used keep = i64::MAX here; the ring now refuses that, and only the cap
        // matters in this test.
        let mut ring = ring(FrameRate::Fps60, 1, 7_260, 10_000_000);
        ring.pin(1, 0);
        fill(&mut ring, 0, 0, 1_200, 0);
        assert_eq!(ring.video.front().unwrap().pkt.pts, 0);
        assert_eq!(ring.bytes(), 60_374_400);
        ring.unpin(1);
        assert_eq!(ring.keys.len(), 3);
        assert_eq!(ring.video.front().unwrap().pkt.pts, 1_020);
        assert_eq!(ring.bytes(), 9_056_800);
        assert_eq!(ring.bytes(), retained_bytes(&ring));
    }

    #[test]
    fn the_byte_cap_never_goes_below_two_gops() {
        let mut ring = ring(FrameRate::Fps60, 1, 7_260, 0);
        fill(&mut ring, 0, 0, 1_200, 0);
        assert_eq!(ring.keys, [(1_080, 0), (1_140, 0)]);
        assert_eq!((ring.len(), ring.bytes()), (120, 6_038_000));
    }

    #[test]
    fn a_pin_after_the_second_keyframe_does_not_block() {
        let mut ring = ring(FrameRate::Fps60, 0, 120, usize::MAX);
        ring.pin(7, 60);
        fill(&mut ring, 0, 0, 241, 0);
        // At tick 240 the GOP at 60 has aged out, but the pin holds it. The GOP at 0 went at
        // tick 180: a pin at 60 is not older than that GOP's successor.
        assert_eq!(ring.video.front().unwrap().pkt.pts, 60);
        ring.unpin(7);
        assert_eq!(ring.video.front().unwrap().pkt.pts, 120);
    }

    #[test]
    fn a_new_epoch_or_a_long_hole_starts_a_segment() {
        let mut ring = ring(FrameRate::Fps60, 0, 36_000, usize::MAX);
        let cases = [
            (0, 0, 0),
            // A hole of 2 s exactly is still the same stretch, and one tick more is not, even
            // though the encoder went on without a keyframe.
            (0, 120, 0),
            (0, 241, 1),
            (0, 300, 1),
            // A new epoch, without and with a hole.
            (1, 360, 2),
            (2, 720, 3),
        ];
        for (epoch, tick, segment) in cases {
            ring.push_video(epoch, video(tick)).unwrap();
            assert_eq!(ring.video.back().unwrap().segment, segment, "tick {tick}");
        }
        assert_eq!(ring.keys, [(0, 0), (120, 0), (300, 1), (360, 2), (720, 3)]);
    }

    #[test]
    fn retained_ticks_is_what_one_clip_could_hold() {
        let mut ring = ring(FrameRate::Fps60, 0, 36_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        assert_eq!(ring.retained_ticks(), 600);
        // After a pause the encoder goes on in the middle of a GOP: nothing can be cut from the
        // new segment until its first keyframe, at 1,260.
        fill(&mut ring, 0, 1_230, 30, 0);
        assert_eq!(ring.retained_ticks(), 0);
        fill(&mut ring, 0, 1_260, 90, 0);
        assert_eq!((ring.len(), ring.retained_ticks()), (720, 90));
        fill(&mut ring, 1, 1_380, 1, 0);
        assert_eq!(ring.retained_ticks(), 1);
    }

    #[test]
    fn sound_may_skip_packets_but_stays_on_its_grid() {
        let mut ring = ring(FrameRate::Fps60, 2, 120, usize::MAX);
        // The first packet sets the grid; then 2 packets are lost, then almost 6 hours of them.
        for packet in [0, 3, 1_000_000] {
            let pts = 300 + packet * AAC_FRAME;
            ring.push_audio(0, audio(0, pts)).unwrap();
        }
        let last = 1_024_000_300;
        for got in [last + 1, last + 1_023, last + 1_025] {
            let refused = ring.push_audio(0, audio(0, got));
            assert_eq!(refused, Err(RingError::OffGrid { last, got }));
        }
        // Each track has a grid of its own, and keeps it once its packets have been evicted.
        ring.push_audio(1, audio(1, -5)).unwrap();
        for tick in 0..600 {
            ring.push_video(0, video(tick)).unwrap();
        }
        assert!(ring.audio[1].packets.is_empty());
        let refused = ring.push_audio(1, audio(1, -5));
        assert_eq!(refused, Err(RingError::NotIncreasing { last: -5, got: -5 }));
        let refused = ring.push_audio(1, audio(1, 480_000));
        assert_eq!(
            refused,
            Err(RingError::OffGrid {
                last: -5,
                got: 480_000
            })
        );
        ring.push_audio(1, audio(1, 469 * AAC_FRAME - 5)).unwrap();
    }

    #[test]
    fn sound_without_a_picture_keeps_its_newest_3_seconds() {
        let push = |ring: &mut Ring<Id>, packets: std::ops::Range<i64>| {
            for packet in packets {
                ring.push_audio(0, audio(0, packet * AAC_FRAME)).unwrap();
            }
        };
        // 3 s are 140.6 packets, so 141 stay. Before the first picture that is all there is.
        let mut early = ring(FrameRate::Fps60, 2, 600, usize::MAX);
        push(&mut early, 0..1_000);
        assert_eq!(held(&early, 0), (859..1_000).collect::<Vec<_>>());
        assert_eq!(early.bytes(), 141 * 400);

        // Pictures 0 to 31 end at sample 25,600, right where packet 25 starts.
        let mut stopped = ring(FrameRate::Fps60, 2, 600, usize::MAX);
        for tick in 0..32 {
            stopped.push_video(0, video(tick)).unwrap();
        }
        stopped.push_audio(1, audio(1, 40 * AAC_FRAME)).unwrap();
        push(&mut stopped, 0..166);
        assert_eq!(held(&stopped, 0), (0..166).collect::<Vec<_>>());
        push(&mut stopped, 166..167);
        assert_eq!(
            held(&stopped, 0),
            (0..25).chain(26..167).collect::<Vec<_>>()
        );
        push(&mut stopped, 167..1_000);
        let sound: Vec<i64> = (0..25).chain(859..1_000).collect();
        assert_eq!(held(&stopped, 0), sound);
        // A track with no new sound keeps what it has, and so does one whose picture comes back.
        assert_eq!(held(&stopped, 1), [40]);
        stopped.push_video(0, video(1_300)).unwrap();
        push(&mut stopped, 1_000..1_100);
        assert_eq!(held(&stopped, 0)[..166], sound);
        assert_eq!(stopped.bytes(), retained_bytes(&stopped));
    }

    #[test]
    fn a_night_of_sound_alone_stays_small() {
        let mut ring = ring(FrameRate::Fps60, 1, 1_860, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        // Then the screen is off for 8 hours, and the sound goes on after its first 467 packets.
        // 469 packets start before the last picture ends, and 3 s more are 141.
        for packet in 467..467 + 8 * 3_600 * SAMPLE_RATE / AAC_FRAME {
            ring.push_audio(0, audio(0, packet * AAC_FRAME)).unwrap();
            assert!(ring.audio[0].packets.len() <= 469 + 141);
        }
        assert_eq!(ring.bytes(), 600 * 50_000 + 610 * 400);
        assert_eq!(ring.bytes(), retained_bytes(&ring));
    }

    #[test]
    fn refused_packets_leave_the_ring_unchanged() {
        let mut ring = ring(FrameRate::Fps60, 2, 600, usize::MAX);
        assert_eq!(
            ring.push_video(0, video(1)),
            Err(RingError::EpochWithoutKeyframe(0))
        );
        ring.push_video(0, video(0)).unwrap();
        ring.push_video(0, video(1)).unwrap();
        ring.push_audio(0, audio(0, 0)).unwrap();
        let before = format!("{ring:?}");
        let cases = [
            (
                ring.push_video(0, video(1)),
                RingError::NotIncreasing { last: 1, got: 1 },
            ),
            (
                ring.push_video(0, Pkt { dts: 3, ..video(2) }),
                RingError::PtsNotDts { pts: 2, dts: 3 },
            ),
            // Refused keyframes don't reach the keyframe index either.
            (
                ring.push_video(
                    0,
                    Pkt {
                        dts: 61,
                        ..video(60)
                    },
                ),
                RingError::PtsNotDts { pts: 60, dts: 61 },
            ),
            (
                ring.push_video(1, video(5)),
                RingError::EpochWithoutKeyframe(1),
            ),
            (
                ring.push_video(
                    0,
                    Pkt {
                        key: true,
                        ..video(MAX_VIDEO_PTS + 1)
                    },
                ),
                RingError::OutOfRange {
                    pts: MAX_VIDEO_PTS + 1,
                    max: MAX_VIDEO_PTS,
                },
            ),
            (ring.push_audio(2, audio(2, 0)), RingError::UnknownTrack(2)),
            (
                ring.push_audio(0, audio(0, 0)),
                RingError::NotIncreasing { last: 0, got: 0 },
            ),
            // One overlaps the last packet, the other leaves a hole that isn't whole packets.
            (
                ring.push_audio(0, audio(0, 512)),
                RingError::OffGrid { last: 0, got: 512 },
            ),
            (
                ring.push_audio(0, audio(0, 1_536)),
                RingError::OffGrid {
                    last: 0,
                    got: 1_536,
                },
            ),
            (
                ring.push_audio(
                    0,
                    Pkt {
                        dur: 960,
                        ..audio(0, 1_024)
                    },
                ),
                RingError::BadDuration(960),
            ),
            (
                ring.push_audio(
                    1,
                    Pkt {
                        dts: 1,
                        ..audio(1, 0)
                    },
                ),
                RingError::PtsNotDts { pts: 0, dts: 1 },
            ),
            (
                ring.push_audio(1, audio(1, -MAX_AUDIO_PTS - 1)),
                RingError::OutOfRange {
                    pts: -MAX_AUDIO_PTS - 1,
                    max: MAX_AUDIO_PTS,
                },
            ),
        ];
        for (result, expected) in cases {
            assert_eq!(result, Err(expected));
        }
        assert_eq!(format!("{ring:?}"), before);
        ring.push_audio(0, audio(0, 1_024)).unwrap();
        ring.push_video(2, video(60)).unwrap();
        assert_eq!(
            ring.push_video(1, video(120)),
            Err(RingError::EpochWentBack { last: 2, got: 1 })
        );
        assert_eq!(
            ring.push_video(2, video(60)),
            Err(RingError::NotIncreasing { last: 60, got: 60 })
        );
        assert_eq!(ring.keys.len(), 2);
    }

    #[test]
    fn keep_is_bounded() {
        assert_eq!(keep_ticks(30, 0, FrameRate::Fps60), 1_860);
        assert_eq!(keep_ticks(MAX_CLIP_SECONDS, 0, FrameRate::Fps60), 18_060);
        assert_eq!(keep_ticks(30, 5, FrameRate::Fps120), 4_320);
        let new = |rate, tracks, keep| Ring::new(rate, vec![(); tracks], keep, 1).map(|_| ());
        for keep in [0, -1, 600 * 60 + 1, i64::MAX] {
            assert_eq!(
                new(FrameRate::Fps60, 1, keep),
                Err(RingError::BadKeep(keep))
            );
        }
        assert_eq!(new(FrameRate::Fps120, 4, 600 * 120), Ok(()));
        assert_eq!(new(FrameRate::Fps120, MAX_AUDIO_TRACKS, 600 * 120), Ok(()));
        assert_eq!(
            new(FrameRate::Fps60, MAX_AUDIO_TRACKS + 1, 600),
            Err(RingError::TooManyTracks(9))
        );
        let empty = Ring::<()>::new(FrameRate::Fps30, Vec::new(), 1, 0).unwrap();
        assert_eq!(
            (empty.len(), empty.retained_ticks(), empty.bytes()),
            (0, 0, 0)
        );
        assert!(empty.is_empty());
    }
}
