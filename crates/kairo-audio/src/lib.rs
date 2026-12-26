// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-audio`: the game's sound and the microphone, as packets with times (docs/milestones/M3.md,
//! PR 6; docs/research/15-implementation-cookbook.md §6). Windows records what one program and those
//! it started play (WASAPI's process loopback), without anything inside that program (CLAUDE.md,
//! rule 1). `kairo-engine` turns the packets into the clip's tracks.
//!
//! `unsafe` only in the Windows-only `capture`, with a `// SAFETY:` comment on every block. Off
//! Windows only the types here are left.

#![deny(unsafe_code)]

pub mod capture;

/// What to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// What a program and the programs it started play, in stereo.
    Game {
        /// Its process id.
        pid: u32,
    },
    /// Windows' default microphone.
    Microphone,
}

/// What comes from a source, in this order: `Open`, its packets, `Closed`, and again from the
/// start when it is back. It goes on trying by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// It records now.
    Open {
        /// The channels of every packet that follows, up to the next `Open`.
        channels: usize,
    },
    /// Sound, as WASAPI gave it.
    Packet {
        /// When its first sample was recorded: QPC time in 100 ns.
        ts_hns: i64,
        /// Its samples at 48 kHz, the channels in turns.
        data: Vec<f32>,
        /// WASAPI's flag: something is missing before it.
        discontinuity: bool,
        /// WASAPI's flag: `ts_hns` can't be trusted.
        timestamp_error: bool,
        /// Frames that were thrown away before it, because nobody took the events.
        lost_frames: u32,
    },
    /// It records nothing now.
    Closed {
        /// Why. It names no device.
        why: String,
    },
}
