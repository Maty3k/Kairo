// SPDX-License-Identifier: GPL-3.0-or-later
//! Every Win32 call `kairo-hotkey-probe` makes (cookbook §7.2); the only module with `unsafe`,
//! each block with a `// SAFETY:` comment (CLAUDE.md). Signatures follow `windows` 0.62.2.
//!
//! - [`MessageWindow`]: the message-only window the hotkeys are registered on, with
//!   `RegisterHotKey` (always with `MOD_NOREPEAT`) and `UnregisterHotKey`, and its messages,
//!   each stamped with QPC time before anything else is done with it ([`next_message`]).
//! - [`key_name`]: the keyboard layout's name for a key (`MapVirtualKeyW`, `GetKeyNameTextW`).
//! - [`foreground`] and [`elevation_of`]: the foreground window's process and thread, its class
//!   name (compared, never kept), and a process's elevation, from `OpenProcess` with
//!   `PROCESS_QUERY_LIMITED_INFORMATION`, the only right the probe ever asks of another process
//!   (CLAUDE.md, Never 3), then its token's `TokenElevation`.
//! - [`side_buttons_down`]: `GetAsyncKeyState` of `VK_XBUTTON1` and `VK_XBUTTON2`, the only keys
//!   whose state the probe reads, polled on an 8 ms high-resolution waitable timer
//!   ([`PollTimer`], [`wait`]).
//! - [`read_amd_keys`] and [`amd_hotkeys_disabled`]: AMD's values, from keys opened with
//!   `KEY_QUERY_VALUE` only.
//!
//! Nothing here synthesises input, hooks anything, reads raw input or reads another process's
//! memory, and nothing is written anywhere but the probe's own window and handles.

use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS,
    ERROR_SUCCESS, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW,
    RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentProcess, OpenProcess,
    OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, HOT_KEY_MODIFIERS, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetForegroundWindow, GetWindowThreadProcessId, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassExW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY, WNDCLASSEXW,
};
use windows::core::{HSTRING, Owned, PCWSTR, PWSTR};

use kairo_window::platform::now_hns;

use super::amd::{self, Key, RawValue, Read};
use super::binding::{Chord, Status, flags};
use super::watch::{Elevation, Side, is_kairo_window};

/// The message-only window's class name; it starts with "Kairo" like every Kairo window's.
const CLASS: &str = "KairoHotkeyProbe";
/// Its title, which nothing shows: a message-only window is never visible.
const TITLE: &str = "Kairo hotkey probe";

/// The message-only window the hotkeys are registered on (cookbook §7.2: `RegisterHotKey` on
/// the thread that made the window, whose messages that thread handles). It is never shown,
/// never takes the foreground and gets no broadcasts. Dropping it unregisters its hotkeys and
/// destroys it; it must be dropped on the thread that made it.
pub struct MessageWindow {
    hwnd: HWND,
    registered: Vec<i32>,
}

