// SPDX-License-Identifier: GPL-3.0-or-later
//! The saver's steps with FFmpeg's MP4 writer.

use std::path::Path;

use kairo_encode::aac::AacEncoder;
use kairo_encode::mux::{Track, write_clip};
use kairo_encode::packet::{Packet, Params};

use super::{Steps, platform};
use crate::sound::{SoundTrack, TRACKS};
use crate::store::Clip;

pub(super) struct Real {
    /// How the sound tracks are encoded.
    sound: Vec<Params>,
}

impl Real {
    pub(super) fn new() -> Result<Real, String> {
        let encoder = |track: &SoundTrack| AacEncoder::new(track.channels, track.bit_rate);
        let params = |track| Ok(encoder(track)?.params());
        let sound = TRACKS.iter().map(params).collect::<Result<_, String>>()?;
        Ok(Real { sound })
    }
}

impl Steps<Packet, Params> for Real {
    fn begin(&self) {
        platform::below_normal();
    }

    fn write(&self, file: &Path, clip: &Clip<Packet, Params>) -> Result<(), String> {
        let picture = Track {
            title: "Video",
            params: &clip.params,
        };
        let sound = TRACKS.iter().zip(&self.sound).map(|(track, params)| Track {
            title: track.title,
            params,
        });
        let tracks: Vec<Track<'_>> = std::iter::once(picture).chain(sound).collect();
        let tag = concat!("Kairo ", env!("CARGO_PKG_VERSION"));
        write_clip(file, &tracks, &clip.packets, tag)
    }
}
