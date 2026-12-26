// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound: from the game and the microphone to three AAC tracks (docs/milestones/M3.md, PR 9).
//!
//! `Sound` is a thread that works 200 ms behind the clock, 10 ms of sound at a time. It puts each
//! packet in its place on the timeline (`kairo_core::aligner`), mixes (`kairo_core::mix`), and
//! gives the tracks' packets to the store.
//!
//! **One grid.** Every track is cut into blocks of 1,024 samples that are counted from sample 0,
//! whatever starts late, stops or comes back. So a sound is at the same moment on its own track
//! and in the mix.
//!
//! **Silent or missing.** A clip says which tracks lack sound (`missingSound` in the contract). A
//! game that is only quiet must not end up there, so this is where the line is:
//!
//! - *Silent* is a source that is open, whether it sends silence or nothing at all. Its track gets
//!   packets of silence. So does a source that hangs, until its `Closed` comes after up to 3 s.
//! - *Missing* is a source that is closed or on hold, and what was lost because this thread got no
//!   turn for more than a second. The track gets no packets for that time. The replay ring puts
//!   silence there and counts it (`kairo_core::cut::Snapshot::filled`).
//!
//! The mix is missing only where both sources are. A packet that is missing only in part is there.
//! A microphone that never was gives no packet at all.
//!
//! **Hold and sleep.** On hold the sources go on running, and what they record is dropped before it
//! is mixed. The clock says what is on hold, not this thread's turns: if the PC sleeps, hours lie
//! between two of them. This thread then mixes the last second at most, and goes on where the clock
//! is.
//!
//! **Cost.** A second of sound takes 8 to 10 ms of one core if it is silent, and 40 to 60 ms if it
//! is noise. Of these, 3 to 6 ms are the mixing and the rest is FFmpeg's encoder (GitHub's machine,
//! release build, 2026-12-26). The thread keeps up at normal priority: with four busy threads on
//! every core it was 0.6 s behind the clock, and it loses sound from 1.2 s on.

use kairo_core::aligner::AlignerStats;
use kairo_rpc::Track;

#[cfg(any(windows, test))]
mod mixing;
#[cfg(test)]
mod tests;
mod thread;

#[cfg(windows)]
pub use thread::Sound;

/// How one of the clip's sound tracks is encoded, and what the file calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundTrack {
    /// Its name in the contract.
    pub track: Track,
    /// Its title in the file.
    pub title: &'static str,
    /// Its channels.
    pub channels: usize,
    /// Bits a second.
    pub bit_rate: u32,
}

/// The clip's sound tracks, in the order of `Store::sound` and of the file (docs/PLAN.md §2.3).
pub const TRACKS: [SoundTrack; 3] = [
    SoundTrack {
        track: Track::Mix,
        title: "Mix",
        channels: 2,
        bit_rate: 160_000,
    },
    SoundTrack {
        track: Track::Game,
        title: "Game",
        channels: 2,
        bit_rate: 160_000,
    },
    SoundTrack {
        track: Track::Mic,
        title: "Mic",
        channels: 1,
        bit_rate: 128_000,
    },
];

/// What the sound tells. It goes on by itself after all of them but the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// This source is recorded now.
    Open(Track),
    /// This source isn't recorded now, and why. It comes back with `Open`.
    Closed(Track, String),
    /// This track couldn't be encoded, and why. It is missing until a new encoder works, which is
    /// tried every second. Failures in a row are told once.
    Failed(Track, String),
    /// The thread broke down. There will be no more sound.
    Ended(String),
}

/// What the sound has done so far. Nothing in it says how loud anything was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// How the game's packets fitted on the timeline.
    pub game: AlignerStats,
    /// How the microphone's did.
    pub mic: AlignerStats,
    /// Packets that couldn't be used: not a whole number of frames, or none.
    pub unusable: u64,
    /// Frames the sources threw away because their channel was full.
    pub lost: u64,
    /// The sample up to which the sources are mixed. It follows the clock 200 ms behind, on hold
    /// too.
    pub mixed: i64,
    /// Samples left out because the thread got no turn for more than a second, or the PC slept.
    pub skipped: i64,
    /// Blocks of 1,024 samples encoded for each of the [`TRACKS`].
    pub blocks: [u64; 3],
    /// How often an encoder failed.
    pub failures: u64,
}
