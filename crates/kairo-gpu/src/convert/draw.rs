// SPDX-License-Identifier: GPL-3.0-or-later
//! The converter's draws with Direct3D 11 (docs/research/15-implementation-cookbook.md §3.1, §3.2
//! and §3.5).

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile,
};
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob, ID3DInclude,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_RTV_DIMENSION_TEXTURE2DARRAY, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_ARRAY_RTV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING,
    D3D11_VIEWPORT, ID3D11Buffer, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAS_STILL_DRAWING, IDXGIDevice2};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCSTR, s};

use super::plain::{Kept, MAX_SIDE, Place, copy_rows, fit, has_room};
use crate::lock::GpuLock;
use crate::nv12::Nv12;
use crate::{Gpu, Shape};

/// The shaders, built into the program.
const SHADERS: &str = include_str!("../nv12.hlsl");

/// The shaders' names in [`SHADERS`], and what each is compiled for: Direct3D's feature level 11.0,
/// which every device of [`Gpu`] has.
const COVER: (PCSTR, PCSTR) = (s!("cover"), s!("vs_5_0"));
const LUMA: (PCSTR, PCSTR) = (s!("luma"), s!("ps_5_0"));
const CHROMA: (PCSTR, PCSTR) = (s!("chroma"), s!("ps_5_0"));

/// How long the card may take for a picture that is read back. Windows resets a card that hangs
/// after 2 s (Microsoft, "Timeout detection and recovery"), and the read then fails sooner.
const READ_LIMIT: Duration = Duration::from_secs(5);

/// For how many pictures the view of a captured texture is kept without being used. It keeps the
/// whole texture in memory, 15 MB for 2560x1440, and a window that is being resized comes in a new
/// one with almost every picture. The capture has 5 of one size: `kairo_core::pacer::SLOTS_NEEDED`.
const KEEP_CAPTURED: u64 = 5;
/// The same for a target, two seconds at 60 a second: FFmpeg's pool has a fixed number of them, and
/// gives out some only rarely. And for a picture's place, which is tiny.
const KEEP: u64 = 120;

/// Turns captured pictures into NV12 pictures of one size.
pub struct Converter {
    draws: Draws,
    lock: Arc<GpuLock>,
}

impl Converter {
    /// A converter whose pictures have `out` pixels, both even. It compiles its shaders, which
    /// takes 40 ms on GitHub's machine [CI, 2026-12-26]: longer than two pictures at 60 a second,
    /// so it is made before they come.
    pub fn new(gpu: &Gpu, lock: &Arc<GpuLock>, out: (u32, u32)) -> Result<Converter, String> {
        Ok(Converter {
            draws: Draws::new(gpu, out)?,
            lock: Arc::clone(lock),
        })
    }

    /// Converts `picture`, a texture of `kairo-capture`'s. `shape` is the one it came with: after a
    /// window was resized, an older picture still has the old one. Another shape than last time
    /// costs a few small objects.
    ///
    /// **Into a texture,** this only gives the card its work and comes back. Whatever uses the
    /// texture later through the same context gets the finished picture.
    ///
    /// **Into memory,** this thread sleeps until the card has drawn the picture and copied it out,
    /// so the time depends on how busy the card is. Meanwhile it holds neither the lock nor the
    /// device's own one, so the capture and FFmpeg go on. Then the processor copies the rows, 3 MB
    /// for 1920x1080. With Windows' software renderer on GitHub's machine, a picture of 1280x720
    /// takes 4 ms in all if it isn't scaled, and one from 2560x1440 to 1920x1080 50 to 60
    /// [CI, 2026-12-26]. How long a real card takes beside a game is [Unverified].
    pub fn convert(
        &mut self,
        picture: &ID3D11Texture2D,
        shape: Shape,
        to: Nv12<'_>,
    ) -> Result<(), String> {
        self.draws.convert(&self.lock, picture, shape, to)
    }
}

/// The converter without a lock of its own: the self-test only borrows one.
pub(crate) struct Draws {
    gpu: Gpu,
    out: (u32, u32),
    recorder: Recorder,
    /// Where pictures of a size go in the output.
    places: Kept<(u32, u32), ID3D11Buffer>,
    /// By the texture's address. The view keeps the texture, so while it is here, no other
    /// texture can get the address.
    pictures: Kept<usize, ID3D11ShaderResourceView>,
    /// By the texture's address and the slice.
    targets: Kept<(usize, u32), Planes>,
    /// Made for the first picture that goes into memory.
    memory: Option<Memory>,
}

