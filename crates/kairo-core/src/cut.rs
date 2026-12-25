// SPDX-License-Identifier: GPL-3.0-or-later
//! Cutting a clip from the replay ring (docs/research/15-implementation-cookbook.md §5.3, steps
//! 2 to 5; P8 in its §0.2 plan-impacts table): plan the cut, wait until the ring holds all of
//! it, take a snapshot and rebase it so the clip starts at 0.
//!
//! A press gives a clip whenever the ring holds a keyframe at or before it. The clip starts on a
//! video keyframe K and stays inside K's segment (see [`crate::ring`]), so it spans neither two
//! encoder epochs nor a pause. If the picture had already stopped when the key was pressed (the
//! game closed), the clip is the footage up to its last picture. Nothing that is missing can hold
//! a save back: [`Ring::ready`] gives up on a silent stream after [`STALL_SECONDS`], and sound
//! the ring doesn't hold becomes silence.
//!
//! Each audio track starts with the AAC packet covering K's sample time plus the one before it,
//! so the decoder's warm-up frame lands before the clip starts (research 10 §5.8). The packets
//! keep their negative pts. With `use_editlist=0`, FFmpeg's MP4 muxer then holds video frame 0
//! for at most 42.7 ms instead of moving the audio (cookbook P8 and §5.3, to be confirmed by
//! M3's flash-and-beep test).

use std::fmt;
use std::ops::Range;

use crate::ring::{AAC_FRAME, Pkt, Ring, STALL_SECONDS, Track, VideoPkt};
use crate::timeline::{FrameRate, SAMPLE_RATE};

/// Where a clip starts and ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutPlan {
    /// The ring segment the clip comes from.
    pub segment: u64,
    /// The first video packet's pts: keyframe K. The save pins it.
    pub start_pts: i64,
    /// The last tick the clip asks for: the hotkey's tick, or the last picture's if the picture
    /// had stopped by then, plus the post-roll.
    pub end_pts: i64,
    /// The clip starts later than asked: its segment, or what the ring still holds of it, is
    /// shorter than the length asked for.
    pub truncated: bool,
}

/// Packets copied out of the ring and rebased: video pts 0 is keyframe K, and audio pts 0 is K's
/// sample time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot<P> {
    /// The encoder epoch, whose codec parameters the file uses.
    pub epoch: u32,
    /// The output frame rate: video pts count its ticks.
    pub rate: FrameRate,
    /// Video packets, pts = dts from 0, each 1 tick long.
    pub video: Vec<Pkt<P>>,
    /// Per audio track, its packets, without a gap from the one before the packet covering K
    /// (pts −2,047 to −1,024) to the end of the last picture.
    pub audio: Vec<Vec<Pkt<P>>>,
    /// Per audio track, how many of its packets are the track's silent one, because the ring held
    /// none for that place. With it the engine can tell the player that a sound was missing. The
    /// packet before K counts too: a track that began at K lacks only that one.
    pub filled: Vec<usize>,
    /// The picture stopped, or ticks were missing, before `end_pts`, so the clip ends sooner than
    /// asked.
    pub end_truncated: bool,
}

/// Why there is no clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutError {
    /// The ring holds no video.
    Empty,
    /// `pre_ticks` must be positive and `post_ticks` not negative.
    BadLength {
        /// The length before the hotkey.
        pre_ticks: i64,
        /// The post-roll.
        post_ticks: i64,
    },
    /// The hotkey's tick is older than every retained keyframe.
    BeforeBuffer(i64),
    /// The ring no longer holds the clip's first keyframe, at this tick: the save didn't pin it.
    StartGone(i64),
}

impl fmt::Display for CutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the replay ring is empty"),
            Self::BadLength {
                pre_ticks,
                post_ticks,
            } => write!(
                f,
                "the clip needs a positive length and no negative post-roll, not {pre_ticks} and {post_ticks}"
            ),
            Self::BeforeBuffer(tick) => write!(f, "tick {tick} is older than the replay ring"),
            Self::StartGone(tick) => write!(
                f,
                "the replay ring no longer holds the clip's first keyframe, tick {tick}"
            ),
        }
    }
}

impl std::error::Error for CutError {}