impl MessageWindow {
    /// Registers the window class, if this process hasn't yet, and makes the window.
    pub fn new() -> Result<MessageWindow, String> {
        // SAFETY: a null name asks for this program's own module handle.
        let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("module: {e}"))?;
        let class = HSTRING::from(CLASS);
        let window_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `window_class` is complete, and `class` outlives the call, which copies it.
        if unsafe { RegisterClassExW(&window_class) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS.0 as i32) {
                return Err(format!("window class: {error}"));
            }
        }
        // SAFETY: the class is registered and both strings outlive the call. HWND_MESSAGE as the
        // parent makes a message-only window.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                &class,
                &HSTRING::from(TITLE),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )
        }
        .map_err(|e| format!("window: {e}"))?;
        Ok(MessageWindow {
            hwnd,
            registered: Vec::new(),
        })
    }

    /// Registers `chord` under `id` (cookbook §7.2's `set`): a reserved chord is never tried,
    /// an id registered already is unregistered first (the same window and id would stack),
    /// and every chord gets `MOD_NOREPEAT`.
    pub fn register(&mut self, id: i32, chord: &Chord) -> Status {
        if chord.reserved() {
            return Status::Reserved;
        }
        if self.registered.contains(&id) {
            self.unregister(id);
        }
        let modifiers = HOT_KEY_MODIFIERS(chord.modifier_flags() | flags::NOREPEAT);
        // SAFETY: our own window, made on this thread; no pointer is passed.
        let result = unsafe { RegisterHotKey(Some(self.hwnd), id, modifiers, u32::from(chord.vk)) };
        let status = Status::of(result.map_err(|e| e.code().0));
        if status == Status::Registered {
            self.registered.push(id);
        }
        status
    }

    /// Unregisters `id`; whether Windows had it.
    pub fn unregister(&mut self, id: i32) -> bool {
        self.registered.retain(|&own| own != id);
        // SAFETY: our own window, on the thread that registered the id; no pointer is passed.
        unsafe { UnregisterHotKey(Some(self.hwnd), id) }.is_ok()
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        for id in std::mem::take(&mut self.registered) {
            // SAFETY: as in `unregister`.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), id) };
        }
        // SAFETY: destroys our own window, once, on the thread that made it.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // A panic must never unwind into Windows.
    std::panic::catch_unwind(|| {
        // SAFETY: Windows' default processing of a message sent to our own window.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    })
    .unwrap_or(LRESULT(0))
}

/// A message taken from this thread's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message {
    /// A `WM_HOTKEY`'s id (its `wParam`); `None` for any other message, which was dispatched.
    pub hotkey: Option<usize>,
    /// When it was taken from the queue: QPC in 100 ns, read before anything else.
    pub t_hns: i64,
}

/// Takes the next message from this thread's queue, if there is one: it stamps the time first
/// (cookbook §7.1, "`WM_HOTKEY` (stamp QPC first)"), then returns a `WM_HOTKEY` as it is and
/// dispatches anything else to its window.
pub fn next_message() -> Option<Message> {
    let mut message = MSG::default();
    // SAFETY: this thread's own queue; `message` is ours.
    if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        return None;
    }
    let t_hns = now_hns();
    if message.message == WM_HOTKEY {
        return Some(Message {
            hotkey: Some(message.wParam.0),
            t_hns,
        });
    }
    // SAFETY: `message` was filled in by PeekMessageW; our window's procedure is panic-safe.
    unsafe { DispatchMessageW(&message) };
    Some(Message {
        hotkey: None,
        t_hns,
    })
}

/// The keyboard layout's name for the key `vk` (cookbook §7.2's display names):
/// `MapVirtualKeyW` to its scan code, then `GetKeyNameTextW`. `None` if the layout has none.
pub fn key_name(vk: u16) -> Option<String> {
    // SAFETY: a lookup in this thread's keyboard layout; no pointer is passed.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
    if scan == 0 {
        return None;
    }
    // GetKeyNameTextW takes the scan code in bits 16 to 23 and, for a key with an E0 or E1
    // prefix (the arrows and the editing keys), bit 24.
    let extended = matches!(scan >> 8, 0xE0 | 0xE1);
    let lparam = ((scan & 0xFF) << 16) | if extended { 1 << 24 } else { 0 };
    let mut buffer = [0_u16; 64];
    // SAFETY: the buffer is ours and the wrapper passes its length.
    let length = unsafe { GetKeyNameTextW(lparam as i32, &mut buffer) };
    let length = usize::try_from(length).ok().filter(|&n| n > 0)?;
    Some(String::from_utf16_lossy(buffer.get(..length)?))
}

/// This process's elevation. The probe should run unelevated, like the engine: elevated, it
/// would see presses that the engine can't.
pub fn own_elevation() -> Elevation {
    // SAFETY: a pseudo-handle to this process, which needs no closing.
    token_elevation(unsafe { GetCurrentProcess() })
}

/// The elevation of process `pid` (cookbook §7.2): `OpenProcess` with
/// `PROCESS_QUERY_LIMITED_INFORMATION`, `OpenProcessToken` with `TOKEN_QUERY`, then
/// `TokenElevation`. Any refusal, access denied included, is unknown, never elevated.
pub fn elevation_of(pid: u32) -> Elevation {
    if pid == 0 {
        return Elevation::Unknown;
    }
    // SAFETY: query-limited access, the most Kairo may ask of another process (house rule 3);
    // no pointer is passed.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return Elevation::Unknown;
    };
    // SAFETY: OpenProcess returned a handle that only we own; Owned closes it.
    let process = unsafe { Owned::new(process) };
    token_elevation(*process)
}