impl Draws {
    pub(crate) fn new(gpu: &Gpu, out: (u32, u32)) -> Result<Draws, String> {
        let fine = |side: u32| side.is_multiple_of(2) && (2..=MAX_SIDE).contains(&side);
        if !fine(out.0) || !fine(out.1) {
            return Err(format!("no NV12 picture can have {} pixels", size(out)));
        }
        Ok(Draws {
            gpu: gpu.clone(),
            out,
            recorder: Recorder::new(gpu)?,
            places: Kept::new(KEEP),
            pictures: Kept::new(KEEP_CAPTURED),
            targets: Kept::new(KEEP),
            memory: None,
        })
    }

    pub(crate) fn convert(
        &mut self,
        lock: &GpuLock,
        picture: &ID3D11Texture2D,
        shape: Shape,
        to: Nv12<'_>,
    ) -> Result<(), String> {
        let done = self.try_convert(lock, picture, shape, to);
        // Draws on a lost device do nothing and say nothing.
        match self.gpu.lost() {
            Some(why) => Err(format!("the graphics device is lost: {why}")),
            None => done,
        }
    }

    fn try_convert(
        &mut self,
        lock: &GpuLock,
        picture: &ID3D11Texture2D,
        shape: Shape,
        to: Nv12<'_>,
    ) -> Result<(), String> {
        // PR 15 turns such a picture into an SDR one of the same size first. The rest stays.
        if shape.hdr {
            return Err("an HDR picture can't be converted yet".to_owned());
        }
        let captured = (shape.width, shape.height);
        if !is_ours(&self.gpu, picture, DXGI_FORMAT_B8G8R8A8_UNORM, captured) {
            let size = size(captured);
            return Err(format!(
                "the captured picture isn't {size} pixels of BGRA on this device"
            ));
        }
        let (gpu, out) = (&self.gpu, self.out);
        let view = self
            .pictures
            .get(picture.as_raw() as usize, || shown(gpu, picture))?;
        let place = self
            .places
            .get(captured, || constants(gpu, fit(captured, out)))?;
        match to {
            Nv12::Texture { texture, slice } => {
                let of = (texture.as_raw() as usize, slice);
                let planes = self.targets.get(of, || planes(gpu, texture, slice, out))?;
                self.recorder.draw(view, place, planes, out);
                self.recorder.send(gpu, lock)
            }
            Nv12::Memory {
                y,
                y_stride,
                uv,
                uv_stride,
            } => {
                let (width, rows) = (out.0 as usize, out.1 as usize);
                if !has_room(y.len(), y_stride, width, rows)
                    || !has_room(uv.len(), uv_stride, width, rows / 2)
                {
                    let size = size(out);
                    return Err(format!("the memory has no room for {size} pixels of NV12"));
                }
                let memory = match &self.memory {
                    Some(memory) => memory,
                    None => self.memory.insert(Memory::new(gpu, out)?),
                };
                self.recorder.draw(view, place, &memory.planes, out);
                self.recorder.copy(memory);
                self.recorder.send(gpu, lock)?;
                let [luma, chroma] = &memory.readable;
                read(gpu, luma, |from, pitch| {
                    copy_rows(from, pitch, y, y_stride, width)
                })?;
                read(gpu, chroma, |from, pitch| {
                    copy_rows(from, pitch, uv, uv_stride, width)
                })
            }
        }
    }
}

/// The shaders, and a context of our own that collects the calls for one picture.
struct Recorder {
    calls: ID3D11DeviceContext,
    cover: ID3D11VertexShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
}

impl Recorder {
    fn new(gpu: &Gpu) -> Result<Recorder, String> {
        let device = gpu.device();
        let code = |shader| compile(SHADERS, shader).map(|(code, _)| code);
        let (cover, luma, chroma) = (code(COVER)?, code(LUMA)?, code(CHROMA)?);
        let mut calls = None;
        // SAFETY: the out-pointer is a local.
        let done = unsafe { device.CreateDeferredContext(0, Some(&mut calls)) };
        let calls = made("the converter's context", done, calls)?;
        let mut vertex = None;
        // SAFETY: the bytes are a compiled vertex shader, and the out-pointer is a local.
        let done = unsafe { device.CreateVertexShader(bytes(&cover), None, Some(&mut vertex)) };
        let cover = made("a vertex shader", done, vertex)?;
        let pixel = |code: &ID3DBlob| {
            let mut pixel = None;
            // SAFETY: the bytes are a compiled pixel shader, and the out-pointer is a local.
            let done = unsafe { device.CreatePixelShader(bytes(code), None, Some(&mut pixel)) };
            made("a pixel shader", done, pixel)
        };
        Ok(Recorder {
            calls,
            cover,
            luma: pixel(&luma)?,
            chroma: pixel(&chroma)?,
        })
    }

