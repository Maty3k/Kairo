// SPDX-License-Identifier: GPL-3.0-or-later
//! D3D11 and DXGI for the testbed (docs/research/16-verify-testbed/README.md §4.1–4.4, §4.8,
//! §4.9): a flip-discard swap chain paced one of three ways ([`Pacing`]); exclusive fullscreen on
//! the monitor's own output, and the `ResizeBuffers` that losing it needs; the HDR colour space;
//! frame statistics; the monitor's own vblank clock, for swap chains without statistics; and the
//! renderer, which carries out a [`draw::Plan`] with `ClearRenderTargetView`, `ClearView`,
//! `UpdateSubresource` and `CopySubresourceRegion` only. No shader runs. The device on the
//! monitor's adapter, the HDR watch, the back buffer, `Present` and the frame-latency wait are
//! `kairo-window`'s (research 17 §3.1).

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use kairo_display::Luid;
use kairo_window::gpu::{Gpu, LatencyWait, PresentError, back_buffer, new_factory, output_of};
use kairo_window::platform::{now_hns, qpc_to_hns};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext1,
    ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_FRAME_STATISTICS_DISJOINT, DXGI_FRAME_STATISTICS, DXGI_MWA_NO_ALT_ENTER,
    DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice1, IDXGIOutput, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::core::{BOOL, Interface};

use crate::draw::{self, Copy, Format, Plan};
use crate::pace::{Period, Stats, WakeGrid};

/// `latest` before the first vblank.
const NO_VBLANK: i64 = i64::MIN;

/// The monitor's own vblank clock (README §4.9), for swap chains without frame statistics: a
/// thread that waits for each vblank of the monitor's output (`IDXGIOutput::WaitForVBlank`,
/// through a factory of its own) and keeps the latest vblank's time, as [`WakeGrid`] places it.
pub struct VblankClock {
    latest: Arc<AtomicI64>,
    stop: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl VblankClock {
    /// Starts the clock on the output of the adapter with `luid` that shows `hmonitor`, whose
    /// refresh period is `period`.
    pub fn start(luid: Luid, hmonitor: isize, period: Period) -> VblankClock {
        let latest = Arc::new(AtomicI64::new(NO_VBLANK));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, done) = mpsc::channel();
        let thread = {
            let latest = Arc::clone(&latest);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("vblank clock".to_owned())
                .spawn(move || {
                    tick(luid, hmonitor, period, &latest, &stop);
                    let _ = sender.send(());
                })
                .ok()
        };
        VblankClock {
            latest,
            stop,
            done,
            thread,
        }
    }

    /// The latest vblank's QPC time in 100 ns, once there has been one.
    pub fn latest(&self) -> Option<i64> {
        let t = self.latest.load(Ordering::Relaxed);
        (t != NO_VBLANK).then_some(t)
    }
}

/// The clock's thread: vblank after vblank until `stop`, or until the output can't be found or
/// fails 100 waits in a row.
fn tick(luid: Luid, hmonitor: isize, period: Period, latest: &AtomicI64, stop: &AtomicBool) {
    let Some(output) = new_factory().and_then(|f| output_of(&f, luid, hmonitor)) else {
        return;
    };
    let mut grid = WakeGrid::new(period);
    let mut failures = 0;
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: waits on this thread's own output object.
        if unsafe { output.WaitForVBlank() }.is_err() {
            failures += 1;
            if failures == 100 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        failures = 0;
        latest.store(grid.on_wake(now_hns()), Ordering::Relaxed);
    }
}

impl Drop for VblankClock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The thread ends at its next vblank; one that a stopped output holds is left behind
        // rather than waited for.
        if self.done.recv_timeout(Duration::from_millis(200)).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

