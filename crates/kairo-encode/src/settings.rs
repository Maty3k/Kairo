// SPDX-License-Identifier: GPL-3.0-or-later
//! What the picture's encoder is asked for.

use kairo_core::timeline::FrameRate;

/// Which encoder makes the H.264.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// AMD's, on the graphics card (`h264_amf`).
    Amf,
    /// Windows' own (`h264_mf`): the card's through Windows with [`Frames::Textures`], the one in
    /// software with [`Frames::Memory`].
    MediaFoundation,
}

/// Where the pictures are when the encoder gets them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frames {
    /// In NV12 textures, which never leave the graphics card.
    Textures,
    /// In memory, read back from the card.
    Memory,
}

/// The settings of one encoder session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSettings {
    /// The encoder.
    pub encoder: Encoder,
    /// Where its pictures are.
    pub frames: Frames,
    /// The picture's width and height, both even.
    pub size: (u32, u32),
    /// Pictures a second, all the same length. A keyframe comes every second.
    pub rate: FrameRate,
    /// The bits a second to aim for.
    pub bit_rate: u32,
    /// The most bits a second.
    pub peak: u32,
}