    /// Draws the picture into both planes.
    fn draw(
        &self,
        picture: &ID3D11ShaderResourceView,
        place: &ID3D11Buffer,
        [y, uv]: &Planes,
        (width, height): (u32, u32),
    ) {
        let calls = &self.calls;
        // SAFETY: the context is ours alone, everything it gets is of the same device, and it
        // keeps what it still needs. The triangle has no vertices in a buffer: the shader makes
        // them from their numbers.
        unsafe {
            calls.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            calls.VSSetShader(&self.cover, None);
            calls.PSSetShaderResources(0, Some(&[Some(picture.clone())]));
            calls.PSSetConstantBuffers(0, Some(&[Some(place.clone())]));
        }
        for (plane, shader, shrink) in [(y, &self.luma, 1), (uv, &self.chroma, 2)] {
            let whole = D3D11_VIEWPORT {
                Width: (width / shrink) as f32,
                Height: (height / shrink) as f32,
                MaxDepth: 1.0,
                ..D3D11_VIEWPORT::default()
            };
            // SAFETY: as above.
            unsafe {
                calls.OMSetRenderTargets(Some(&[Some(plane.clone())]), None);
                calls.RSSetViewports(Some(&[whole]));
                calls.PSSetShader(shader, None);
                calls.Draw(3, 0);
            }
        }
    }

    /// Copies what was drawn to where the processor can read it.
    fn copy(&self, memory: &Memory) {
        for (from, to) in memory.drawn.iter().zip(&memory.readable) {
            // SAFETY: two textures of the same size and format, on the same device.
            unsafe { self.calls.CopyResource(to, from) };
        }
    }

    /// Gives the collected calls to the card.
    fn send(&self, gpu: &Gpu, lock: &GpuLock) -> Result<(), String> {
        let mut list = None;
        // SAFETY: the out-pointer is a local. `false`: our context lets go of everything.
        let done = unsafe { self.calls.FinishCommandList(false, Some(&mut list)) };
        let list = made("the converter's draws", done, list)?;
        let _held = lock.enter();
        // SAFETY: the list is this device's, and we hold the lock that FFmpeg takes too. `true`:
        // the shared context has everything set as before.
        unsafe { gpu.context().ExecuteCommandList(&list, true) };
        // SAFETY: as above. Without this, the card may get the work only with somebody's next call.
        unsafe { gpu.context().Flush() };
        Ok(())
    }
}

/// The plane of Y, and the plane of U and V, to draw into.
type Planes = [ID3D11RenderTargetView; 2];

/// What a picture for memory goes through: two textures to draw into, and two that the processor
/// can read.
struct Memory {
    planes: Planes,
    drawn: [ID3D11Texture2D; 2],
    readable: [ID3D11Texture2D; 2],
}

impl Memory {
    fn new(gpu: &Gpu, (width, height): (u32, u32)) -> Result<Memory, String> {
        let half = (width / 2, height / 2);
        let pair = |of: For| {
            let luma = texture(gpu, DXGI_FORMAT_R8_UNORM, (width, height), 1, of)?;
            Ok::<_, String>([luma, texture(gpu, DXGI_FORMAT_R8G8_UNORM, half, 1, of)?])
        };
        let drawn = pair(For::Drawing)?;
        Ok(Memory {
            planes: [
                target(gpu, &drawn[0], 0, DXGI_FORMAT_R8_UNORM)?,
                target(gpu, &drawn[1], 0, DXGI_FORMAT_R8G8_UNORM)?,
            ],
            readable: pair(For::Reading)?,
            drawn,
        })
    }
}

/// Compiles one shader of `source`. The text is what the compiler has to say about it: a warning.
fn compile(source: &str, (name, of): (PCSTR, PCSTR)) -> Result<(ID3DBlob, String), String> {
    let flags = D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3;
    let (mut code, mut said) = (None, None);
    // SAFETY: `source` has as many bytes as we say, the names end with a zero, and the
    // out-pointers are locals.
    let done = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("nv12.hlsl"),
            None,
            None::<&ID3DInclude>,
            name,
            of,
            flags,
            0,
            &mut code,
            Some(&mut said),
        )
    };
    let said = said.map_or(String::new(), |said| {
        // Each line names the file, with the folder the program runs in. That is private.
        let said = String::from_utf8_lossy(bytes(&said));
        let lines = said.trim_end_matches(['\0', '\n']).lines();
        let names: Vec<&str> = lines.filter_map(|line| line.rsplit('\\').next()).collect();
        names.join("; ")
    });
    match made("a shader doesn't compile", done, code) {
        Ok(code) => Ok((code, said)),
        Err(why) => Err(format!("{why}: {said}")),
    }
}

