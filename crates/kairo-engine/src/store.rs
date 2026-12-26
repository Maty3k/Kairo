// SPDX-License-Identifier: GPL-3.0-or-later
//! The last minutes in memory, behind one lock (docs/milestones/M3.md, PR 10).
//!
//! The encoders' threads bring their packets, and the saver ([`crate::save`]) takes clips out.
//! `kairo_core::{ring, cut}` decide what belongs to a clip. This file adds what they don't know:
//!
//! - **Nobody waits long for the lock.** Under it packets are only counted and moved: no file, no
//!   encoder and no driver is ever called. The longest hold is measured all the time
//!   ([`Counts::longest_hold`]).
//! - **Old footage goes one GOP at a time.** After a long pause, or once a save lets go of its
//!   footage, the ring would drop minutes of packets with the next picture, and the encoder's
//!   thread would need 200 ms to free them. So the store holds a pin of its own on the second GOP,
//!   and each picture drops one GOP at most. At 60 pictures a second five minutes are gone after
//!   5 seconds.
//! - **Its memory goes after the lock.** Freeing one GOP takes 0.4 ms, but 7 to 28 ms when Windows
//!   takes a large piece of memory back (measured on GitHub's machine). So the store has a second
//!   reference to each picture. The ring drops only its own.
//! - **An epoch's parameters** stay as long as a picture of that epoch is here. A clip has its
//!   own copy.
//! - **Why a clip is short**, in the contract's words (`kairo_rpc::Shortened`).

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kairo_core::cut::{CutError, CutPlan, Snapshot};
use kairo_core::ring::{AAC_FRAME, HOLE_SECONDS, Pkt, Ring, keep_ticks};
use kairo_core::timeline::{FrameRate, SAMPLE_RATE, nearest_tick};
use kairo_encode::settings::VideoSettings;
use kairo_rpc::{BufferStatus, MissingSound, Shortened, ShortenedReason, Track};

/// The store's own pin. Those of the saves count from 1.
const BROOM: u64 = 0;

/// The recorder's replay buffer, which its loops know as [`crate::parts::Store`].
#[cfg(windows)]
pub type Replay = Buffer<kairo_encode::packet::Packet, kairo_encode::packet::Params>;

/// A replay buffer of packets `P`, whose epochs have the parameters `Q`. The tests on the Mac put
/// numbers in it.
pub struct Buffer<P, Q> {
    state: Mutex<State<P, Q>>,
    start_hns: i64,
    rate: FrameRate,
    /// The longest clip, in ticks.
    longest: i64,
    /// The most it may hold, in bytes.
    cap: usize,
    longest_hold_ns: AtomicU64,
}

/// How the buffer has done so far.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Counts {
    /// Packets that didn't fit in, such as those of an encoder that was given up.
    pub refused: u64,
    /// Why the last one didn't.
    pub refusal: Option<String>,
    /// The longest that anybody has held the lock.
    pub longest_hold: Duration,
}

struct State<P, Q> {
    ring: Ring<P>,
    /// The ring's GOPs, oldest first. Pictures that come after a pause and before the next keyframe
    /// belong to the GOP from before it.
    gops: VecDeque<Gop<P>>,
    /// The epochs' parameters, oldest first.
    params: Vec<(u32, Q)>,
    /// The newest picture's epoch and tick.
    newest: Option<(u32, i64)>,
    /// Why an unbroken stretch of picture has begun that has no keyframe yet.
    began: Option<ShortenedReason>,
    /// The last save's pin.
    pins: u64,
    refused: u64,
    refusal: Option<String>,
}

/// What the store remembers of a GOP.
struct Gop<P> {
    key: i64,
    epoch: u32,
    /// The store's own references.
    pictures: Vec<P>,
    /// Set if clips can't go back past this keyframe, and why.
    began: Option<ShortenedReason>,
}

#[cfg(windows)]
impl Replay {
    /// An empty buffer for a recording that starts at `start_hns` (QPC in 100 ns), for clips of up
    /// to `keep_seconds`.
    pub fn new(start_hns: i64, video: &VideoSettings, keep_seconds: u32) -> Result<Self, String> {
        let silent = crate::sound::TRACKS
            .iter()
            .map(|t| kairo_encode::aac::silent_packet(t.channels, t.bit_rate))
            .collect::<Result<_, _>>()?;
        Self::with(silent, start_hns, video, keep_seconds)
    }
}

#[cfg(windows)]
impl crate::parts::Store for Replay {
    fn begin(&self, epoch: u32, params: kairo_encode::packet::Params) {
        Buffer::begin(self, epoch, params);
    }