fn dxgi_format(format: Format) -> DXGI_FORMAT {
    match format {
        Format::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
        Format::Fp16 { .. } => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

/// A texture of `width` × `height` in `format` for what `bind` says; 0 is for copies only.
fn new_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: Format,
    bind: D3D11_BIND_FLAG,
) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_format(format),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: a complete description and an out-pointer to a local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| format!("texture: {e}"))?;
    texture.ok_or_else(|| "texture: none".to_owned())
}

/// How a swap chain is paced (README §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    /// Vsync in a window: two buffers and a frame-latency waitable object at latency 1.
    Waitable,
    /// Vsync in exclusive fullscreen, where D3D11 has no waitable object: two buffers, the
    /// device's frame latency at 1, and a `Present` that blocks until there is room.
    Blocking,
    /// Timer pacing: three buffers and the default latency, so `Present(0, 0)` never waits for a
    /// vblank, and the display shows the newest frame at each.
    Timer,
}

/// What `GetFrameStatistics` said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Statistics {
    /// A reading.
    Read(Stats),
    /// `DXGI_ERROR_FRAME_STATISTICS_DISJOINT`: the first call, or a change such as fullscreen to
    /// windowed, after which counts don't compare with the ones before.
    Disjoint,
    /// Nothing to say, yet or at all.
    Nothing,
}

/// A swap chain and what draws into it.
pub struct Chain {
    swap: IDXGISwapChain1,
    waitable: Option<LatencyWait>,
    flags: u32,
    format: Format,
    width: u32,
    height: u32,
    texture: Option<ID3D11Texture2D>,
    rtv: Option<ID3D11RenderTargetView>,
    renderer: Renderer,
    context: ID3D11DeviceContext1,
    device: ID3D11Device,
    output: Option<IDXGIOutput>,
    fullscreen: bool,
}

