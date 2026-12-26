// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a converted picture goes.

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// A place for one NV12 picture: a plane of Y, then a plane of half the size with U and V in turns.
/// The converter fills it, and `kairo-encode`'s frames give it.
pub enum Nv12<'a> {
    /// On the card.
    Texture {
        /// An NV12 texture that can be drawn into.
        texture: &'a ID3D11Texture2D,
        /// Which picture of the texture's array.
        slice: u32,
    },
    /// In memory, for a card or an encoder that can't take the texture.
    Memory {
        /// The plane of Y.
        y: &'a mut [u8],
        /// The bytes from one of its rows to the next.
        y_stride: usize,
        /// The plane of U and V.
        uv: &'a mut [u8],
        /// The bytes from one of its rows to the next.
        uv_stride: usize,
    },
}