    fn picture(&self, epoch: u32, packet: kairo_encode::packet::Pkt) {
        Buffer::picture(self, epoch, packet);
    }

    fn sound(&self, track: usize, packet: kairo_encode::packet::Pkt) {
        Buffer::sound(self, track, packet);
    }
}

impl<P: Clone, Q> Buffer<P, Q> {
    /// A buffer whose sound tracks have these packets of silence.
    pub(crate) fn with(
        silent: Vec<P>,
        start_hns: i64,
        video: &VideoSettings,
        keep_seconds: u32,
    ) -> Result<Self, String> {
        let rate = video.rate;
        let keep = keep_ticks(keep_seconds, 0, rate);
        let cap = cap_bytes(video.peak, keep, rate);
        let ring = Ring::new(rate, silent, keep, cap).map_err(|e| e.to_string())?;
        Ok(Self {
            state: Mutex::new(State {
                ring,
                gops: VecDeque::new(),
                params: Vec::new(),
                newest: None,
                began: None,
                pins: BROOM,
                refused: 0,
                refusal: None,
            }),
            start_hns,
            rate,
            longest: i64::from(keep_seconds) * rate.hz(),
            cap,
            longest_hold_ns: AtomicU64::new(0),
        })
    }

    /// The parameters of an epoch, before its first picture.
    pub(crate) fn begin(&self, epoch: u32, params: Q) {
        self.locked(|state| {
            state.params.retain(|&(of, _)| of != epoch);
            state.params.push((epoch, params));
        });
    }

    /// A picture. One that doesn't fit in is only counted.
    pub(crate) fn picture(&self, epoch: u32, packet: Pkt<P>) {
        let picture = packet.payload.clone();
        let old = self.locked(|state| {
            let done = state.picture(epoch, packet);
            state.count(done)
        });
        // The lock is gone, so this is where memory is freed: the old GOP's, or that of a picture
        // that didn't fit in.
        drop((old, picture));
    }

    /// 1,024 samples of a track. A packet that doesn't fit in is only counted.
    pub(crate) fn sound(&self, track: usize, packet: Pkt<P>) {
        self.locked(|state| {
            let done = state.ring.push_audio(track, packet);
            state.count(done.map_err(|e| e.to_string()))
        });
    }

    /// How full it is.
    pub fn status(&self) -> BufferStatus {
        let (retained, pictures, bytes) = self.locked(|state| {
            let ring = &state.ring;
            (ring.retained_ticks(), ring.len(), ring.bytes())
        });
        // The byte limit only matters if the encoder makes more than it was asked for. The first
        // seconds say little about that, so they don't count.
        let fits = if bytes > self.cap / 2 {
            self.cap as u128 * pictures as u128 / bytes as u128
        } else {
            u128::MAX
        };
        let fits = i64::try_from(fits).unwrap_or(i64::MAX);
        BufferStatus {
            buffered_ms: self.ms(retained.min(self.longest)),
            capacity_ms: self.ms(fits.min(self.longest)),
            bytes: bytes as u64,
        }
    }

    /// How it has done so far.
    pub fn counts(&self) -> Counts {
        let (refused, refusal) = self.locked(|state| (state.refused, state.refusal.clone()));
        Counts {
            refused,
            refusal,
            longest_hold: Duration::from_nanos(self.longest_hold_ns.load(Ordering::Relaxed)),
        }
    }

    /// Plans a clip of the last `seconds` before `pressed_hns`. Its footage stays until the plan is
    /// dropped, or [taken](Planned::take).
    pub(crate) fn plan(
        self: &Arc<Self>,
        seconds: u32,
        pressed_hns: i64,
    ) -> Result<Planned<P, Q>, CutError> {
        let t = nearest_tick(pressed_hns, self.start_hns, self.rate);
        let asked = i64::from(seconds) * self.rate.hz();
        let (cut, lost, pin) = self.locked(|state| {
            let cut = state.ring.plan_cut(t, asked, 0)?;
            state.pins += 1;
            state.ring.pin(state.pins, cut.start_pts);
            // Counted now, since the GOPs before the clip may be gone when it is taken.
            let want = cut.end_pts - asked;
            Ok((
                cut,
                lost_before(&state.gops, cut.start_pts, want),
                state.pins,
            ))
        })?;
        Ok(Planned {
            buffer: Arc::clone(self),
            cut,
            asked,
            lost,
            pin,
        })
    }

    /// `ticks` in ms.
    fn ms(&self, ticks: i64) -> u32 {
        to_ms(ticks, self.rate.hz())
    }
}