impl Chain {
    /// A swap chain on `gpu`'s device for window `hwnd`'s client area of `width` × `height` in
    /// `format`, paced as `pacing` says.
    pub fn new(
        gpu: &Gpu,
        hwnd: isize,
        width: u32,
        height: u32,
        format: Format,
        pacing: Pacing,
    ) -> Result<Chain, String> {
        let dxgi_format = dxgi_format(format);
        let flags = if pacing == Pacing::Waitable {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32
        } else {
            0
        };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: if pacing == Pacing::Timer { 3 } else { 2 },
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags,
            ..Default::default()
        };
        let window = HWND(hwnd as *mut _);
        // SAFETY: our device, our window and a complete description.
        let swap = unsafe {
            gpu.factory()
                .CreateSwapChainForHwnd(gpu.device(), window, &desc, None, None)
        }
        .map_err(|e| format!("swap chain: {e}"))?;
        // SAFETY: this factory made the swap chain for this live window. NO_ALT_ENTER stops only
        // Alt+Enter; DXGI still leaves fullscreen when the window loses focus (leave_if_lost).
        let _ = unsafe {
            gpu.factory()
                .MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER)
        };
        let mut waitable = None;
        match pacing {
            // The swap chain was made with the waitable flag.
            Pacing::Waitable => waitable = Some(LatencyWait::new(&swap, 1)?),
            Pacing::Blocking => {
                let device: IDXGIDevice1 =
                    gpu.device().cast().map_err(|e| format!("device: {e}"))?;
                // SAFETY: our own device.
                unsafe { device.SetMaximumFrameLatency(1) }.map_err(|e| format!("latency: {e}"))?;
            }
            Pacing::Timer => {}
        }
        if let Format::Fp16 { .. } = format {
            let swap3: IDXGISwapChain3 = swap.cast().map_err(|e| format!("swap chain 3: {e}"))?;
            // SAFETY: asks whether this colour space can be presented.
            let support =
                unsafe { swap3.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709) }
                    .unwrap_or(0);
            if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 {
                return Err("the output can't present scRGB".to_owned());
            }
            // SAFETY: a supported colour space.
            unsafe { swap3.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709) }
                .map_err(|e| format!("colour space: {e}"))?;
        }
        let (texture, rtv) = back_buffer(gpu.device(), &swap)?;
        let renderer = Renderer::new(gpu.device(), width, height, format)?;
        Ok(Chain {
            swap,
            waitable,
            flags,
            format,
            width,
            height,
            texture: Some(texture),
            rtv: Some(rtv),
            renderer,
            context: gpu.context().clone(),
            device: gpu.device().clone(),
            output: gpu.output().cloned(),
            fullscreen: false,
        })
    }

    /// The swap chain's format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// Waits up to `ms` for the swap chain to take another frame; `true` if it will.
    pub fn wait(&self, ms: u32) -> bool {
        match &self.waitable {
            Some(waitable) => waitable.wait(ms),
            None => true,
        }
    }

    /// Draws `plan` into the back buffer.
    pub fn draw(&self, plan: &Plan) {
        if let (Some(texture), Some(rtv)) = (&self.texture, &self.rtv) {
            self.renderer.draw(&self.context, texture, rtv, plan);
        }
    }

    /// `Present(interval, 0)`. A failure is a lost device when the device says it was removed
    /// or reset, whatever code `Present` gave.
    pub fn present(&self, interval: u32) -> Result<(), PresentError> {
        kairo_window::gpu::present(&self.device, &self.swap, interval, DXGI_PRESENT(0))
    }

    /// The number of `Present` calls so far (`GetLastPresentCount`).
    pub fn present_count(&self) -> Option<u32> {
        // SAFETY: reads our own swap chain's counter.
        unsafe { self.swap.GetLastPresentCount() }.ok()
    }

    /// The frame statistics.
    pub fn stats(&self) -> Statistics {
        let mut s = DXGI_FRAME_STATISTICS::default();
        // SAFETY: `s` is ours.
        match unsafe { self.swap.GetFrameStatistics(&mut s) } {
            Ok(()) => Statistics::Read(Stats {
                present_count: s.PresentCount,
                present_refresh: s.PresentRefreshCount,
                sync_refresh: s.SyncRefreshCount,
                sync_hns: qpc_to_hns(s.SyncQPCTime),
            }),
            Err(e) if e.code() == DXGI_ERROR_FRAME_STATISTICS_DISJOINT => Statistics::Disjoint,
            Err(_) => Statistics::Nothing,
        }
    }

    /// Exclusive fullscreen on the monitor's output (README §4.1): `SetFullscreenState`, then
    /// `ResizeBuffers` as flip-model swap chains need, then `GetFullscreenState` must agree.
    /// The window must have the foreground.
    pub fn enter_fullscreen(&mut self) -> Result<(), String> {
        let output = self
            .output
            .clone()
            .ok_or("DXGI lists no output for the monitor")?;
        // SAFETY: our swap chain, on the output that shows our window's monitor.
        unsafe { self.swap.SetFullscreenState(true, &output) }
            .map_err(|e| format!("SetFullscreenState: {e}"))?;
        self.fullscreen = true;
        self.resize_buffers()?;
        if self.is_fullscreen() {
            Ok(())
        } else {
            Err("GetFullscreenState says windowed".to_owned())
        }
    }

    /// Whether DXGI has taken the swap chain out of exclusive fullscreen (the window lost
    /// focus); if so, the `ResizeBuffers` a flip-model swap chain needs before its next
    /// `Present` (MS), and the run goes on in the window.
    pub fn leave_if_lost(&mut self) -> Result<bool, String> {
        if !self.fullscreen || self.is_fullscreen() {
            return Ok(false);
        }
        self.fullscreen = false;
        self.resize_buffers()?;
        Ok(true)
    }

    /// `ResizeBuffers` at the same count, size and format, as a change between fullscreen and
    /// windowed needs; then the new back buffer.
    fn resize_buffers(&mut self) -> Result<(), String> {
        // Every reference to the back buffer must go first.
        self.rtv = None;
        self.texture = None;
        // SAFETY: unbinds everything from our immediate context, then submits what it queued,
        // with the views just released, so nothing still holds the old buffers.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        // SAFETY: our swap chain, with no references to its buffers left; the flags it was made
        // with.
        unsafe {
            self.swap.ResizeBuffers(
                0,
                self.width,
                self.height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(self.flags as i32),
            )
        }
        .map_err(|e| format!("ResizeBuffers: {e}"))?;
        let (texture, rtv) = back_buffer(&self.device, &self.swap)?;
        self.texture = Some(texture);
        self.rtv = Some(rtv);
        Ok(())
    }

    /// Whether the swap chain is in exclusive fullscreen.
    pub fn is_fullscreen(&self) -> bool {
        let mut state = BOOL(0);
        // SAFETY: `state` is ours; the output isn't asked for.
        unsafe { self.swap.GetFullscreenState(Some(&mut state), None) }.is_ok() && state.as_bool()
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        if self.fullscreen {
            // A swap chain must leave fullscreen before it is released.
            // SAFETY: our swap chain; no output.
            let _ = unsafe { self.swap.SetFullscreenState(false, None) };
        }
        // Then the frame-latency wait's handle, before the swap chain is released.
        drop(self.waitable.take());
    }
}