/// What is in a blob.
fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob has this many bytes at this address and keeps them as long as it lives.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}

/// What a call made, or what couldn't be made.
fn made<T>(what: &str, done: windows::core::Result<()>, thing: Option<T>) -> Result<T, String> {
    done.map_err(|e| format!("{what}: {e}"))?;
    thing.ok_or_else(|| format!("{what}: none"))
}

/// A size as text.
fn size((width, height): (u32, u32)) -> String {
    format!("{width}x{height}")
}

fn description(texture: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: writes the texture's description into a local.
    unsafe { texture.GetDesc(&mut desc) };
    desc
}

/// Whether a texture has this format and size and is this device's. With one of another device,
/// Direct3D wouldn't only fail: it loses the device [CI, 2026-12-26].
fn is_ours(gpu: &Gpu, texture: &ID3D11Texture2D, format: DXGI_FORMAT, size: (u32, u32)) -> bool {
    let desc = description(texture);
    // SAFETY: the texture is alive while we borrow it, and the call only reads.
    let device = unsafe { texture.GetDevice() };
    desc.Format == format
        && (desc.Width, desc.Height) == size
        && device.is_ok_and(|device| device == *gpu.device())
}

/// A captured picture, for the shaders to read. In the texture's own format, which has no `_SRGB`
/// in its name, so they get sRGB's codes as they are.
fn shown(gpu: &Gpu, picture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView, String> {
    let mut view = None;
    // SAFETY: the texture is alive while we borrow it, and the out-pointer is a local.
    let done = unsafe {
        gpu.device()
            .CreateShaderResourceView(picture, None, Some(&mut view))
    };
    made("a view of the captured picture", done, view)
}

/// Both planes of an NV12 texture with `out` pixels, to draw into.
fn planes(
    gpu: &Gpu,
    texture: &ID3D11Texture2D,
    slice: u32,
    out: (u32, u32),
) -> Result<Planes, String> {
    if !is_ours(gpu, texture, DXGI_FORMAT_NV12, out) {
        let size = size(out);
        return Err(format!(
            "the target isn't {size} pixels of NV12 on this device"
        ));
    }
    // Direct3D's documentation of DXGI_FORMAT_NV12: a view in R8 is the plane of Y, and one in
    // R8G8 the plane of U and V.
    Ok([
        target(gpu, texture, slice, DXGI_FORMAT_R8_UNORM)?,
        target(gpu, texture, slice, DXGI_FORMAT_R8G8_UNORM)?,
    ])
}

/// One slice of a texture, to draw into in `format`. A texture that is no array has slice 0.
fn target(
    gpu: &Gpu,
    texture: &ID3D11Texture2D,
    slice: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11RenderTargetView, String> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
            Texture2DArray: D3D11_TEX2D_ARRAY_RTV {
                MipSlice: 0,
                FirstArraySlice: slice,
                ArraySize: 1,
            },
        },
    };
    let mut view = None;
    // SAFETY: the description and the out-pointer are locals. Direct3D checks the slice.
    let done = unsafe {
        gpu.device()
            .CreateRenderTargetView(texture, Some(&desc), Some(&mut view))
    };
    made("a view of the target", done, view)
}

/// `place`, for the shaders.
fn constants(gpu: &Gpu, place: Place) -> Result<ID3D11Buffer, String> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of::<Place>() as u32,
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..D3D11_BUFFER_DESC::default()
    };
    let first = D3D11_SUBRESOURCE_DATA {
        pSysMem: (&raw const place).cast(),
        ..D3D11_SUBRESOURCE_DATA::default()
    };
    let mut buffer = None;
    // SAFETY: Direct3D copies the whole of `place` before the call returns, and the out-pointer
    // is a local.
    let done = unsafe {
        gpu.device()
            .CreateBuffer(&desc, Some(&first), Some(&mut buffer))
    };
    made("the picture's place", done, buffer)
}

/// What one of our own textures is for.
#[derive(Clone, Copy)]
pub(crate) enum For<'a> {
    /// To draw into.
    Drawing,
    /// For the processor to read.
    Reading,
    /// To convert: one picture in BGRA, without padding between the rows.
    Converting(&'a [u8]),
}

