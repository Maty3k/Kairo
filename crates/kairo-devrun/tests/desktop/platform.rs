// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests ask Windows themselves; the only module here with `unsafe`.

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowRect, IsWindowVisible,
};
use windows::core::w;

/// The left, top, right and bottom of `kairo-devrun`'s cover on the screen, if there is one.
pub fn cover() -> Option<(i32, i32, i32, i32)> {
    // SAFETY: looks a window up by its class; both strings outlive the call.
    let window = unsafe { FindWindowW(w!("KairoCover"), None) }.ok()?;
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid place for the window rectangle.
    unsafe { GetWindowRect(window, &mut rect) }.ok()?;
    // SAFETY: no side effects.
    let visible = unsafe { IsWindowVisible(window) }.as_bool();
    visible.then_some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Whether the window with this handle is in front.
pub fn in_front(window: isize) -> bool {
    // SAFETY: no preconditions; only the handle's value is compared.
    (unsafe { GetForegroundWindow() }).0 as isize == window
}