/// A texture that only copies use.
const COPIES: D3D11_BIND_FLAG = D3D11_BIND_FLAG(0);

/// The row and scratch textures, and the plan's operations.
struct Renderer {
    rows: ID3D11Texture2D,
    scratch: ID3D11Texture2D,
    width: u32,
    bytes_per_pixel: u32,
}

impl Renderer {
    fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: Format,
    ) -> Result<Renderer, String> {
        Ok(Renderer {
            rows: new_texture(device, width, draw::ROW_TEXTURE_ROWS, format, COPIES)?,
            scratch: new_texture(device, width, draw::scratch_rows(height), format, COPIES)?,
            width,
            bytes_per_pixel: format.bytes_per_pixel() as u32,
        })
    }

    /// Draws `plan` into `target` through `rtv`: black, then the band copies, then the clears.
    fn draw(
        &self,
        context: &ID3D11DeviceContext1,
        target: &ID3D11Texture2D,
        rtv: &ID3D11RenderTargetView,
        plan: &Plan,
    ) {
        let rows = |top: u32, n: u32| D3D11_BOX {
            left: 0,
            top,
            front: 0,
            right: self.width,
            bottom: top + n,
            back: 1,
        };
        // SAFETY: our own view and colour.
        unsafe { context.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0]) };
        if plan.row_count > 0 {
            let area = rows(0, plan.row_count);
            // SAFETY: `plan.rows` holds row_count rows of width pixels in the texture's format,
            // as the row pitch says, and outlives the call.
            unsafe {
                context.UpdateSubresource(
                    &self.rows,
                    0,
                    Some(&area),
                    plan.rows.as_ptr().cast(),
                    self.width * self.bytes_per_pixel,
                    0,
                )
            };
        }
        for copy in &plan.copies {
            let (dst, y, src, area) = match *copy {
                Copy::RowToTarget { row, y } => (target, y, &self.rows, rows(row, 1)),
                Copy::TargetToScratch { y, rows: n } => (&self.scratch, 0, target, rows(y, n)),
                Copy::ScratchToTarget { y, rows: n } => (target, y, &self.scratch, rows(0, n)),
            };
            // SAFETY: different textures of one format and size class; the boxes lie inside
            // both (draw::plan sizes them from the same client size).
            unsafe { context.CopySubresourceRegion(dst, 0, 0, y, 0, src, 0, Some(&area)) };
        }
        for clear in &plan.clears {
            let rects: Vec<RECT> = clear
                .rects
                .iter()
                .map(|r| RECT {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                })
                .collect();
            // SAFETY: our own view; the rectangles lie inside it.
            unsafe { context.ClearView(rtv, &clear.colour, Some(&rects)) };
        }
    }
}

