// SPDX-License-Identifier: GPL-3.0-or-later
//! What the probe asks of Direct3D and Windows itself: pictures to encode, the card's time, to go
//! on after a crash, and an end that no driver can hold up.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use kairo_gpu::Gpu;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::core::BOOL;

/// How long the card may take for one picture.
const CARD: Duration = Duration::from_secs(10);

/// An empty picture as the capture makes them, which the converter can read.
pub(super) fn picture(gpu: &Gpu, (width, height): (u32, u32)) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let mut picture = None;
    // SAFETY: `desc` and the place for the texture are ours and outlive the call.
    unsafe {
        gpu.device()
            .CreateTexture2D(&desc, None, Some(&mut picture))
    }
    .map_err(|e| format!("a picture: {e}"))?;
    picture.ok_or_else(|| "a picture: none".to_owned())
}

/// Puts these pixels, each blue, green, red and alpha, into `picture`, row by row.
pub(super) fn fill(gpu: &Gpu, picture: &ID3D11Texture2D, pixels: &[[u8; 4]]) -> Result<(), String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: reads the texture's description into ours.
    unsafe { picture.GetDesc(&mut desc) };
    let pitch = 4 * desc.Width;
    if pixels.len() != desc.Width as usize * desc.Height as usize {
        return Err(format!(
            "{} pixels for {}x{}",
            pixels.len(),
            desc.Width,
            desc.Height
        ));
    }
    // SAFETY: `pixels` has `Height` rows of `pitch` bytes, which Direct3D has copied before it
    // comes back.
    unsafe {
        let source = pixels.as_ptr().cast();
        gpu.context()
            .UpdateSubresource(picture, 0, None, source, pitch, 0);
    }
    Ok(())
}

/// Waits until the card has done everything it was given so far.
pub(super) fn wait_for_card(gpu: &Gpu) -> Result<(), String> {
    let failed = |e: windows::core::Error| format!("waiting for the card: {e}");
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: `desc` and the place for the query are ours and outlive the call.
    unsafe { gpu.device().CreateQuery(&desc, Some(&mut query)) }.map_err(failed)?;
    let query = query.ok_or("waiting for the card: no query")?;
    let context = gpu.context();
    // SAFETY: the query is ours, and nothing here changes the context's state.
    unsafe {
        context.End(&query);
        context.Flush();
    }
    let until = Instant::now() + CARD;
    let mut done = BOOL(0);
    while !done.as_bool() {
        // SAFETY: an event's answer is one BOOL, which `done` holds. "Not yet" is S_FALSE, which
        // comes out as Ok and leaves `done` as it is.
        unsafe {
            let answer = Some((&raw mut done).cast());
            context.GetData(&query, answer, size_of::<BOOL>() as u32, 0)
        }
        .map_err(failed)?;
        if Instant::now() > until {
            return Err("the card didn't finish a picture".to_owned());
        }
        std::thread::yield_now();
    }
    Ok(())
}

/// The last crash that [`crash`] hasn't told of yet, as Windows numbers it, or 0.
static CRASH: AtomicU32 = AtomicU32::new(0);

/// From now on, a crash stops the thread that it happens on, for good. Otherwise one inside a
/// driver would end the program in the middle of its report.
pub(super) fn survive_crashes() {
    /// Windows calls this on the crashed thread, when nothing else has dealt with the crash.
    unsafe extern "system" fn stay(about: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows hands over the crash with its record, and both are there until this
        // function comes back, which it never does.
        let code = unsafe { (*(*about).ExceptionRecord).ExceptionCode };
        CRASH.store(code.0 as u32, Ordering::Relaxed);
        loop {
            std::thread::sleep(CARD);
        }
    }
    // SAFETY: `stay` is there for as long as the program. It takes no lock and no memory, which the
    // crashed thread may have been holding or have broken.
    unsafe { SetUnhandledExceptionFilter(Some(stay)) };
}

/// A crash since the last call, as Windows numbers it. 0xc0000005 is the usual one: a wrong
/// address.
pub(super) fn crash() -> Option<u32> {
    Some(CRASH.swap(0, Ordering::Relaxed)).filter(|&code| code != 0)
}

/// Ends the program at once. The usual way out lets every library clean up first, and a driver that
/// hangs could hold that up.
pub(super) fn end(code: u8) -> ! {
    // SAFETY: our own process, and nothing of ours is left to write.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code.into()) };
    std::process::exit(code.into())
}

/// A crash for the tests.
#[cfg(test)]
pub(super) mod crashes {
    use windows::Win32::System::Diagnostics::Debug::{RaiseException, SetUnhandledExceptionFilter};

    /// What Windows does when a program reads from a wrong address.
    pub(in crate::probe) fn here() {
        // SAFETY: this raises Windows' own exception for it, and touches no memory.
        unsafe { RaiseException(0xc000_0005, 0, None) };
    }

    /// The end of [`super::survive_crashes`], so that another test's crash is one again.
    pub(in crate::probe) fn end_the_program() {
        // SAFETY: gives Windows its own way back.
        unsafe { SetUnhandledExceptionFilter(None) };
    }
}
