// SPDX-License-Identifier: GPL-3.0-or-later
//! What the recorder's parts give each other (docs/milestones/M3.md, "Interfaces"). Tests bring
//! their own pictures and sound through [`Sources`].
//!
//! - **One clock.** Every time is QPC in 100 ns, as `kairo_window::platform::now_hns` gives it.
//!   Tick 0 of the picture and sample 0 of the sound are the same moment
//!   (`kairo_core::timeline`).
//! - **An epoch** is one session of the picture's encoder. Its parameters exist only after its
//!   first packet.

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use kairo_audio::Event;
use kairo_capture::capture::{Received, Source};
use kairo_capture::report::Ended;
use kairo_encode::packet::{Params, Pkt};
use kairo_encode::settings::VideoSettings;
use kairo_gpu::{Gpu, Shape};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// Where the encoders' threads put their packets.
pub trait Store: Send + Sync {
    /// The epoch's parameters, before its first picture.
    fn begin(&self, epoch: u32, params: Params);

    /// A picture. Its time counts ticks.
    fn picture(&self, epoch: u32, packet: Pkt);

    /// 1,024 samples of a track: 0 is the mix, 1 the game, 2 the microphone. Its time counts
    /// samples.
    fn sound(&self, track: usize, packet: Pkt);
}

/// Where the pictures come from: `kairo-capture`'s [`Source`], or a test's own.
pub trait Pictures {
    /// Waits for the next picture until QPC time `until_hns`; `None` if none came. It is copied
    /// into a slot that `held` doesn't name.
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended>;

    /// The texture of a slot that [`Pictures::next`] gave, for as long as `held` names it.
    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D>;

    /// The last picture's size and format.
    fn shape(&self) -> Shape;
}

impl Pictures for Source {
    fn next(
        &mut self,
        until_hns: i64,
        held: &dyn Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        Source::next(self, until_hns, held)
    }

    fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        Source::texture(self, slot)
    }

    fn shape(&self) -> Shape {
        Source::shape(self)
    }
}

/// Starts the pictures, on the video thread. It is called again after a pause or a lost card.
pub type OpenPictures = Box<dyn FnMut(&Gpu) -> Result<Box<dyn Pictures>, Ended> + Send>;

/// Everything that is recorded.
pub struct Sources {
    /// The picture.
    pub pictures: OpenPictures,
    /// The game's sound.
    pub game: Receiver<Event>,
    /// The microphone.
    pub mic: Receiver<Event>,
}

/// How to record it.
pub struct Settings {
    /// The graphics card.
    pub gpu: Gpu,
    /// The picture's encoder.
    pub video: VideoSettings,
    /// The longest clip that can be saved.
    pub keep_seconds: u32,
    /// The folder for the clips.
    pub folder: PathBuf,
}