impl<P, Q> Buffer<P, Q> {
    /// Runs `work` under the lock, and measures it. `work` only touches memory, so that nothing
    /// can hang in it. A panic in it doesn't end the recording: the next caller goes on.
    fn locked<T>(&self, work: impl FnOnce(&mut State<P, Q>) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let since = Instant::now();
        let done = work(&mut state);
        let held = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
        drop(state);
        self.longest_hold_ns.fetch_max(held, Ordering::Relaxed);
        done
    }
}

impl<P: Clone, Q> State<P, Q> {
    /// Returns what had to go for it.
    fn picture(&mut self, epoch: u32, packet: Pkt<P>) -> Result<Vec<Gop<P>>, String> {
        if !self.params.iter().any(|&(of, _)| of == epoch) {
            return Err(format!("epoch {epoch} has no parameters"));
        }
        let (tick, key, before) = (packet.pts, packet.key, self.ring.len());
        let picture = packet.payload.clone();
        self.ring
            .push_video(epoch, packet)
            .map_err(|e| e.to_string())?;
        // The ring has the same rules for where a stretch begins.
        let hole = HOLE_SECONDS * self.ring.rate().hz();
        self.began = match self.newest {
            None => Some(ShortenedReason::JustStarted),
            Some((last, _)) if epoch > last => Some(ShortenedReason::Restarted),
            Some((_, last)) if tick - last > hole => Some(ShortenedReason::Paused),
            Some(_) => self.began,
        };
        self.newest = Some((epoch, tick));
        if key {
            self.gops.push_back(Gop {
                key: tick,
                epoch,
                pictures: Vec::new(),
                began: self.began.take(),
            });
        }
        if let Some(gop) = self.gops.back_mut() {
            gop.pictures.push(picture);
        }
        Ok(self.sweep(before + 1))
    }
}

impl<P, Q> State<P, Q> {
    /// Follows the ring, which had `before` pictures: returns the GOPs that it has dropped, and lets
    /// it drop one more next time.
    fn sweep(&mut self, before: usize) -> Vec<Gop<P>> {
        let mut gone = before - self.ring.len().min(before);
        let mut old = Vec::new();
        while gone > 0
            && let Some(gop) = self.gops.pop_front()
        {
            gone -= gop.pictures.len().min(gone);
            old.push(gop);
        }
        if let Some(second) = self.gops.get(1) {
            self.ring.pin(BROOM, second.key);
        }
        // Epochs that haven't given a picture yet are newer than all that have.
        if let Some(oldest) = self.gops.front().map(|gop| gop.epoch) {
            self.params.retain(|&(of, _)| of >= oldest);
        }
        old
    }

    /// Returns what the pin alone had kept.
    fn unpin(&mut self, pin: u64) -> Vec<Gop<P>> {
        let before = self.ring.len();
        self.ring.unpin(pin);
        self.sweep(before)
    }

    fn count<T>(&mut self, done: Result<T, String>) -> Option<T> {
        done.map_err(|why| {
            self.refused += 1;
            self.refusal = Some(why);
        })
        .ok()
    }
}

/// A clip that was asked for. Its footage stays in the buffer until this is dropped.
pub(crate) struct Planned<P, Q> {
    buffer: Arc<Buffer<P, Q>>,
    cut: CutPlan,
    /// The length asked for, in ticks.
    asked: i64,
    /// What it lacks at its start.
    lost: Vec<(ShortenedReason, i64)>,
    pin: u64,
}

/// A clip out of the buffer, with all that its file and the answer need.
pub(crate) struct Clip<P, Q> {
    pub(crate) packets: Snapshot<P>,
    /// Its epoch's parameters.
    pub(crate) params: Q,
    pub(crate) duration_ms: u32,
    pub(crate) shortened: Option<Shortened>,
    pub(crate) missing_sound: Vec<MissingSound>,
}

impl<P: Clone, Q: Clone> Planned<P, Q> {
    /// True once the buffer has all that it will get for this clip: at the latest when `now_hns` is
    /// more than 3 seconds past the press (`Ring::ready`).
    pub(crate) fn ready(&self, now_hns: i64) -> bool {
        let now = nearest_tick(now_hns, self.buffer.start_hns, self.buffer.rate);
        self.buffer.locked(|state| state.ring.ready(&self.cut, now))
    }