impl<P> Ring<P> {
    /// Plans a clip of `pre_ticks` before the hotkey's tick `t` and `post_ticks` after it. The
    /// save pins the plan's `start_pts` in the same lock.
    ///
    /// The last retained keyframe at or before `t` says which segment the clip comes from, so an
    /// encoder restart or a resume between the hotkey and the plan can't move the clip past its
    /// end. If that segment's last picture is more than [`STALL_SECONDS`] before `t`, the picture
    /// had stopped, and the clip counts back from that picture instead, at its full length. K is
    /// the segment's last keyframe at or before `t − pre_ticks`, or its first retained keyframe
    /// if none is.
    pub fn plan_cut(&self, t: i64, pre_ticks: i64, post_ticks: i64) -> Result<CutPlan, CutError> {
        if self.is_empty() {
            return Err(CutError::Empty);
        }
        if pre_ticks <= 0 || post_ticks < 0 {
            return Err(CutError::BadLength {
                pre_ticks,
                post_ticks,
            });
        }
        let key_by = |tick: i64| self.keys().iter().rfind(|&&(pts, _)| pts <= tick);
        let Some(&(key, segment)) = key_by(t) else {
            return Err(CutError::BeforeBuffer(t));
        };
        let after = self.video().partition_point(|v| v.segment <= segment);
        let last = self.video().get(after.saturating_sub(1));
        let last = last.map_or(key, |v| v.pkt.pts);
        let stopped = t.saturating_sub(last) > STALL_SECONDS * self.rate().hz();
        let t = if stopped { last } else { t };
        let want = t.saturating_sub(pre_ticks);
        let first = self.first_key(segment).unwrap_or(key);
        let start_pts = key_by(want).map_or(first, |&(pts, _)| pts.max(first));
        Ok(CutPlan {
            segment,
            start_pts,
            end_pts: t.saturating_add(post_ticks),
            truncated: start_pts > want,
        })
    }

    /// True once the save can take its snapshot. `now` is the current tick, read from the clock
    /// ([`crate::timeline::nearest_tick`]) rather than from the pacer, whose count stands still
    /// while recording is paused.
    ///
    /// The picture is there when it has reached `end_pts`, when a newer segment has begun, or
    /// when the newest picture is more than [`STALL_SECONDS`] old. A track is there when it
    /// reaches the end of the last picture the clip takes, or when its last packet ended more
    /// than [`STALL_SECONDS`] ago; one that never had a packet isn't waited for. So whatever
    /// stops, this is true from 3 s and one tick after `end_pts` on. It is also true once K has
    /// left the ring, which [`Ring::snapshot`] then reports.
    ///
    /// This checks the packets themselves. FFmpeg's native AAC encoder hands out a packet once
    /// its input is 2,048 samples past the packet's end (measured with FFmpeg 8.0.1), so in
    /// normal running this turns true once the mixer is 2,048 to 3,071 samples (43 to 64 ms) past
    /// the end of the clip's last picture.
    pub fn ready(&self, plan: &CutPlan, now: i64) -> bool {
        let (Some(newest), Some((_, last, _))) = (self.video().back(), self.pictures(plan)) else {
            return true;
        };
        let (hz, spt) = (self.rate().hz(), self.rate().samples_per_tick());
        let picture = newest.segment > plan.segment
            || newest.pkt.pts >= plan.end_pts
            || now.saturating_sub(newest.pkt.pts) > STALL_SECONDS * hz;
        let (audio_end, now) = ((last.pkt.pts + 1) * spt, now.saturating_mul(spt));
        let there =
            |end: i64| end >= audio_end || now.saturating_sub(end) > STALL_SECONDS * SAMPLE_RATE;
        let mut tracks = self.audio().iter();
        picture && tracks.all(|track| track.last.is_none_or(|last| there(last + AAC_FRAME)))
    }

