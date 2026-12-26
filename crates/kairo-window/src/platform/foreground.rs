// SPDX-License-Identifier: GPL-3.0-or-later
//! The window in front, and whether it fills its screen, for `kairo-devrun` and the engine. It
//! asks about windows, by their handles: it opens no process and reads no title (CLAUDE.md, house
//! rule 3 and privacy).

use std::io;

use kairo_core::watch::{self, ScreenRect, WindowFacts};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsZoomed, WS_CAPTION,
};

/// The window in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundWindow {
    /// Its handle, another one when another window comes to the front.
    pub window: isize,
    /// The process that owns it.
    pub pid: u32,
    /// Covers its monitor and is neither the desktop nor a maximized ordinary window.
    pub fullscreen: bool,
}

/// The window in front; `Ok(None)` when there is none (for example on the lock screen), and an
/// error when Windows doesn't say, as when the window closes in the middle of the questions.
pub fn foreground_window() -> io::Result<Option<ForegroundWindow>> {
    // SAFETY: no preconditions; the result may be null.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return Ok(None);
    }
    Ok(Some(ForegroundWindow {
        window: window.0 as isize,
        pid: process_of(window.0 as isize)?,
        fullscreen: window_facts(window)?.is_some_and(|facts| watch::is_fullscreen(&facts)),
    }))
}

/// The process that owns `window`; an error once the window has gone.
pub fn process_of(window: isize) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid place for the process id; a stale handle makes the call fail.
    if unsafe { GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut pid)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// `Ok(None)` for a window that is on no monitor.
// On GitHub's Windows Server 2025 the fullscreen test was right (2026-12-26) for the testbed in
// borderless and exclusive fullscreen, for Edge, Chrome and Firefox in full screen, also from a
// maximized window, and for windowed and maximized ones.
// TODO(verify) on the PC: a real game, and a maximized window with a taskbar that hides itself.
fn window_facts(window: HWND) -> io::Result<Option<WindowFacts>> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid place for the window rectangle.
    unsafe { GetWindowRect(window, &mut rect) }?;
    // SAFETY: no preconditions; MONITOR_DEFAULTTONULL gives null for an off-screen window.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return Ok(None);
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a MONITORINFO with cbSize set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err(io::Error::other("the monitor has gone"));
    }
    // SAFETY: reading a window's style has no side effects.
    let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) };
    // SAFETY: no side effects.
    let maximized = unsafe { IsZoomed(window) }.as_bool();
    let has_caption = (style as u32 & WS_CAPTION.0) == WS_CAPTION.0;
    Ok(Some(WindowFacts {
        window: screen_rect(rect),
        monitor: screen_rect(info.rcMonitor),
        maximized_with_caption: maximized && has_caption,
        shell: watch::is_shell_window_class(&class_name(window)?),
    }))
}

fn class_name(window: HWND) -> io::Result<String> {
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer is valid for its whole length, which the wrapper passes.
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&buffer[..length]))
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{Frame, Window};

    #[test]
    fn a_window_names_its_process_until_it_has_gone() {
        // A runner may or may not have a desktop; the question must simply not fail badly.
        let _ = foreground_window();
        let window = Window::create("KairoForeground", "Kairo", Frame::Popup, 0, 0, 64, 64);
        let window = window.unwrap();
        assert_eq!(process_of(window.hwnd()).unwrap(), std::process::id());
        let gone = window.hwnd();
        drop(window);
        assert!(process_of(gone).is_err());
        assert!(process_of(0).is_err());
    }
}
