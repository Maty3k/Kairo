// SPDX-License-Identifier: GPL-3.0-or-later
//! The D3D11 device frames are captured on (docs/research/08-capture-rust.md §3.3;
//! docs/research/15-implementation-cookbook.md §2.3): on the adapter that drives the monitor, so
//! a frame never crosses between graphics cards, with the video support FFmpeg's encoder needs.
//! Windows' software renderer has no video support and is used only when asked for by name.

use kairo_display::Luid;
use kairo_window::gpu::{create_device_with, new_factory};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext1, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::core::Interface;

use crate::report::Ended;
use crate::slots::Shape;

/// The device and its immediate context. A clone is the same device.
#[derive(Clone)]
pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    luid: Luid,
}

/// `result`, with what was being done in its error.
pub(crate) fn step<T>(what: &str, result: windows::core::Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{what}: {e}"))
}

impl Gpu {
    /// The device on the adapter with `luid`, with video support.
    pub fn on_adapter(luid: Luid) -> Result<Gpu, String> {
        let factory = new_factory().ok_or("no DXGI factory")?;
        let adapter_luid = LUID {
            LowPart: luid.low,
            HighPart: luid.high,
        };
        // SAFETY: looks the adapter up by the LUID kairo-display found for the monitor.
        let adapter: IDXGIAdapter = step("the monitor's adapter", unsafe {
            factory.EnumAdapterByLuid(adapter_luid)
        })?;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let made = create_device_with(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN, flags);
        let made = made.map_err(|why| format!("the monitor's adapter, with video support: {why}"));
        Gpu::protected(made?)
    }

    /// Windows' software renderer, without video support.
    pub fn software() -> Result<Gpu, String> {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        Gpu::protected(create_device_with(None, D3D_DRIVER_TYPE_WARP, flags)?)
    }

    /// Turns on the device's own locking: WGC and the encoder call into it from their threads.
    pub(crate) fn protected(
        (device, context): (ID3D11Device, ID3D11DeviceContext1),
    ) -> Result<Gpu, String> {
        let lock: ID3D11Multithread = step("the device's lock", context.cast())?;
        // SAFETY: a setting of our own device, which nothing else uses yet.
        let _was = unsafe { lock.SetMultithreadProtected(true) };
        // SAFETY: reads that setting back.
        if !unsafe { lock.GetMultithreadProtected() }.as_bool() {
            return Err("the device's lock can't be turned on".to_owned());
        }
        let dxgi: IDXGIDevice = step("the DXGI device", device.cast())?;
        // SAFETY: reads which adapter our own device is on, and its description.
        let found = unsafe { dxgi.GetAdapter().and_then(|adapter| adapter.GetDesc()) };
        let luid = step("the device's adapter", found)?.AdapterLuid;
        Ok(Gpu {
            device,
            context,
            luid: Luid {
                high: luid.HighPart,
                low: luid.LowPart,
            },
        })
    }

    /// The device.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Its immediate context.
    pub fn context(&self) -> &ID3D11DeviceContext1 {
        &self.context
    }

    /// The adapter the device is on, read back from it.
    pub fn luid(&self) -> Luid {
        self.luid
    }

    /// Why the device is gone, if it was removed or reset. D3D11's draws and copies don't say.
    pub fn lost(&self) -> Option<String> {
        // SAFETY: reads our own device's state.
        let reason = unsafe { self.device.GetDeviceRemovedReason() };
        reason.err().map(|e| e.to_string())
    }

    /// Why a capture on this device ended with the failure `why`: the device's loss, if it is
    /// lost, since every call fails after that.
    pub(crate) fn ended(&self, why: String) -> Ended {
        self.lost().map_or(Ended::Failed(why), Ended::DeviceLost)
    }

    /// A texture frames of `shape` are copied into, which shaders can read.
    pub(crate) fn texture(&self, shape: Shape) -> Result<ID3D11Texture2D, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: shape.width,
            Height: shape.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format_of(shape.hdr),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `desc` and the out-pointer are locals that outlive the call.
        let made = unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) };
        step("a texture", made)?;
        texture.ok_or_else(|| "a texture: none".to_owned())
    }
}

/// The format of a captured picture: BGRA8, or FP16 scRGB for a monitor in HDR.
pub(crate) fn format_of(hdr: bool) -> DXGI_FORMAT {
    if hdr {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_B8G8R8A8_UNORM
    }
}
