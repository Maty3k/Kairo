// SPDX-License-Identifier: GPL-3.0-or-later
//! What a source tells its receiver. Nothing here waits.
//!
//! - A packet that finds no room is dropped. The next one that goes out counts its frames.
//! - `Open` and `Closed` are kept until there is room and go out before any packet, so the
//!   receiver gets every one of them, in order.
//! - Sound that Windows lost makes the next packet a `discontinuity`, if Windows says so or the
//!   times of a game's sound show it.
//!
//! **What isn't found:** a game's sound that Windows spoils, because neither flags nor times show
//! it. It is known to buzz after some hours (OBS issue 13175, Windows 11 25H2) and said to have
//! 30 ms of zeros in it now and then. `capture` opens the recording anew every ten minutes, which
//! ends the buzzing.

use std::collections::VecDeque;
use std::mem;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::keeper::End;
use crate::{Event, Source};

/// The channels of a source's packets. Windows mixes whatever a game plays into two, and [`mono`]
/// makes one of a microphone's.
pub fn channels(source: Source) -> usize {
    match source {
        Source::Game { .. } => 2,
        Source::Microphone => 1,
    }
}

/// A packet's samples. What Windows calls silent may hold anything, so that isn't looked at.
pub fn samples(bytes: &[u8], silent: bool) -> Vec<f32> {
    let (samples, _) = bytes.as_chunks::<4>();
    if silent {
        return vec![0.0; samples.len()];
    }
    samples.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// One channel out of a microphone's `channels`: the mean of its first two. Windows can do that
/// too, but some microphones are silent then (github.com/can1357/oh-my-pi/pull/22988).
pub fn mono(samples: &[f32], channels: usize) -> Vec<f32> {
    let used = channels.clamp(1, 2);
    let frames = samples.chunks_exact(channels.max(1));
    let mean = |frame: &[f32]| frame[..used].iter().sum::<f32>() / used as f32;
    frames.map(mean).collect()
}

/// How far a microphone's times may be off, in 100 ns: 150 ms. Windows keeps 100 ms for a reader
/// that is late, so right times are hardly older. Of a microphone whose times are 190 ms old or
/// more the mixer takes nothing, because it is only 200 ms behind (`kairo_core::mix`; measured).
const WRONG_HNS: u64 = 1_500_000;

/// How long `frames` last at 48 kHz, in 100 ns.
fn length_hns(frames: u32) -> i64 {
    i64::from(frames) * 10_000_000 / 48_000
}

/// A packet as Windows gave it.
pub struct Packet {
    /// When its first frame was recorded: QPC time in 100 ns.
    pub ts_hns: i64,
    /// When it was read, in the same time.
    pub read_hns: i64,
    /// Its frames at 48 kHz.
    pub frames: u32,
    /// Their samples.
    pub data: Vec<f32>,
    /// Windows' flag: something is missing before it.
    pub discontinuity: bool,
    /// Windows' flag: `ts_hns` can't be trusted.
    pub timestamp_error: bool,
}

/// Everything on its way to the receiver.
#[derive(Default)]
pub struct Outbox {
    /// `None` once the source was stopped or the receiver is gone.
    pub to: Option<SyncSender<Event>>,
    /// The number of the worker that is heard. Every loss raises it, so nothing from a worker that
    /// was given up comes after the `Closed` that says so.
    pub worker: u32,
    /// Whether that worker gave a sign of life since the keeper last asked.
    pub alive: bool,
    /// Every `Open` and `Closed` that found no room. A try adds two at most, and tries that fail
    /// are soon 10 s apart.
    waiting: VecDeque<Event>,
    /// Whether the last of them was a `Closed`: a loss is told once, not once per try.
    closed: bool,
    /// What is being recorded; `None` while nothing is.
    open: Option<Source>,
    /// When the next packet starts if nothing is missing; `None` before a recording's first one.
    next_hns: Option<i64>,
    /// Whether this recording's times are ours, because the microphone's are wrong.
    own_times: bool,
    /// Frames dropped since the last packet that went out.
    lost_frames: u32,
    /// Whether Windows lost something since then.
    gap: bool,
}

impl Outbox {
    pub fn new(to: SyncSender<Event>) -> Outbox {
        Outbox {
            to: Some(to),
            ..Outbox::default()
        }
    }

    /// The recording has started.
    fn open(&mut self, source: Source) {
        self.open = Some(source);
        (self.next_hns, self.lost_frames, self.gap) = (None, 0, false);
        self.closed = false;
        let channels = channels(source);
        self.tell(Event::Open { channels });
    }

    /// The source is lost, or couldn't be opened, and its worker isn't heard any more.
    pub fn closed(&mut self, why: String) {
        self.worker += 1;
        (self.open, self.next_hns) = (None, None);
        self.refused(why);
    }

    /// Nothing is being recorded.
    fn refused(&mut self, why: String) {
        if !mem::replace(&mut self.closed, true) {
            self.tell(Event::Closed { why });
        }
    }

    /// Whether sound has come since the last `Open`, and no `Closed`.
    pub fn recording(&self) -> bool {
        self.next_hns.is_some()
    }

    fn tell(&mut self, state: Event) {
        self.waiting.push_back(state);
        self.flush();
    }

    /// Sends every `Open` and `Closed` that still waits, as far as there is room.
    pub fn flush(&mut self) {
        while let Some(state) = self.waiting.pop_front() {
            if let Some(state) = self.try_send(state) {
                self.waiting.push_front(state);
                return;
            }
        }
    }

    fn packet(&mut self, mut packet: Packet) {
        self.flush();
        self.correct_time(&mut packet);
        self.gap |= self.gap_before(&packet);
        let event = Event::Packet {
            ts_hns: packet.ts_hns,
            data: packet.data,
            discontinuity: self.gap,
            timestamp_error: packet.timestamp_error,
            lost_frames: self.lost_frames,
        };
        // Never before an `Open` that still waits, even if there is room by now.
        if self.waiting.is_empty() && self.try_send(event).is_none() {
            (self.lost_frames, self.gap) = (0, false);
        } else {
            self.lost_frames = self.lost_frames.saturating_add(packet.frames);
        }
    }

    /// Gives a microphone's packet our own time if its first one had a wrong time (cookbook §6.4).
    /// The first one decides for all of the recording, as in Chromium.
    fn correct_time(&mut self, packet: &mut Packet) {
        if self.next_hns.is_none() {
            let off = packet.ts_hns.abs_diff(packet.read_hns);
            self.own_times = self.open == Some(Source::Microphone) && off > WRONG_HNS;
        }
        if self.own_times {
            packet.ts_hns = packet.read_hns - length_hns(packet.frames);
            packet.timestamp_error = false;
        }
    }

    /// Whether Windows lost sound before `packet`.
    ///
    /// It flags that for a microphone, whose times jitter. It flags nothing for a game's sound: a
    /// reader that is late finds the newest 30 ms and no word about the rest, whatever buffer it
    /// asked for. Only the times show the hole, and they are exact: 10.0 ms from packet to packet
    /// (both measured on CI's runner, build 26100, 2026-12-26; with a sound device [Unverified]).
    /// Unflagged, a hole below 50 ms would leave the sound that late for most of a minute
    /// (`kairo_core::aligner`).
    fn gap_before(&mut self, packet: &Packet) -> bool {
        let length = length_hns(packet.frames);
        let expected = self.next_hns;
        let start = match expected {
            Some(expected) if packet.timestamp_error => expected,
            _ => packet.ts_hns,
        };
        self.next_hns = Some(start.saturating_add(length));
        // The first one: nothing is before it, whatever its flag says.
        let Some(expected) = expected else {
            return false;
        };
        let exact = matches!(self.open, Some(Source::Game { .. }));
        let step = start.abs_diff(expected);
        packet.discontinuity || (exact && step > length.unsigned_abs() / 2)
    }

    /// Sends `event`, or gives it back if there is no room.
    fn try_send(&mut self, event: Event) -> Option<Event> {
        match self.to.as_ref()?.try_send(event) {
            Ok(()) => None,
            Err(TrySendError::Full(event)) => Some(event),
            Err(TrySendError::Disconnected(_)) => {
                self.to = None;
                None
            }
        }
    }
}

/// The outbox, also if a thread that held it panicked: every change to it is whole.
pub fn lock(out: &Mutex<Outbox>) -> MutexGuard<'_, Outbox> {
    out.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A worker's line to the receiver. Every call fails with [`End::NotWanted`] once nobody wants that
/// worker any more. It is a sign of life too, with one exception ([`Line::go_on`]).
pub struct Line {
    pub number: u32,
    pub out: Arc<Mutex<Outbox>>,
}

impl Line {
    /// Whether to go on. To be asked before every step that starts something.
    ///
    /// Only sound is a sign of life from a microphone that is open: it always sends some, and one
    /// that stops without an error is lost. A game's recording may have nothing to send.
    pub fn go_on(&self) -> Result<(), End> {
        let mut out = self.wanted()?;
        out.alive |= out.open != Some(Source::Microphone);
        Ok(())
    }

    /// `source` is being recorded now.
    pub fn open(&self, source: Source) -> Result<(), End> {
        self.say(|out| out.open(source))
    }

    /// The source isn't recorded as things are, and says why. The worker stays and waits for a
    /// change.
    pub fn refused(&self, why: &str) -> Result<(), End> {
        self.say(|out| out.refused(why.to_owned()))
    }

    /// Sends a packet, or drops and counts it.
    pub fn packet(&self, packet: Packet) -> Result<(), End> {
        self.say(|out| out.packet(packet))
    }

    fn say(&self, what: impl FnOnce(&mut Outbox)) -> Result<(), End> {
        let mut out = self.wanted()?;
        out.alive = true;
        what(&mut out);
        Ok(())
    }

    fn wanted(&self) -> Result<MutexGuard<'_, Outbox>, End> {
        let out = lock(&self.out);
        if out.worker != self.number || out.to.is_none() {
            return Err(End::NotWanted);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, sync_channel};

    use super::*;

    const GAME: Source = Source::Game { pid: 1 };

    /// An open source, and a receiver with room for `room` events.
    fn opened(source: Source, room: usize) -> (Outbox, Receiver<Event>) {
        let (to, from) = sync_channel(room);
        let mut out = Outbox::new(to);
        out.open(source);
        (out, from)
    }

    /// 10 ms of sound at `ms`, sent. Windows' flags are `discontinuity` and `timestamp_error`.
    fn send(out: &mut Outbox, ms: f64, flags: (bool, bool)) {
        send_late(out, ms, ms + 20.0, flags);
    }

    /// The same, read at `read_ms`.
    fn send_late(out: &mut Outbox, ms: f64, read_ms: f64, flags: (bool, bool)) {
        let (discontinuity, timestamp_error) = flags;
        out.packet(Packet {
            ts_hns: (ms * 10_000.0) as i64,
            read_hns: (read_ms * 10_000.0) as i64,
            frames: 480,
            data: vec![0.5; 960],
            discontinuity,
            timestamp_error,
        });
    }

    /// The next event in short: a packet as its time in ms, its flags and what was lost before it.
    fn next(from: &Receiver<Event>) -> String {
        match from.try_recv() {
            Ok(Event::Open { channels }) => format!("open {channels}"),
            Ok(Event::Closed { why }) => format!("closed: {why}"),
            Ok(Event::Packet {
                ts_hns,
                discontinuity,
                timestamp_error,
                lost_frames,
                ..
            }) => {
                let gap = if discontinuity { " gap" } else { "" };
                let wrong = if timestamp_error { " wrong" } else { "" };
                format!("{}{wrong}{gap} lost {lost_frames}", ts_hns / 10_000)
            }
            Err(_) => "nothing".into(),
        }
    }

    #[test]
    fn a_full_channel_drops_packets_and_the_next_one_counts_them() {
        let (mut out, from) = opened(GAME, 2);
        send(&mut out, 0.0, (false, false));
        send(&mut out, 10.0, (true, false)); // Windows lost something here, and there is no room
        send(&mut out, 20.0, (false, false));
        assert_eq!([next(&from), next(&from)], ["open 2", "0 lost 0"]);
        send(&mut out, 30.0, (false, false));
        send(&mut out, 40.0, (false, false));
        assert_eq!(next(&from), "30 gap lost 960");
        assert_eq!([next(&from), next(&from)], ["40 lost 0", "nothing"]);
    }

    #[test]
    fn every_open_and_closed_arrives_in_order_however_full_the_channel_is() {
        let (mut out, from) = opened(GAME, 1);
        send(&mut out, 0.0, (false, false));
        out.closed("gone".into());
        out.closed("still gone".into());
        out.open(Source::Microphone);
        send(&mut out, 500.0, (false, false));
        let mut seen = vec![next(&from)];
        for (ms, gap) in [(510.0, true), (520.0, false), (530.0, false)] {
            // As the packets come, or as the keeper looks.
            send(&mut out, ms, (gap, false));
            seen.push(next(&from));
        }
        out.flush();
        // A packet never overtakes the `Open` before it, and what was lost before that isn't its.
        let expected = ["open 2", "closed: gone", "open 1", "530 gap lost 1440"];
        assert_eq!(seen, expected);
    }

    #[test]
    fn a_hole_in_the_times_of_a_games_sound_is_a_gap() {
        let (mut out, from) = opened(GAME, 20);
        next(&from);
        let fine = (false, false);
        // The first one's flag means nothing. 4 ms off is jitter, 30 ms are three lost packets. A
        // time that can't be trusted isn't looked at, and the next one is compared as if it was
        // right.
        let packets = [
            (0.0, (true, false), "0 lost 0"),
            (10.0, fine, "10 lost 0"),
            (24.0, fine, "24 lost 0"),
            (64.0, fine, "64 gap lost 0"),
            (74.0, fine, "74 lost 0"),
            (900.0, (false, true), "900 wrong lost 0"),
            (94.0, fine, "94 lost 0"),
            (84.0, fine, "84 gap lost 0"),
        ];
        for (ms, flags, expected) in packets {
            send(&mut out, ms, flags);
            assert_eq!(next(&from), expected);
        }
    }

    #[test]
    fn a_microphones_gaps_are_the_ones_windows_flags() {
        let (mut out, from) = opened(Source::Microphone, 20);
        next(&from);
        for (ms, flag) in [(0.0, false), (10.0, false), (40.0, false), (50.0, true)] {
            send(&mut out, ms, (flag, false));
        }
        let seen: Vec<String> = (0..4).map(|_| next(&from)).collect();
        assert_eq!(
            seen,
            ["0 lost 0", "10 lost 0", "40 lost 0", "50 gap lost 0"]
        );
    }

    #[test]
    fn a_microphone_with_wrong_times_gets_ours_for_that_recording() {
        for (off, seen) in [
            (-2_000.0, ["500 lost 0", "510 lost 0", "520 gap lost 0"]),
            (170.0, ["500 lost 0", "510 lost 0", "520 gap lost 0"]),
            // Read when they are 90 and 130 ms old. These keep Windows' times and its flag.
            (-80.0, ["420 lost 0", "430 wrong lost 0", "440 gap lost 0"]),
            (-120.0, ["380 lost 0", "390 wrong lost 0", "400 gap lost 0"]),
        ] {
            let (mut out, from) = opened(Source::Microphone, 20);
            next(&from);
            for (n, flags) in [(false, false), (false, true), (true, false)]
                .iter()
                .enumerate()
            {
                let arrived = 510.0 + 10.0 * n as f64;
                send_late(&mut out, arrived - 10.0 + off, arrived, *flags);
            }
            assert_eq!([(); 3].map(|()| next(&from)), seen, "{off} ms off");
        }
        // A game's times are always Windows'. A recording's first packet decides for all of it, and
        // the next recording is judged anew.
        let (mut out, from) = opened(GAME, 20);
        send_late(&mut out, 0.0, 5_000.0, (false, false));
        out.open(Source::Microphone);
        send_late(&mut out, 0.0, 5_010.0, (false, false));
        send_late(&mut out, 5_010.0, 5_030.0, (false, false));
        out.open(Source::Microphone);
        send(&mut out, 6_000.0, (false, false));
        let seen = [(); 7].map(|()| next(&from));
        assert_eq!(seen[..3], ["open 2", "0 lost 0", "open 1"]);
        assert_eq!(seen[3..5], ["5000 lost 0", "5020 lost 0"]);
        assert_eq!(seen[5..], ["open 1", "6000 lost 0"]);
    }

    #[test]
    fn a_lost_source_is_not_recorded_any_more_and_its_worker_not_heard() {
        let (out, from) = opened(Source::Microphone, 20);
        let out = Arc::new(Mutex::new(out));
        let line = |number| Line {
            number,
            out: Arc::clone(&out),
        };
        assert!(!lock(&out).recording(), "no sound has come yet");
        send(&mut lock(&out), 0.0, (false, false));
        assert!(lock(&out).recording());
        lock(&out).closed("gone".into());
        assert!(!lock(&out).recording());
        assert_eq!(line(0).go_on(), Err(End::NotWanted));
        assert_eq!(line(0).refused("too late"), Err(End::NotWanted));
        assert_eq!(line(1).refused("a second reason"), Ok(()));
        let seen = [(); 4].map(|()| next(&from));
        assert_eq!(seen, ["open 1", "0 lost 0", "closed: gone", "nothing"]);
    }

    #[test]
    fn a_microphone_is_the_mean_of_its_first_two_channels() {
        assert_eq!(mono(&[0.5, -0.25], 1), [0.5, -0.25]);
        assert_eq!(mono(&[0.5, 0.25, -1.0, 0.0], 2), [0.375, -0.5]);
        let four = [0.5, 0.0, 9.0, 9.0, 0.0, 0.5, 9.0, 9.0];
        assert_eq!(mono(&four, 4), [0.25, 0.25]);
    }

    #[test]
    fn silence_is_zeros_whatever_the_buffer_holds() {
        let bytes: Vec<u8> = [0.25_f32, -1.0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(samples(&bytes, false), [0.25, -1.0]);
        assert_eq!(samples(&bytes, true), [0.0, 0.0]);
    }
}