/// The testbed's pictures without a window or a screen, for the recorder's tests.
pub struct Canvas {
    renderer: Renderer,
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    size: (u32, u32),
    format: Format,
}

/// A texture to paint on ([`Canvas::blank`]).
pub struct Painting {
    texture: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
}

impl Canvas {
    /// For pictures of `width` × `height` in `format`, on the caller's device.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext1,
        (width, height): (u32, u32),
        format: Format,
    ) -> Result<Canvas, String> {
        Ok(Canvas {
            renderer: Renderer::new(device, width, height, format)?,
            device: device.clone(),
            context: context.clone(),
            size: (width, height),
            format,
        })
    }

    /// A texture of its size, which a shader can read as it reads a captured picture's.
    pub fn blank(&self) -> Result<Painting, String> {
        let (width, height) = self.size;
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let texture = new_texture(&self.device, width, height, self.format, bind)?;
        let mut rtv = None;
        // SAFETY: a view of the texture just made, and an out-pointer to a local.
        unsafe {
            self.device
                .CreateRenderTargetView(&texture, None, Some(&mut rtv))
        }
        .map_err(|e| format!("view: {e}"))?;
        let rtv = rtv.ok_or("view: none")?;
        Ok(Painting { texture, rtv })
    }

    /// Paints the frame `plan` was made for, at this canvas' size and format.
    pub fn paint(&self, plan: &Plan, onto: &Painting) {
        let Painting { texture, rtv } = onto;
        self.renderer.draw(&self.context, texture, rtv, plan);
    }
}

