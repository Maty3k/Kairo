// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of the save key, and of the keys to hold with it, for [`crate::key`].

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

use crate::key::Keys;
use crate::service::SAVE_KEY;

/// The keys to hold with another, and what `RegisterHotKey` calls them.
const HELD: [(VIRTUAL_KEY, HOT_KEY_MODIFIERS); 5] = [
    (VK_MENU, MOD_ALT),
    (VK_CONTROL, MOD_CONTROL),
    (VK_SHIFT, MOD_SHIFT),
    (VK_LWIN, MOD_WIN),
    (VK_RWIN, MOD_WIN),
];

/// The PC's keyboard. It answers for the save key and for [`HELD`] only.
pub struct Keyboard;

impl Keys for Keyboard {
    fn down(&mut self) -> bool {
        is_down(SAVE_KEY.vk)
    }

    fn held(&mut self) -> u32 {
        let held = HELD.iter().filter(|(key, _)| is_down(key.0.into()));
        held.fold(0, |all, (_, name)| all | name.0)
    }
}

/// The high bit only: every program shares the low one (cookbook §7.2).
fn is_down(key: u32) -> bool {
    // SAFETY: a key's code, which fits in 8 bits, and no pointer.
    let state = unsafe { GetAsyncKeyState(key as i32) };
    state < 0
}
