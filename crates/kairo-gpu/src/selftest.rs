// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether this card can draw into an NV12 texture. A driver can say so and still be wrong
//! (docs/research/15-implementation-cookbook.md §3.5), so this draws a small picture and looks at
//! what arrived. Where it says no, the converter draws into memory.

#![cfg(windows)]
#![allow(unsafe_code)]

use windows::Win32::Graphics::Direct3D11::{
    D3D11_FORMAT_SUPPORT_RENDER_TARGET, D3D11_FORMAT_SUPPORT_TEXTURE2D, D3D11_TEXTURE2D_DESC,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};

use crate::convert::{Draws, For, read, texture};
use crate::lock::GpuLock;
use crate::nv12::Nv12;
use crate::{Gpu, Shape};

/// The picture is four squares of this many pixels a side: two above, two below.
const SQUARE: usize = 32;

/// Each square's blue, green and red, and the Y, U and V it has to become: BT.709 in limited range,
/// rounded (nv12.hlsl has the formulas).
const SQUARES: [([u8; 3], [u8; 3]); 4] = [
    ([0, 0, 255], [63, 102, 240]),
    ([0, 255, 0], [173, 42, 26]),
    ([255, 0, 0], [32, 240, 118]),
    ([255, 255, 255], [235, 128, 128]),
];

/// Whether this card and its driver can draw into an NV12 texture, alone and as part of an array:
/// it draws a small picture and reads it back. An error is something else that went wrong, such as
/// a lost device. It compiles the shaders for itself, so it takes as long as `Converter::new`.
pub fn nv12_works(gpu: &Gpu, lock: &GpuLock) -> Result<bool, String> {
    let side = 2 * SQUARE as u32;
    // Every card can do these two, so what goes wrong here is an error.
    let mut draws = Draws::new(gpu, (side, side))?;
    let bgra = For::Converting(&squares());
    let picture = texture(gpu, DXGI_FORMAT_B8G8R8A8_UNORM, (side, side), 1, bgra)?;
    // From here on it means that the card can't.
    let mut right = |slices| arrives(gpu, lock, &mut draws, &picture, slices) == Ok(true);
    let works = is_offered(gpu) && right(1) && right(2);
    match gpu.lost() {
        Some(why) => Err(format!("the graphics device is lost: {why}")),
        None => Ok(works),
    }
}

/// Whether the driver says that it can.
fn is_offered(gpu: &Gpu) -> bool {
    let needed = D3D11_FORMAT_SUPPORT_TEXTURE2D.0 | D3D11_FORMAT_SUPPORT_RENDER_TARGET.0;
    // SAFETY: `gpu` keeps the device alive, and the call only reads.
    let offered = unsafe { gpu.device().CheckFormatSupport(DXGI_FORMAT_NV12) };
    offered.is_ok_and(|offered| offered & needed as u32 == needed as u32)
}

/// Converts `picture` into the last of `slices` slices, and looks whether it is there.
fn arrives(
    gpu: &Gpu,
    lock: &GpuLock,
    draws: &mut Draws,
    picture: &ID3D11Texture2D,
    slices: u32,
) -> Result<bool, String> {
    let side = 2 * SQUARE as u32;
    let shape = Shape {
        width: side,
        height: side,
        hdr: false,
    };
    let target = texture(gpu, DXGI_FORMAT_NV12, (side, side), slices, For::Drawing)?;
    let slice = slices - 1;
    let to = Nv12::Texture {
        texture: &target,
        slice,
    };
    draws.convert(lock, picture, shape, to)?;
    let mut right = false;
    read_nv12(gpu, &target, slice, |bytes, pitch| {
        right = is_right(bytes, pitch)
    })?;
    Ok(right)
}

/// Gives `take` one slice of an NV12 texture: the rows of Y and then those of U and V, and how many
/// bytes apart they start.
pub(crate) fn read_nv12(
    gpu: &Gpu,
    picture: &ID3D11Texture2D,
    slice: u32,
    take: impl FnOnce(&[u8], usize),
) -> Result<(), String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: writes the texture's description into a local.
    unsafe { picture.GetDesc(&mut desc) };
    let size = (desc.Width, desc.Height);
    let readable = texture(gpu, DXGI_FORMAT_NV12, size, 1, For::Reading)?;
    // SAFETY: one whole slice into a texture of the same size, format and device. Direct3D ignores
    // a slice that isn't there.
    unsafe {
        gpu.context()
            .CopySubresourceRegion(&readable, 0, 0, 0, 0, picture, slice, None);
        gpu.context().Flush();
    }
    read(gpu, &readable, take)
}

/// The picture, as BGRA.
fn squares() -> Vec<u8> {
    let pixel = |at: usize| {
        let (x, y) = (at % (2 * SQUARE), at / (2 * SQUARE));
        let [b, g, r] = SQUARES[square(x, y)].0;
        [b, g, r, 255]
    };
    (0..4 * SQUARE * SQUARE).flat_map(pixel).collect()
}

/// Which square a pixel is in.
fn square(x: usize, y: usize) -> usize {
    x / SQUARE + 2 * (y / SQUARE)
}

/// Whether these rows of NV12 are the squares, to one code.
fn is_right(bytes: &[u8], pitch: usize) -> bool {
    let near = |code: u8, wanted: u8| code.abs_diff(wanted) <= 1;
    let side = 2 * SQUARE;
    let mut all = (0..side).flat_map(|y| (0..side).map(move |x| (x, y)));
    all.all(|(x, y)| {
        let [luma, u, v] = SQUARES[square(x, y)].1;
        let row = (side + y / 2) * pitch + x / 2 * 2;
        // The first U and V of the squares on the right have some of the left ones in them.
        let mixed = x / 2 == SQUARE / 2;
        let colour = mixed || near(bytes[row], u) && near(bytes[row + 1], v);
        near(bytes[y * pitch + x], luma) && colour
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows' software renderer can. That a real card can, only the PC shows.
    #[test]
    fn the_software_renderer_draws_into_nv12() {
        let gpu = Gpu::software().unwrap();
        assert_eq!(nv12_works(&gpu, &GpuLock::new()), Ok(true));
    }

    #[test]
    fn a_picture_with_one_wrong_code_is_not_right() {
        let (side, pitch) = (2 * SQUARE, 2 * SQUARE + 10);
        let mut rows = vec![0; pitch * side * 3 / 2];
        for y in 0..side {
            for x in 0..side {
                let [luma, u, v] = SQUARES[square(x, y)].1;
                rows[y * pitch + x] = luma;
                let uv = (side + y / 2) * pitch + x / 2 * 2;
                rows[uv..uv + 2].copy_from_slice(&[u, v]);
            }
        }
        assert!(is_right(&rows, pitch));
        // The last Y, the first U, the last V, and a slice nobody drew into.
        for at in [
            pitch * (side - 1) + side - 1,
            pitch * side,
            pitch * (side * 3 / 2 - 1) + side - 1,
        ] {
            let mut wrong = rows.clone();
            wrong[at] = wrong[at].wrapping_add(2);
            assert!(!is_right(&wrong, pitch), "byte {at}");
        }
        assert!(!is_right(&vec![0; rows.len()], pitch));
    }
}