/// The elevation of the process `process` is a handle to (opened with at least query-limited
/// access).
fn token_elevation(process: HANDLE) -> Elevation {
    let mut token = HANDLE::default();
    // SAFETY: `process` is open with the access TOKEN_QUERY needs; `token` is a valid place for
    // the new handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_err() {
        return Elevation::Unknown;
    }
    // SAFETY: OpenProcessToken succeeded, so the handle is ours alone; Owned closes it.
    let token = unsafe { Owned::new(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut written = 0_u32;
    // SAFETY: `elevation` is the TOKEN_ELEVATION that TokenElevation writes, and its size is
    // passed; `written` is a local.
    let read = unsafe {
        GetTokenInformation(
            *token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    };
    match read {
        Ok(()) => Elevation::of_token(elevation.TokenIsElevated),
        Err(_) => Elevation::Unknown,
    }
}

/// The foreground window: its process and the thread that made it.
pub struct Foreground {
    window: HWND,
    /// Its process id.
    pub pid: u32,
    /// The id of the thread that made it.
    pub thread: u32,
}

/// The foreground window, or `None` when there is none (the lock screen, a UAC prompt, a
/// window closing).
pub fn foreground() -> Option<Foreground> {
    // SAFETY: no preconditions; the result may be null.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return None;
    }
    let mut pid = 0_u32;
    // SAFETY: `pid` is a valid place for the process id; a window gone since gives 0.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (thread != 0 && pid != 0).then_some(Foreground {
        window,
        pid,
        thread,
    })
}

impl Foreground {
    /// Whether it is a Kairo window ([`is_kairo_window`]). Its class name is read into a local,
    /// compared, and dropped.
    pub fn is_kairo(&self, own_pid: u32) -> bool {
        let mut buffer = [0_u16; 64];
        // SAFETY: the buffer is ours and the wrapper passes its length; a window gone since
        // makes the call return 0.
        let length = unsafe { GetClassNameW(self.window, &mut buffer) };
        let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
        let class = String::from_utf16_lossy(buffer.get(..length).unwrap_or_default());
        is_kairo_window(&class, self.pid, own_pid)
    }
}

/// Whether each side button ([`Side::BOTH`]'s order) is down now: the high bit of
/// `GetAsyncKeyState` only, never the low bit, which every caller shares (cookbook §7.2). While
/// an elevated window is in front, Windows (UIPI) answers "up".
pub fn side_buttons_down() -> [bool; 2] {
    Side::BOTH.map(|side| {
        // SAFETY: reads the state of one side button: `Side::vk` gives VK_XBUTTON1 or
        // VK_XBUTTON2 and nothing else; no pointer is passed.
        let state = unsafe { GetAsyncKeyState(i32::from(side.vk())) };
        state < 0
    })
}

/// A periodic high-resolution waitable timer (cookbook §7.2: 8 ms,
/// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`), for the side buttons' poll.
pub struct PollTimer(Owned<HANDLE>);

impl PollTimer {
    /// A timer that fires every `period_ms`, from `period_ms` from now.
    pub fn new(period_ms: u32) -> Result<PollTimer, String> {
        let period = i32::try_from(period_ms).map_err(|_| "the timer's period".to_owned())?;
        // SAFETY: no attributes and no name; the handle is ours.
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .map_err(|e| format!("the high-resolution timer: {e}"))?;
        // SAFETY: CreateWaitableTimerExW returned a handle that only we own; Owned closes it.
        let timer = PollTimer(unsafe { Owned::new(handle) });
        // Negative: relative to now, in 100 ns.
        let due = -i64::from(period) * 10_000;
        // SAFETY: our own timer; `due` outlives the call; no completion routine.
        unsafe { SetWaitableTimer(*timer.0, &due, period, None, None, false) }
            .map_err(|e| format!("the timer: {e}"))?;
        Ok(timer)
    }
}

/// What ended a [`wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// The timer fired.
    Timer,
    /// A message is waiting.
    Message,
    /// The time ran out.
    Timeout,
    /// The wait failed.
    Failed,
}