    /// The clip as far as the buffer has it. Its packets are shared, not copied.
    pub(crate) fn take(self) -> Result<Clip<P, Q>, String> {
        let (packets, params) = self.buffer.locked(|state| {
            let packets = state.ring.snapshot(&self.cut).map_err(|e| e.to_string())?;
            let params = state.params.iter().find(|&&(of, _)| of == packets.epoch);
            match params {
                Some((_, params)) => Ok((packets, params.clone())),
                None => Err("the clip's parameters are gone".to_owned()),
            }
        })?;
        let hz = self.buffer.rate.hz();
        let last = packets.video.last().map_or(0, |p| p.pts);
        let ticks = last + 1;
        let shortened = (ticks < self.asked).then(|| {
            let mut lost = self.lost.clone();
            let end = self.cut.end_pts - self.cut.start_pts - last;
            add(&mut lost, ShortenedReason::Stopped, end);
            Shortened {
                asked_ms: to_ms(self.asked, hz),
                reason: costliest(&lost),
            }
        });
        Ok(Clip {
            duration_ms: to_ms(ticks, hz),
            shortened,
            missing_sound: missing_sound(&packets),
            packets,
            params,
        })
    }
}

impl<P, Q> Drop for Planned<P, Q> {
    fn drop(&mut self) {
        let old = self.buffer.locked(|state| state.unpin(self.pin));
        // The lock is gone, so this is where memory is freed.
        drop(old);
    }
}

/// The most the buffer may hold: `keep` ticks of the picture at its peak rate, and a tenth more
/// (cookbook §5.1).
fn cap_bytes(peak: u32, keep: i64, rate: FrameRate) -> usize {
    let bits = i128::from(peak) * i128::from(keep) / i128::from(rate.hz());
    usize::try_from(bits / 8 * 11 / 10).unwrap_or(usize::MAX)
}

/// Why a clip that starts at `start` has nothing from before, back to `want`, with the ticks that
/// each reason cost.
///
/// It goes back from one stretch of picture to the one before. If the clip starts where recording
/// went on after a pause, that pause cost all that was recorded before it, back to where that
/// stretch began, and the time of the pause itself. Then comes what that beginning cost. The
/// oldest GOP begins a stretch too: what was before it had to go.
fn lost_before<P>(gops: &VecDeque<Gop<P>>, start: i64, want: i64) -> Vec<(ShortenedReason, i64)> {
    let mut lost = Vec::new();
    let mut newer: Option<(i64, ShortenedReason)> = None;
    for (n, gop) in gops.iter().enumerate().rev() {
        let began = match gop.began {
            None if n == 0 => Some(ShortenedReason::MemoryLimit),
            began => began,
        };
        let Some(reason) = began.filter(|_| gop.key <= start) else {
            continue;
        };
        if let Some((at, why)) = newer {
            add(&mut lost, why, at - gop.key.max(want));
        }
        newer = Some((gop.key, reason));
    }
    if let Some((at, why)) = newer {
        add(&mut lost, why, at - want);
    }
    lost
}

/// Adds what `reason` cost, if it cost anything.
fn add(lost: &mut Vec<(ShortenedReason, i64)>, reason: ShortenedReason, ticks: i64) {
    if ticks <= 0 {
        return;
    }
    match lost.iter_mut().find(|(of, _)| *of == reason) {
        Some((_, sum)) => *sum += ticks,
        None => lost.push((reason, ticks)),
    }
}

/// The reason that cost the most.
fn costliest(lost: &[(ShortenedReason, i64)]) -> ShortenedReason {
    lost.iter()
        .max_by_key(|&&(_, ticks)| ticks)
        .map_or(ShortenedReason::Stopped, |&(reason, _)| reason)
}

/// The tracks where silence stands in for sound that never came. The ring's silent packets count
/// 0 bytes. The first packet of a clip lies before its first picture, so nobody would hear it.
fn missing_sound<P>(clip: &Snapshot<P>) -> Vec<MissingSound> {
    let tracks = [Track::Mix, Track::Game, Track::Mic];
    let per_track = tracks.into_iter().zip(&clip.audio);
    per_track
        .filter_map(|(track, packets)| {
            let missing = packets.iter().skip(1).filter(|p| p.bytes == 0).count();
            let samples = i64::try_from(missing).unwrap_or(0) * AAC_FRAME;
            (missing > 0).then(|| MissingSound {
                track,
                missing_ms: to_ms(samples, SAMPLE_RATE),
            })
        })
        .collect()
}

/// `count` steps of `per_second` in ms, rounded.
fn to_ms(count: i64, per_second: i64) -> u32 {
    let ms = (i128::from(count) * 1_000 + i128::from(per_second) / 2) / i128::from(per_second);
    u32::try_from(ms.max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
pub(crate) mod tests;