/// A texture of our own, with `slices` pictures.
pub(crate) fn texture(
    gpu: &Gpu,
    format: DXGI_FORMAT,
    (width, height): (u32, u32),
    slices: u32,
    of: For<'_>,
) -> Result<ID3D11Texture2D, String> {
    let (usage, bind, access) = match of {
        For::Drawing => (D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0, 0),
        For::Reading => (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0),
        For::Converting(_) => (D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0, 0),
    };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: slices,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind as u32,
        CPUAccessFlags: access as u32,
        MiscFlags: 0,
    };
    let first = match of {
        For::Converting(rows) => {
            if rows.len() != 4 * width as usize * height as usize || slices != 1 {
                return Err("a picture's bytes don't match its size".to_owned());
            }
            Some(D3D11_SUBRESOURCE_DATA {
                pSysMem: rows.as_ptr().cast(),
                SysMemPitch: 4 * width,
                SysMemSlicePitch: 0,
            })
        }
        _ => None,
    };
    let first = first.as_ref().map(std::ptr::from_ref);
    let mut texture = None;
    // SAFETY: the description and the out-pointer are locals, and `first` has every byte of a
    // texture with 4 bytes a pixel, which Direct3D copies before the call returns.
    let done = unsafe {
        gpu.device()
            .CreateTexture2D(&desc, first, Some(&mut texture))
    };
    made("a texture", done, texture)
}

/// Waits until the card has filled a texture that is [`For::Reading`], and gives `take` its rows
/// and how many bytes apart they start. NV12's rows of U and V follow those of Y. It takes no
/// [`GpuLock`]: each of its calls stands alone, and the device protects those by itself.
pub(crate) fn read(
    gpu: &Gpu,
    texture: &ID3D11Texture2D,
    take: impl FnOnce(&[u8], usize),
) -> Result<(), String> {
    let desc = description(texture);
    let (width, height) = (desc.Width as usize, desc.Height as usize);
    let (width, rows) = match desc.Format {
        DXGI_FORMAT_R8_UNORM => (width, height),
        DXGI_FORMAT_R8G8_UNORM => (2 * width, height),
        DXGI_FORMAT_NV12 => (width, height + height / 2),
        _ => return Err("a picture in this format can't be read back".to_owned()),
    };
    let since = Instant::now();
    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
    // Asks, and sleeps outside of Direct3D. A `Map` that waits holds the device's own lock, and the
    // capture and FFmpeg would stand still as long: 216 ms of 218 in a test [CI, 2026-12-26].
    let dont_wait = D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32;
    loop {
        // SAFETY: the out-pointer is a local, and the texture is given back below.
        let done = unsafe {
            gpu.context()
                .Map(texture, 0, D3D11_MAP_READ, dont_wait, Some(&mut map))
        };
        match done {
            Ok(()) => break,
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING && since.elapsed() < READ_LIMIT => {
                sleep_until_done(gpu).map_err(|e| format!("the wait for the card: {e}"))?;
            }
            Err(e) => return Err(format!("the picture can't be read back: {e}")),
        }
    }
    let pitch = map.RowPitch as usize;
    // SAFETY: Direct3D gave this address with rows that start `pitch` bytes apart, as many as the
    // format has. They stay there until the texture is given back.
    let bytes = unsafe { std::slice::from_raw_parts(map.pData.cast(), pitch * (rows - 1) + width) };
    take(bytes, pitch);
    // SAFETY: it was mapped above, and `bytes` isn't used any more.
    unsafe { gpu.context().Unmap(texture, 0) };
    Ok(())
}

/// Sleeps until the card has done what it was given so far, or is lost, or [`READ_LIMIT`] is over.
fn sleep_until_done(gpu: &Gpu) -> windows::core::Result<()> {
    let device: IDXGIDevice2 = gpu.device().cast()?;
    // SAFETY: an event without a name that isn't set, with default security.
    let event = unsafe { CreateEventW(None, true, false, None) }?;
    // SAFETY: the handle that CreateEventW just gave us, which nothing else closes.
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let handle = HANDLE(event.as_raw_handle());
    // SAFETY: our own event, which stays open until the card has set it: see below.
    unsafe { device.EnqueueSetEvent(handle) }?;
    // SAFETY: as above.
    let woke = unsafe { WaitForSingleObject(handle, READ_LIMIT.as_millis() as u32) };
    if woke != WAIT_OBJECT_0 {
        // The card may still set it, so it is never closed. This is the end for the converter.
        std::mem::forget(event);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