    /// Takes the clip's packets and rebases them (cookbook §5.3, steps 4 and 5). Call it under
    /// the ring's lock once [`Ring::ready`] is true, then unpin. Video runs from K to `end_pts`
    /// within the segment. Each audio track runs from the packet before the one covering K to the
    /// end of the last picture taken, with the track's silent packet in every place the ring
    /// holds none for; those count 0 bytes, since they all share one packet. Every payload is
    /// cloned, so `P`'s `Clone` must only add a reference.
    ///
    /// It fails only if K is no longer in the ring, because the save didn't pin it.
    pub fn snapshot(&self, plan: &CutPlan) -> Result<Snapshot<P>, CutError>
    where
        P: Clone,
    {
        let Some((k, last, range)) = self.pictures(plan) else {
            return Err(CutError::StartGone(plan.start_pts));
        };
        let video = self.video().range(range).map(|v| {
            let pts = v.pkt.pts - k.pkt.pts;
            Pkt {
                pts,
                dts: pts,
                dur: 1,
                ..v.pkt.clone()
            }
        });
        let spt = self.rate().samples_per_tick();
        let (a0, audio_end) = (k.pkt.pts * spt, (last.pkt.pts + 1) * spt);
        let tracks = self.audio().iter();
        let (audio, filled) = tracks.map(|track| track.clip(a0, audio_end)).unzip();
        Ok(Snapshot {
            epoch: k.epoch,
            rate: self.rate(),
            video: video.collect(),
            audio,
            filled,
            end_truncated: last.pkt.pts < plan.end_pts,
        })
    }

    /// The clip's pictures in the ring: K, the last one, and the range of indexes from one to the
    /// other. `None` if K isn't there.
    fn pictures(&self, plan: &CutPlan) -> Option<(&VideoPkt<P>, &VideoPkt<P>, Range<usize>)> {
        let video = self.video();
        let start = video.partition_point(|v| v.pkt.pts < plan.start_pts);
        let end = video.partition_point(|v| v.segment <= plan.segment && v.pkt.pts <= plan.end_pts);
        let k = video.get(start)?;
        let is_k = k.pkt.key && (k.pkt.pts, k.segment) == (plan.start_pts, plan.segment);
        let last = video.get(end.checked_sub(1)?)?;
        (is_k && start < end).then_some((k, last, start..end))
    }
}

impl<P: Clone> Track<P> {
    /// The track's packets for a clip whose pictures run from sample `a0` to sample `end`, with
    /// pts 0 at `a0`, and how many of them are the silent one.
    fn clip(&self, a0: i64, end: i64) -> (Vec<Pkt<P>>, usize) {
        // How far `a0` is into the packet covering it. A track that never had a packet uses the
        // grid through sample 0.
        let into = (a0 - self.last.unwrap_or(0)).rem_euclid(AAC_FRAME);
        let first = a0 - into - AAC_FRAME;
        let held = self.packets.partition_point(|p| p.pts < first);
        let mut held = self.packets.range(held..).peekable();
        let mut filled = 0;
        let places = (first..end).step_by(AAC_FRAME as usize);
        let packets = places.map(|place| {
            let (bytes, payload) = match held.next_if(|p| p.pts == place) {
                Some(p) => (p.bytes, &p.payload),
                None => {
                    filled += 1;
                    (0, &self.silent)
                }
            };
            Pkt {
                pts: place - a0,
                dts: place - a0,
                dur: AAC_FRAME,
                key: true,
                bytes,
                payload: payload.clone(),
            }
        });
        (packets.collect(), filled)
    }
}

impl<P> Snapshot<P> {
    /// Every packet in the order the muxer takes them: by time, with video first on a tie and
    /// tracks in order. Stream 0 is video and stream `i + 1` audio track `i`. Times compare
    /// exactly, since a tick is a whole number of samples.
    pub fn interleaved(&self) -> Vec<(usize, &Pkt<P>)> {
        let spt = self.rate.samples_per_tick();
        let mut order: Vec<(i64, usize, usize)> = self
            .video
            .iter()
            .enumerate()
            .map(|(i, p)| (p.pts.saturating_mul(spt), 0, i))
            .chain(self.audio.iter().enumerate().flat_map(|(track, packets)| {
                packets
                    .iter()
                    .enumerate()
                    .map(move |(i, p)| (p.pts, track + 1, i))
            }))
            .collect();
        order.sort_unstable();
        order
            .into_iter()
            .filter_map(|(_, stream, i)| {
                let packet = if stream == 0 {
                    self.video.get(i)
                } else {
                    self.audio
                        .get(stream - 1)
                        .and_then(|packets| packets.get(i))
                };
                packet.map(|p| (stream, p))
            })
            .collect()
    }
}