impl Painting {
    /// The texture.
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::testsig::{Load, Options, Patches, Pattern, Scene, Size};
    use kairo_window::gpu::create_device;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };

    /// A texture the CPU can read.
    fn staging(device: &ID3D11Device, width: u32, height: u32, format: Format) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: dxgi_format(format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: a complete description and an out-pointer to a local.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.unwrap();
        texture.unwrap()
    }

    /// Draws `plan` on WARP into a `width` × `height` texture and reads it back.
    fn draw_on_warp(plan: &Plan, format: Format, width: u32, height: u32) -> Vec<u8> {
        let (device, context) = create_device(None, D3D_DRIVER_TYPE_WARP).unwrap();
        let canvas = Canvas::new(&device, &context, (width, height), format).unwrap();
        let painting = canvas.blank().unwrap();
        canvas.paint(plan, &painting);
        let staging = staging(&device, width, height, format);
        // SAFETY: two textures of one size and format, neither mapped.
        unsafe { context.CopyResource(&staging, painting.texture()) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: maps our staging texture for reading; unmapped below.
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.unwrap();
        let row = width as usize * format.bytes_per_pixel();
        let mut out = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            // SAFETY: Map gave `height` rows of RowPitch bytes, each at least `row` long.
            let line = unsafe {
                std::slice::from_raw_parts(
                    mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize),
                    row,
                )
            };
            out.extend_from_slice(line);
        }
        // SAFETY: the texture mapped above, after its last read.
        unsafe { context.Unmap(&staging, 0) };
        out
    }

    fn first_difference(got: &[u8], want: &[u8], width: u32, bpp: usize) -> String {
        match got.iter().zip(want).position(|(a, b)| a != b) {
            Some(i) => {
                let pixel = i / bpp;
                let (x, y) = (pixel % width as usize, pixel / width as usize);
                let at = pixel * bpp;
                format!(
                    "first difference at ({x}, {y}): {:?} drawn, {:?} wanted",
                    &got[at..at + bpp],
                    &want[at..at + bpp]
                )
            }
            None => format!("lengths {} and {}", got.len(), want.len()),
        }
    }

    /// README §4.4's WARP test: the renderer's operations on a WARP device equal `testsig`'s CPU
    /// raster byte for byte.
    #[test]
    fn warp_draws_pattern_v1_byte_for_byte() {
        for (w, h) in [(1_920, 1_080), (2_560, 1_440)] {
            let size = Size::new(w, h).unwrap();
            for frame in [0, 1, 179, 180, 181, 5_000] {
                let options = Options {
                    pattern: Pattern::Full,
                    nominal_fps: 180,
                    run_tag: 93,
                    load: Load::Scroll,
                    patches: Patches::Sdr,
                };
                let scene = Scene::new(size, frame, &options).unwrap();
                let plan = draw::plan(&scene, Format::Bgra8).unwrap();
                let drawn = draw_on_warp(&plan, Format::Bgra8, w, h);
                let want: Vec<u8> = scene
                    .raster_srgb()
                    .unwrap()
                    .into_iter()
                    .flat_map(|[r, g, b]| [b, g, r, 255])
                    .collect();
                assert!(
                    drawn == want,
                    "{w}x{h} frame {frame}: {}",
                    first_difference(&drawn, &want, w, 4)
                );
            }
        }
    }

    /// The motion pattern, the other loads, 720p and an odd size on a device, where boxes reach
    /// the client's last row and bands split where they wrap.
    #[test]
    fn warp_draws_motion_loads_and_odd_sizes() {
        for (w, h) in [(1_280, 720), (641, 361)] {
            let size = Size::new(w, h).unwrap();
            let mut cases = vec![(Pattern::Full, Load::None, 33)];
            for frame in [150, 200, 700, 800, 1_079] {
                for load in [Load::Scroll, Load::Churn] {
                    cases.push((Pattern::Motion, load, frame));
                }
            }
            for (pattern, load, frame) in cases {
                let options = Options {
                    pattern,
                    nominal_fps: 60,
                    run_tag: 5,
                    load,
                    patches: Patches::Sdr,
                };
                let scene = Scene::new(size, frame, &options).unwrap();
                let plan = draw::plan(&scene, Format::Bgra8).unwrap();
                let drawn = draw_on_warp(&plan, Format::Bgra8, w, h);
                let want = draw::reference(&scene, Format::Bgra8).unwrap();
                assert!(
                    drawn == want,
                    "{w}x{h} {pattern:?} {load:?} frame {frame}: {}",
                    first_difference(&drawn, &want, w, 4)
                );
            }
        }
        // FP16, with the patches above SDR white.
        let format = Format::Fp16 {
            sdr_white_nits: 203.0,
        };
        let options = Options {
            pattern: Pattern::Motion,
            nominal_fps: 60,
            run_tag: 5,
            load: Load::Scroll,
            patches: Patches::Hdr {
                sdr_white_nits: 203.0,
                bright: true,
            },
        };
        let scene = Scene::new(Size::new(1_280, 720).unwrap(), 1_079, &options).unwrap();
        let plan = draw::plan(&scene, format).unwrap();
        let drawn = draw_on_warp(&plan, format, 1_280, 720);
        let want = draw::reference(&scene, format).unwrap();
        assert!(
            drawn == want,
            "{}",
            first_difference(&drawn, &want, 1_280, 8)
        );
    }

    /// The same operations in FP16 scRGB, against the CPU reference.
    #[test]
    fn warp_draws_hdr_in_scrgb() {
        let format = Format::Fp16 {
            sdr_white_nits: 240.0,
        };
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: 60,
            run_tag: 5,
            load: Load::Scroll,
            patches: Patches::Hdr {
                sdr_white_nits: 240.0,
                bright: false,
            },
        };
        let scene = Scene::new(Size::new(1_920, 1_080).unwrap(), 61, &options).unwrap();
        let plan = draw::plan(&scene, format).unwrap();
        let drawn = draw_on_warp(&plan, format, 1_920, 1_080);
        let want = draw::reference(&scene, format).unwrap();
        assert!(
            drawn == want,
            "{}",
            first_difference(&drawn, &want, 1_920, 8)
        );
    }
}