/// Waits up to `ms` for `timer` or for a message to this thread, even one already seen.
pub fn wait(timer: &PollTimer, ms: u32) -> Wake {
    let handles = [*timer.0];
    // SAFETY: waits on our own timer, or for this thread's messages, for at most `ms`; the
    // handle array outlives the call.
    let woke = unsafe {
        MsgWaitForMultipleObjectsEx(Some(&handles), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    if woke == WAIT_OBJECT_0 {
        Wake::Timer
    } else if woke.0 == WAIT_OBJECT_0.0 + 1 {
        Wake::Message
    } else if woke == WAIT_TIMEOUT {
        Wake::Timeout
    } else {
        Wake::Failed
    }
}

/// The values of AMD's keys, in [`Key::ALL`]'s order, read only.
pub fn read_amd_keys() -> [Read; Key::ALL.len()] {
    Key::ALL.map(|key| {
        let root = match key {
            Key::Machine => HKEY_LOCAL_MACHINE,
            Key::User | Key::Toggles => HKEY_CURRENT_USER,
        };
        read_key(root, key.path())
    })
}

/// `HKCU\Software\AMD\DVR\HotkeysDisabled`, if it is there as a DWORD. `RegGetValueW` opens the
/// key for reading only.
pub fn amd_hotkeys_disabled() -> Option<u32> {
    let mut value = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: both strings outlive the call; RRF_RT_REG_DWORD refuses anything but a DWORD, which
    // fits in `value`, whose size is passed; no type is asked for.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(Key::User.path()),
            &HSTRING::from(amd::HOTKEYS_DISABLED),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    (read == ERROR_SUCCESS).then_some(value)
}

/// The values of `path` under `root` (its 64-bit view), up to [`amd::MAX_VALUES`] values and
/// [`amd::MAX_DATA`] bytes each. The key is opened with `KEY_QUERY_VALUE` only.
fn read_key(root: HKEY, path: &str) -> Read {
    let path = HSTRING::from(path);
    let mut key = HKEY::default();
    // SAFETY: opens the key to read its values only; `path` outlives the call and `key` is a
    // valid place for the handle.
    let opened = unsafe {
        RegOpenKeyExW(
            root,
            &path,
            None,
            KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if opened == ERROR_FILE_NOT_FOUND {
        return Read::Absent;
    }
    if opened != ERROR_SUCCESS {
        return Read::Unreadable(opened.to_hresult().0);
    }
    // SAFETY: RegOpenKeyExW succeeded, so the handle is ours alone; Owned closes it.
    let key = unsafe { Owned::new(key) };
    match read_values(*key) {
        Ok(values) => Read::Values(values),
        Err(code) => Read::Unreadable(code),
    }
}

/// The open `key`'s values; an error as an HRESULT.
fn read_values(key: HKEY) -> Result<Vec<RawValue>, i32> {
    let mut count = 0_u32;
    let mut longest_name = 0_u32;
    // SAFETY: our open key; the two out pointers are locals and the others are null, which the
    // call accepts.
    let info = unsafe {
        RegQueryInfoKeyW(
            key,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&mut count),
            Some(&mut longest_name),
            None,
            None,
            None,
        )
    };
    if info != ERROR_SUCCESS {
        return Err(info.to_hresult().0);
    }
    let mut values = Vec::new();
    for index in 0..count.min(amd::MAX_VALUES) {
        // The longest name and its NUL.
        let mut name = vec![0_u16; longest_name as usize + 1];
        let mut name_len = u32::try_from(name.len()).unwrap_or(u32::MAX);
        let mut size = 0_u32;
        // SAFETY: `name` holds `name_len` UTF-16 units and the call writes at most that many,
        // its NUL included; `size` is a local; with no data pointer, only the data's size is
        // read.
        let listed = unsafe {
            RegEnumValueW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                Some(&mut size),
            )
        };
        if listed == ERROR_NO_MORE_ITEMS {
            break;
        }
        if listed != ERROR_SUCCESS {
            return Err(listed.to_hresult().0);
        }
        let text = String::from_utf16_lossy(name.get(..name_len as usize).unwrap_or_default());
        // RegEnumValueW wrote the name's NUL after it, so `name` names the value as it is.
        if let Some(value) = read_value(key, &name, text, size)? {
            values.push(value);
        }
    }
    Ok(values)
}

/// The value named by the NUL-terminated `name` (`text` as a string), `size` bytes when it was
/// listed: its bytes when there are at most [`amd::MAX_DATA`], otherwise its size alone. `None`
/// if it is gone since.
fn read_value(key: HKEY, name: &[u16], text: String, size: u32) -> Result<Option<RawValue>, i32> {
    let mut kind = REG_VALUE_TYPE::default();
    let mut len = size;
    let mut data = vec![0_u8; (size as usize).max(1)];
    let too_large = size as usize > amd::MAX_DATA;
    // SAFETY: `name` is NUL-terminated and outlives the call; `data` holds at least `len`
    // bytes and the call writes at most `len`; `kind` and `len` are locals. A value too large
    // is asked for its type and size only, with no data pointer.
    let read = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            (!too_large).then_some(data.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if read == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    // ERROR_MORE_DATA: it grew since it was listed, and is reported by its size alone.
    if read != ERROR_SUCCESS && read != ERROR_MORE_DATA {
        return Err(read.to_hresult().0);
    }
    if too_large || read == ERROR_MORE_DATA {
        data.clear();
    } else {
        data.truncate(len as usize);
    }
    Ok(Some(RawValue {
        name: text,
        kind: kind.0,
        data,
        size: len as usize,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::binding::{HOTKEY_ALREADY_REGISTERED, Mods, WINUSER_NAMES, vk};
    use windows::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;
    use windows::Win32::System::Registry::{
        REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

    /// Whether CI says it has a desktop (`KAIRO_CI_DESKTOP`, set by Windows CI's test step, as
    /// for kairo-window's cover tests): there a refusal fails, since a passing test's report
    /// never shows.
    fn on_ci_desktop() -> bool {
        std::env::var_os("KAIRO_CI_DESKTOP").is_some()
    }

    /// Reports `why` and skips the test, or fails it on CI's desktop.
    fn skip(why: &str) {
        assert!(!on_ci_desktop(), "KAIRO_CI_DESKTOP is set: {why}");
        eprintln!("{why}: reported, not failed");
    }

    #[test]
    fn the_pure_parts_constants_are_windows() {
        for (ours, theirs) in [
            (vk::F1, VK_F1),
            (vk::F6, VK_F6),
            (vk::F8, VK_F8),
            (vk::F12, VK_F12),
            (vk::F24, VK_F24),
            (vk::XBUTTON1, VK_XBUTTON1),
            (vk::XBUTTON2, VK_XBUTTON2),
        ] {
            assert_eq!(ours, theirs.0);
        }
        for (ours, theirs) in [
            (flags::ALT, MOD_ALT),
            (flags::CONTROL, MOD_CONTROL),
            (flags::SHIFT, MOD_SHIFT),
            (flags::WIN, MOD_WIN),
            (flags::NOREPEAT, MOD_NOREPEAT),
        ] {
            assert_eq!(ours, theirs.0);
        }
        assert_eq!(
            HOTKEY_ALREADY_REGISTERED,
            ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult().0
        );
        for (ours, theirs) in [
            (amd::kind::SZ, REG_SZ),
            (amd::kind::EXPAND_SZ, REG_EXPAND_SZ),
            (amd::kind::BINARY, REG_BINARY),
            (amd::kind::DWORD, REG_DWORD),
            (amd::kind::MULTI_SZ, REG_MULTI_SZ),
            (amd::kind::QWORD, REG_QWORD),
        ] {
            assert_eq!(ours, theirs.0);
        }
    }

    #[test]
    fn the_winuser_names_are_windows() {
        macro_rules! codes {
            ($($name:ident)*) => { [$((stringify!($name), $name.0)),*] };
        }
        let windows = codes!(
            VK_BACK VK_CLEAR VK_CAPITAL VK_PRIOR VK_NEXT VK_SELECT VK_PRINT VK_EXECUTE VK_SNAPSHOT
            VK_HELP VK_APPS VK_SLEEP VK_MULTIPLY VK_ADD VK_SEPARATOR VK_SUBTRACT VK_DECIMAL
            VK_DIVIDE VK_NUMLOCK VK_SCROLL VK_BROWSER_BACK VK_BROWSER_FORWARD VK_BROWSER_REFRESH
            VK_BROWSER_STOP VK_BROWSER_SEARCH VK_BROWSER_FAVORITES VK_BROWSER_HOME VK_VOLUME_MUTE
            VK_VOLUME_DOWN VK_VOLUME_UP VK_MEDIA_NEXT_TRACK VK_MEDIA_PREV_TRACK VK_MEDIA_STOP
            VK_MEDIA_PLAY_PAUSE VK_OEM_1 VK_OEM_PLUS VK_OEM_COMMA VK_OEM_MINUS VK_OEM_PERIOD
            VK_OEM_2 VK_OEM_3 VK_OEM_4 VK_OEM_5 VK_OEM_6 VK_OEM_7
        );
        let ours = WINUSER_NAMES.map(|(name, code)| (format!("VK_{name}"), code));
        assert_eq!(ours, windows.map(|(name, code)| (name.to_owned(), code)));
    }

    #[test]
    fn a_chord_registers_is_in_use_twice_and_goes_with_its_window() {
        // A chord nothing else uses: Ctrl+Alt+Shift+F24.
        let chord = Chord::new(
            Mods {
                ctrl: true,
                alt: true,
                shift: true,
                ..Mods::NONE
            },
            vk::F24,
        );
        let mut window = match MessageWindow::new() {
            Ok(window) => window,
            Err(why) => return skip(&format!("no message-only window ({why})")),
        };
        match window.register(0xB001, &chord) {
            Status::Registered => {}
            other => return skip(&format!("Ctrl+Alt+Shift+F24 didn't register: {other:?}")),
        }
        // Held already, by this window under another id, the chord is in use: Windows' real
        // ERROR_HOTKEY_ALREADY_REGISTERED.
        assert_eq!(window.register(0xB002, &chord), Status::InUse);
        assert!(window.unregister(0xB001));
        assert!(!window.unregister(0xB001));
        assert_eq!(window.register(0xB002, &chord), Status::Registered);
        // Registering an id again replaces it rather than stacking it.
        assert_eq!(window.register(0xB002, &chord), Status::Registered);
        // A reserved chord is never tried.
        assert_eq!(
            window.register(0xB003, &Chord::new(Mods::NONE, vk::F12)),
            Status::Reserved
        );
        drop(window);
        // Its window gone, the chord is free again.
        let mut again = MessageWindow::new().unwrap();
        assert_eq!(again.register(0xB004, &chord), Status::Registered);
    }

    #[test]
    fn messages_are_stamped_and_others_dispatched() {
        let window = match MessageWindow::new() {
            Ok(window) => window,
            Err(why) => return skip(&format!("no message-only window ({why})")),
        };
        // Drain whatever came with the window.
        while next_message().is_some() {}
        let before = now_hns();
        // SAFETY: posts an application message to our own window; no pointer is passed.
        unsafe { PostMessageW(Some(window.hwnd), WM_APP + 1, WPARAM(7), LPARAM(0)) }.unwrap();
        let message = next_message().unwrap();
        assert_eq!(message.hotkey, None);
        assert!(message.t_hns >= before);
        assert_eq!(next_message(), None);
    }

    #[test]
    fn key_names_come_from_the_layout() {
        let name = key_name(vk::F8).unwrap();
        assert!(name.contains('8'), "{name}");
        assert!(key_name(vk::F6).is_some_and(|n| n.contains('6')));
    }

    #[test]
    fn elevation_is_read_from_the_token() {
        let own = own_elevation();
        assert_ne!(own, Elevation::Unknown);
        assert_eq!(elevation_of(std::process::id()), own);
        assert_eq!(elevation_of(0), Elevation::Unknown);
        // Whatever is in front (if anything), asking about it works and names nothing.
        if let Some(window) = foreground() {
            let _ = elevation_of(window.pid);
            let _ = window.is_kairo(std::process::id());
        }
        // Nobody presses a side button on CI.
        assert_eq!(side_buttons_down(), [false, false]);
    }

    #[test]
    fn the_poll_timer_fires_every_8_ms() {
        let timer = PollTimer::new(8).unwrap();
        let mut fired = Vec::new();
        while fired.len() < 42 {
            match wait(&timer, 1_000) {
                Wake::Timer => fired.push(now_hns()),
                Wake::Message => while next_message().is_some() {},
                other => panic!("{other:?}"),
            }
        }
        // The median of 41 gaps, so a busy machine's few late ones don't matter.
        let mut gaps: Vec<i64> = fired.windows(2).map(|pair| pair[1] - pair[0]).collect();
        gaps.sort_unstable();
        let median_hns = gaps[gaps.len() / 2];
        assert!((60_000..120_000).contains(&median_hns), "{gaps:?}");
    }

    #[test]
    fn the_registry_is_read_by_name_and_absent_keys_are_absent() {
        let read = read_key(
            HKEY_LOCAL_MACHINE,
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
        );
        let Read::Values(values) = read else {
            panic!("{read:?}");
        };
        let build: Vec<&RawValue> = values.iter().filter(|v| v.name == "CurrentBuild").collect();
        assert_eq!(build.len(), 1);
        assert_eq!(build[0].kind, amd::kind::SZ);
        assert_eq!(build[0].data.len(), build[0].size);
        assert!(build[0].size >= 2);
        assert_eq!(
            read_key(
                HKEY_LOCAL_MACHINE,
                "SOFTWARE\\Kairo hotkey probe test, never made"
            ),
            Read::Absent
        );
        // AMD's keys are absent on a runner, or read; never unreadable.
        for read in read_amd_keys() {
            assert!(!matches!(read, Read::Unreadable(_)));
        }
        let _ = amd_hotkeys_disabled();
    }
}