/// Whole recordings: what a player can run into, a random test and timings.
#[cfg(test)]
mod recordings;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::fill::{Id, SILENT, audio, fill, ring, video};
    use crate::ring::{MAX_AUDIO_PTS, MAX_VIDEO_PTS, RingError};

    // Expected values come from an independent Python model of the ring and the cut.

    /// corecheck's case: 2 minutes at 60 fps, 2 tracks, a 31-second ring.
    fn two_minutes() -> Ring<Id> {
        let mut ring = ring(FrameRate::Fps60, 2, 1_860, usize::MAX);
        fill(&mut ring, 0, 0, 7_200, 0);
        ring
    }

    /// Epoch 0 holds ticks 0 to 599 and epoch 1 starts at 600, one track.
    fn two_epochs() -> Ring<Id> {
        let mut ring = ring(FrameRate::Fps60, 1, 12_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        fill(&mut ring, 1, 600, 600, 0);
        ring
    }

    /// Every packet's name and pts.
    fn names(packets: &[Pkt<Id>]) -> Vec<(Id, i64)> {
        packets.iter().map(|p| (p.payload, p.pts)).collect()
    }

    #[test]
    fn plans_a_thirty_second_clip_on_a_keyframe() {
        let ring = two_minutes();
        assert_eq!(
            ring.plan_cut(7_199, 1_800, 0),
            Ok(CutPlan {
                segment: 0,
                start_pts: 5_340,
                end_pts: 7_199,
                truncated: false,
            })
        );
    }

    #[test]
    fn ready_waits_for_the_audio_of_the_last_frame() {
        let mut ring = two_minutes();
        let plan = ring.plan_cut(7_199, 1_800, 0).unwrap();
        ring.pin(1, plan.start_pts);
        // Audio up to the end of tick 7,199 (sample 5,760,000) is complete only at tick 7,200.
        assert!(!ring.ready(&plan, 7_199));
        fill(&mut ring, 0, 7_200, 1, 0);
        assert!(ring.ready(&plan, 7_200));
        let snapshot = ring.snapshot(&plan).unwrap();
        ring.unpin(1);
        assert_eq!(snapshot.epoch, 0);
        assert!(!snapshot.end_truncated);
        // Each packet is the right one and in its place, not just any packet with that pts.
        let pictures: Vec<_> = (0..1_860).map(|i| ((0, 5_340 + i), i)).collect();
        assert_eq!(names(&snapshot.video), pictures);
        assert!(snapshot.video.iter().all(|p| p.dts == p.pts && p.dur == 1));
        assert!(snapshot.video.iter().all(|p| p.key == (p.pts % 60 == 0)));
        assert_eq!(snapshot.filled, [0, 0]);
        for (track, packets) in snapshot.audio.iter().enumerate() {
            // 1,455 packets from the one before the packet covering K, which is 1,920 samples
            // before K's own sample, 4,272,000.
            let pts = (0..1_455).map(|i| i * 1_024 - 1_920);
            let sound: Vec<_> = pts.map(|pts| ((track + 1, 4_272_000 + pts), pts)).collect();
            assert_eq!(names(packets), sound);
            assert!(packets.iter().all(|p| p.dts == p.pts && p.dur == 1_024));
            assert!(packets.iter().all(|p| p.key && p.bytes == 400));
        }
    }

    #[test]
    fn never_spans_two_epochs() {
        let ring = two_epochs();
        let plan = ring.plan_cut(1_199, 1_800, 0).unwrap();
        assert_eq!(
            (plan.segment, plan.start_pts, plan.truncated),
            (1, 600, true)
        );
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.epoch, snapshot.video.len()), (1, 600));
        assert_eq!(snapshot.audio[0][0].payload, (1, 478_208));
    }

    #[test]
    fn uses_the_epoch_holding_the_hotkey() {
        // The newest epoch would start the clip at 600, after its end at 590.
        let ring = two_epochs();
        let plan = ring.plan_cut(590, 120, 0).unwrap();
        assert_eq!(
            plan,
            CutPlan {
                segment: 0,
                start_pts: 420,
                end_pts: 590,
                truncated: false
            }
        );
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.epoch, snapshot.video.len()), (0, 171));
        assert_eq!(snapshot.audio[0][0].payload, (1, 334_848));
    }

    #[test]
    fn a_post_roll_past_the_epoch_ends_with_the_epoch() {
        let ring = two_epochs();
        let plan = ring.plan_cut(590, 120, 60).unwrap();
        assert_eq!(plan.end_pts, 650);
        // Epoch 0 has ended, so the ring will never hold ticks 600 to 650 of it.
        assert!(ring.ready(&plan, 600));
        let snapshot = ring.snapshot(&plan).unwrap();
        assert!(snapshot.end_truncated);
        assert_eq!(snapshot.video.len(), 180);
        assert_eq!(snapshot.video.last().map(|p| p.pts), Some(179));
        // Audio stops with the last frame taken (sample 480,000), not at the end asked for.
        assert_eq!(snapshot.audio[0].last().map(|p| p.pts), Some(143_232));
    }

    #[test]
    fn the_start_keyframe_may_fall_exactly_on_t_minus_pre() {
        let ring = two_epochs();
        let plan = ring.plan_cut(300, 120, 0).unwrap();
        assert_eq!((plan.start_pts, plan.truncated), (180, false));
        // A hotkey on an epoch's first tick belongs to that epoch.
        let plan = ring.plan_cut(600, 60, 0).unwrap();
        assert_eq!(
            (plan.segment, plan.start_pts, plan.truncated),
            (1, 600, true)
        );
    }

    #[test]
    fn a_hotkey_in_a_stall_between_epochs_uses_the_earlier_epoch() {
        // Epoch 0 ends at tick 599; the encoder comes back as epoch 1 at tick 720.
        let mut ring = ring(FrameRate::Fps60, 1, 12_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        fill(&mut ring, 1, 720, 600, 0);
        let plan = ring.plan_cut(650, 120, 0).unwrap();
        assert_eq!(
            (plan.segment, plan.start_pts, plan.truncated),
            (0, 480, false)
        );
        assert!(ring.ready(&plan, 720));
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.video.len(), snapshot.end_truncated), (120, true));
    }

    #[test]
    fn a_hotkey_over_3_s_after_the_last_picture_counts_back_from_that_picture() {
        let mut ring = ring(FrameRate::Fps60, 0, 12_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        let plan = |t| {
            let plan = ring.plan_cut(t, 120, 30).unwrap();
            (plan.start_pts, plan.end_pts, plan.truncated)
        };
        // 3 s after tick 599 the encoder may still come back; one tick later it has stopped.
        assert_eq!(plan(779), (540, 809, false));
        assert_eq!(plan(780), (420, 629, false));
        assert_eq!(plan(i64::MAX), (420, 629, false));
    }

    #[test]
    fn a_resume_without_a_keyframe_leaves_the_clip_before_the_pause() {
        let mut ring = ring(FrameRate::Fps60, 0, 12_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        // The same encoder goes on at tick 1,000, and its next keyframe is tick 1,020.
        fill(&mut ring, 0, 1_000, 20, 0);
        let plan = ring.plan_cut(1_019, 120, 0).unwrap();
        assert_eq!((plan.segment, plan.start_pts, plan.end_pts), (0, 420, 599));
        assert!(ring.ready(&plan, 1_019));
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.video.len(), snapshot.end_truncated), (180, false));
        fill(&mut ring, 0, 1_020, 1, 0);
        let plan = ring.plan_cut(1_020, 120, 0).unwrap();
        assert_eq!(
            (plan.segment, plan.start_pts, plan.truncated),
            (1, 1_020, true)
        );
    }

    #[test]
    fn a_video_only_clip_waits_for_its_post_roll() {
        let mut ring = ring(FrameRate::Fps60, 0, 12_000, usize::MAX);
        fill(&mut ring, 0, 0, 600, 0);
        let plan = ring.plan_cut(590, 120, 60).unwrap();
        assert_eq!((plan.start_pts, plan.end_pts), (420, 650));
        assert!(!ring.ready(&plan, 599));
        // If the picture stops here, the save gives up on it after 3 s.
        assert!(!ring.ready(&plan, 779));
        assert!(ring.ready(&plan, 780));
        fill(&mut ring, 0, 600, 50, 0);
        assert!(!ring.ready(&plan, 649));
        fill(&mut ring, 0, 650, 1, 0);
        assert!(ring.ready(&plan, 650));
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.video.len(), snapshot.end_truncated), (231, false));
        assert!(snapshot.audio.is_empty());
    }

    #[test]
    fn missing_ticks_at_the_end_dont_stall_the_save() {
        // The encoder lost ticks 100 to 104 inside one epoch, and the clip asks for tick 102.
        let mut ring = ring(FrameRate::Fps60, 1, 600, usize::MAX);
        fill(&mut ring, 0, 0, 100, 0);
        let plan = ring.plan_cut(90, 60, 12).unwrap();
        assert_eq!((plan.segment, plan.start_pts, plan.end_pts), (0, 0, 102));
        assert!(!ring.ready(&plan, 99));
        fill(&mut ring, 0, 105, 100, 0);
        assert!(ring.ready(&plan, 204));
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!((snapshot.video.len(), snapshot.end_truncated), (100, true));
        // Audio ends with frame 99, the last one taken. The recording has no sound before K, so
        // the packet before the one covering K is silence.
        let audio = names(&snapshot.audio[0]);
        assert_eq!(audio.first(), Some(&((1, SILENT), -1_024)));
        assert_eq!(audio.last(), Some(&((1, 79_872), 79_872)));
        assert_eq!(snapshot.filled, [1]);
    }

    #[test]
    fn sound_the_ring_lacks_is_silence_and_not_waited_for() {
        // Pictures 0 to 63 end at sample 51,200, right where packet 50 starts.
        let mut ring = ring(FrameRate::Fps60, 3, 600, usize::MAX);
        for tick in 0..64 {
            ring.push_video(0, video(tick)).unwrap();
        }
        let push = |ring: &mut Ring<Id>, track, packets: Range<i64>| {
            for packet in packets {
                ring.push_audio(track, audio(track, packet * 1_024))
                    .unwrap();
            }
        };
        let plan = ring.plan_cut(63, 60, 0).unwrap();
        // Track 0 is on time. It is there with packet 49, which ends with the last picture.
        push(&mut ring, 0, 0..49);
        assert!(!ring.ready(&plan, 63));
        push(&mut ring, 0, 49..51);
        assert!(ring.ready(&plan, 63));
        // Track 1 loses 3 packets and dies: its last one ends at tick 32, 3 s before tick 212.
        push(&mut ring, 1, 0..10);
        push(&mut ring, 1, 13..25);
        assert!(!ring.ready(&plan, 212));
        assert!(ring.ready(&plan, 213));
        // Track 2 never had a packet.
        let snapshot = ring.snapshot(&plan).unwrap();
        assert_eq!(snapshot.filled, [1, 1 + 3 + 25, 51]);
        let held = [0..50, 0..25, 0..0];
        for (track, packets) in snapshot.audio.iter().enumerate() {
            let expected: Vec<_> = (-1..50)
                .map(|n| {
                    let lost = track == 1 && (10..13).contains(&n);
                    let sound = held[track].contains(&n) && !lost;
                    let pts = n * 1_024;
                    ((track + 1, if sound { pts } else { SILENT }), pts)
                })
                .collect();
            assert_eq!(names(packets), expected);
            // Silence is one packet shared by every place, so it counts no bytes of its own.
            let bytes = 400 * (packets.len() - snapshot.filled[track]);
            assert_eq!(packets.iter().map(|p| p.bytes).sum::<usize>(), bytes);
        }
    }

    #[test]
    fn hand_made_plans_cannot_overflow() {
        let ring = two_epochs();
        let plan = |segment, start_pts, end_pts| CutPlan {
            segment,
            start_pts,
            end_pts,
            truncated: false,
        };
        let whole = plan(0, 0, i64::MAX);
        assert_eq!(ring.snapshot(&whole).map(|s| s.video.len()), Ok(600));
        for now in [i64::MIN, i64::MAX] {
            assert!(ring.ready(&whole, now));
        }
        let newest = plan(1, 600, i64::MAX);
        assert!(!ring.ready(&newest, i64::MIN));
        assert!(ring.ready(&newest, i64::MAX));
        // No keyframe K there: before the ring, after it, in another segment, no keyframe, and an
        // end before K. A save that waits for one of these must not wait for ever.
        for plan in [
            plan(0, i64::MIN, i64::MAX),
            plan(1, i64::MAX, i64::MAX),
            plan(1, 60, 600),
            plan(0, 61, 600),
            plan(0, 60, 59),
        ] {
            assert!(ring.ready(&plan, 0));
            let gone = CutError::StartGone(plan.start_pts);
            assert_eq!(ring.snapshot(&plan), Err(gone));
        }
    }

    #[test]
    fn the_largest_pts_cannot_overflow() {
        let mut ring = ring(FrameRate::Fps30, 1, 600, usize::MAX);
        let key = |tick| Pkt {
            key: true,
            ..video(tick)
        };
        for sign in [-1, 1] {
            let (tick, sample) = (sign * MAX_VIDEO_PTS, sign * MAX_AUDIO_PTS);
            let refused = |pts, max| Err(RingError::OutOfRange { pts, max });
            let further = tick + sign;
            let result = ring.push_video(0, key(further));
            assert_eq!(result, refused(further, MAX_VIDEO_PTS));
            let further = sample + sign;
            let result = ring.push_audio(0, audio(0, further));
            assert_eq!(result, refused(further, MAX_AUDIO_PTS));

            ring.push_video(0, key(tick)).unwrap();
            ring.push_audio(0, audio(0, sample)).unwrap();
            let plan = ring.plan_cut(tick, i64::MAX, i64::MAX).unwrap();
            assert!(ring.ready(&plan, i64::MAX));
            let snapshot = ring.snapshot(&plan).unwrap();
            assert_eq!(names(&snapshot.video), [((0, tick), 0)]);
        }
    }

    #[test]
    fn the_first_aac_packet_for_every_offset() {
        // Research 10 §8.4: for each offset of the keyframe inside a packet, the first packet
        // written starts 1,024 to 2,047 samples early and the second 0 to 1,023.
        for origin in [0, 3_072, -300] {
            let track = Track {
                silent: (1, SILENT),
                last: Some(origin + 19 * 1_024),
                packets: (0..20).map(|j| audio(0, origin + 1_024 * j)).collect(),
            };
            for offset in 0..1_024 {
                let a0 = origin + 8 * 1_024 + offset;
                let (packets, filled) = track.clip(a0, a0 + 1);
                let first = -1_024 - offset;
                assert_eq!(
                    names(&packets),
                    [
                        ((1, a0 + first), first),
                        ((1, a0 + first + 1_024), first + 1_024)
                    ],
                    "offset {offset}"
                );
                assert_eq!(filled, 0);
            }
        }
    }

    #[test]
    fn bad_requests() {
        let empty = ring(FrameRate::Fps60, 1, 600, usize::MAX);
        assert_eq!(empty.plan_cut(10, 10, 0), Err(CutError::Empty));
        let ring = two_epochs();
        assert_eq!(
            ring.plan_cut(10, 0, 0),
            Err(CutError::BadLength {
                pre_ticks: 0,
                post_ticks: 0
            })
        );
        assert_eq!(
            ring.plan_cut(10, 10, -1),
            Err(CutError::BadLength {
                pre_ticks: 10,
                post_ticks: -1
            })
        );
        for t in [-1, i64::MIN] {
            assert_eq!(ring.plan_cut(t, 10, 0), Err(CutError::BeforeBuffer(t)));
        }
        // A hotkey ahead of the encoder uses the newest epoch.
        assert_eq!(ring.plan_cut(5_000, 60, 0).map(|plan| plan.segment), Ok(1));
        // The longest request there is gets all of it.
        assert_eq!(
            ring.plan_cut(i64::MAX, i64::MAX, i64::MAX),
            Ok(CutPlan {
                segment: 1,
                start_pts: 600,
                end_pts: i64::MAX,
                truncated: true
            })
        );
    }

    #[test]
    fn interleaves_by_time_with_video_first() {
        let packet = |pts| Pkt {
            pts,
            dts: pts,
            dur: 1,
            key: true,
            bytes: 0,
            payload: (),
        };
        let snapshot = Snapshot {
            epoch: 0,
            rate: FrameRate::Fps60,
            video: vec![packet(0), packet(1), packet(2)],
            audio: vec![
                vec![packet(-1_920), packet(-896), packet(128), packet(1_152)],
                vec![packet(-1_920), packet(800)],
            ],
            filled: vec![0, 0],
            end_truncated: false,
        };
        let order: Vec<(usize, i64)> = snapshot
            .interleaved()
            .into_iter()
            .map(|(stream, p)| (stream, p.pts))
            .collect();
        assert_eq!(
            order,
            [
                (1, -1_920),
                (2, -1_920),
                (1, -896),
                (0, 0),
                (1, 128),
                (0, 1),
                (2, 800),
                (1, 1_152),
                (0, 2),
            ]
        );
    }
}
