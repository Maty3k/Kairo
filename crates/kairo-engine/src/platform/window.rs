// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine's hidden window. Nobody ever sees it, but it is an ordinary top-level window: one
//! that is only for messages hears neither of the PC's sleep nor of Windows' end (cookbook §7.1).

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use kairo_window::platform::now_hns;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, ERROR_INVALID_DATA, HANDLE, HWND, LPARAM, LRESULT, WIN32_ERROR,
    WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
    UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSDisconnected,
    WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
    WTSSessionInfoEx, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::SystemServices::{GUID_SESSION_DISPLAY_STATUS, PowerMonitorOff};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW,
    PostMessageW, QS_ALLINPUT, RegisterClassW, WM_APP, WM_CLOSE, WM_ENDSESSION, WM_HOTKEY,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{Error, PCWSTR, PWSTR, w};

use crate::service::{Change, SaveKey};

/// The window's class. Like every window of Kairo's, it begins with "Kairo".
pub(super) const CLASS: PCWSTR = w!("KairoEngine");
/// The id of the key, the only one of this window.
pub(super) const KEY: i32 = 1;
/// The message of [`Window::waker`].
const WOKEN: u32 = WM_APP + 1;
/// The message of [`Window::seer`], with the time of the press.
const SEEN: u32 = WM_APP + 2;

/// What the window hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// The key was pressed.
    Pressed {
        /// When, QPC time in 100 ns.
        at_hns: i64,
    },
    /// The engine saw it go down: another thread used the [`Window::seer`].
    Seen {
        /// When, QPC time in 100 ns.
        at_hns: i64,
    },
    /// Something about the session or the screens is different now.
    Changed(Change),
    /// The PC has woken up.
    Awake,
    /// Somebody wants the program to close, such as `taskkill`.
    Close,
    /// Windows wants to end, or the user to sign out.
    WindowsAsks,
    /// It does. Once the listener has returned, the process can be gone at any moment.
    WindowsEnds,
    /// It doesn't after all.
    WindowsStays,
    /// Another thread used the [`Window::waker`].
    Woken,
}

/// Who hears what the window is told.
pub type Listener = Rc<dyn Fn(Message)>;

thread_local! {
    /// This thread's window's.
    static LISTENER: RefCell<Option<Listener>> = const { RefCell::new(None) };
}

/// The window, on the thread that made it. When it is dropped, everything it asked Windows for
/// goes with it.
pub struct Window {
    hwnd: HWND,
    /// The window again, for other threads, and 0 once it has gone.
    shared: Arc<AtomicIsize>,
    has_key: Cell<bool>,
    hears_lock: Cell<bool>,
    hears_screens: Cell<Option<HPOWERNOTIFY>>,
}

impl Window {
    /// Makes the window. It is never shown.
    pub fn new() -> Result<Window, String> {
        let failed = |error: Error| format!("the hidden window: {}", error.code());
        // SAFETY: a null name asks for this program's own module handle.
        let module = unsafe { GetModuleHandleW(None) }.map_err(failed)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: `class` is complete and outlives the call, which copies it.
        if unsafe { RegisterClassW(&class) } == 0 {
            let error = Error::from_thread();
            if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(failed(error));
            }
        }
        // SAFETY: the class is registered, and its window procedure lets no panic through. The
        // title is what Windows shows if it has to wait for the engine at its end.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS,
                w!("Kairo"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            )
        }
        .map_err(failed)?;
        Ok(Window {
            hwnd,
            shared: Arc::new(AtomicIsize::new(hwnd.0 as isize)),
            has_key: Cell::new(false),
            hears_lock: Cell::new(false),
            hears_screens: Cell::new(None),
        })
    }

    /// From now on, `listener` hears what the window is told. It can be called again while it
    /// still deals with something, because some of what it asks Windows for brings a message.
    pub fn listen(&self, listener: Listener) {
        let before = LISTENER.replace(Some(listener));
        drop(before);
    }

    /// Wakes the window's thread, from any thread: the listener hears [`Message::Woken`].
    pub fn waker(&self) -> impl Fn() + Send + Sync + 'static {
        let post = self.poster(WOKEN);
        move || post(0)
    }

    /// Tells the window's thread, from any thread, that the key went down at this time, QPC time in
    /// 100 ns: the listener hears [`Message::Seen`].
    pub fn seer(&self) -> impl Fn(i64) + Send + Sync + 'static {
        self.poster(SEEN)
    }

    fn poster(&self, message: u32) -> impl Fn(i64) + Send + Sync + 'static {
        let window = Arc::clone(&self.shared);
        move |number| {
            let window = window.load(Ordering::Acquire);
            if window != 0 {
                let (window, number) = (HWND(window as *mut _), LPARAM(number as isize));
                // SAFETY: posts numbers of our own to our own window. No pointer is passed.
                let _ = unsafe { PostMessageW(Some(window), message, WPARAM(0), number) };
            }
        }
    }

    /// Asks for the key. Holding it down is one press. The error is Windows' own, 1409 if another
    /// program has it.
    pub fn take_key(&self, key: SaveKey) -> Result<(), u32> {
        let modifiers = HOT_KEY_MODIFIERS(key.modifiers) | MOD_NOREPEAT;
        // SAFETY: our own window, on the thread that made it; no pointer is passed.
        unsafe { RegisterHotKey(Some(self.hwnd), KEY, modifiers, key.vk) }.map_err(code)?;
        self.has_key.set(true);
        Ok(())
    }

    /// Asks to hear when this session is locked, unlocked, left or entered, and says how it is.
    /// Right after the user has signed in, Windows can refuse this (cookbook §7.1).
    pub fn hear_lock(&self) -> Result<[Change; 2], u32> {
        if !self.hears_lock.get() {
            // SAFETY: our own window; no pointer is passed. `drop` takes it back.
            unsafe { WTSRegisterSessionNotification(self.hwnd, NOTIFY_FOR_THIS_SESSION) }
                .map_err(code)?;
            self.hears_lock.set(true);
        }
        // Only now, so that no change is missed in between.
        session()
    }

    /// Asks to hear when the screens go off and on. The first message says how they are now. That
    /// isn't in Microsoft's page: GitHub's Windows Server 2025 posted it at once, also when asked
    /// anew (2026-12-26).
    pub fn hear_screens(&self) -> Result<(), u32> {
        self.forget_screens();
        let window = HANDLE(self.hwnd.0);
        // SAFETY: our own window, and the setting's id outlives the call.
        let screens = unsafe {
            RegisterPowerSettingNotification(
                window,
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        self.hears_screens.set(Some(screens.map_err(code)?));
        Ok(())
    }

    fn forget_screens(&self) {
        if let Some(screens) = self.hears_screens.take() {
            // SAFETY: what `hear_screens` got, once.
            let _ = unsafe { UnregisterPowerSettingNotification(screens) };
        }
    }

    /// Asks Windows to wait for the engine at its end, and says why, or says that it no longer has
    /// to. Windows shows the text if that takes more than a few seconds.
    pub fn hold_windows_end(&self, on: bool) {
        // SAFETY: our own window, on the thread that made it, as both calls want; the text lives
        // as long as the program. Without a reason to take away, the second one only fails.
        let _ = unsafe {
            if on {
                ShutdownBlockReasonCreate(self.hwnd, w!("A clip is being saved."))
            } else {
                ShutdownBlockReasonDestroy(self.hwnd)
            }
        };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.shared.store(0, Ordering::Release);
        if self.has_key.get() {
            // SAFETY: as in `take_key`, which got it.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), KEY) };
        }
        self.forget_screens();
        if self.hears_lock.get() {
            // SAFETY: our own window, registered once, and still there, as the page of
            // WTSUnRegisterSessionNotification asks.
            let _ = unsafe { WTSUnRegisterSessionNotification(self.hwnd) };
        }
        // SAFETY: our own window, once, on the thread that made it.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Waits for messages to this thread, for at most `limit`, and gives those that are there to their
/// windows.
pub fn dispatch(limit: Duration) {
    let ms = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: waits for this thread's messages only, with a limit.
    unsafe { MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    let mut message = MSG::default();
    // SAFETY: this thread's own queue; `message` is ours.
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        // SAFETY: PeekMessageW filled `message` in.
        unsafe { DispatchMessageW(&message) };
    }
}

/// The window's procedure.
///
/// # Safety
///
/// The parameters belong to the message, as Windows passes them. It runs on the window's thread.
pub(super) unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Before anything else, because this is where a clip ends.
    let now_hns = now_hns();
    // SAFETY: the caller's promise.
    let Some(heard) = (unsafe { read(message, wparam, lparam, now_hns) }) else {
        // SAFETY: Windows' own way with a message to our window.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    // A panic must never reach Windows. The listener isn't borrowed while it runs: the next message
    // can come before it is done.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(listener) = LISTENER.with_borrow(Option::clone) {
            listener(heard);
        }
    }));
    // Yes, Windows may end, and yes, the news about the power was heard. The others want a 0.
    LRESULT(matches!(message, WM_QUERYENDSESSION | WM_POWERBROADCAST).into())
}

/// What a message says, if it is one that the engine listens to.
///
/// # Safety
///
/// The parameters belong to the message, as Windows passes them to a window procedure.
unsafe fn read(message: u32, wparam: WPARAM, lparam: LPARAM, now_hns: i64) -> Option<Message> {
    // The codes of the messages below fit in 32 bits.
    let what = wparam.0 as u32;
    Some(match message {
        WM_HOTKEY if wparam.0 == KEY as usize => Message::Pressed { at_hns: now_hns },
        WM_WTSSESSION_CHANGE => Message::Changed(match what {
            WTS_SESSION_LOCK => Change::Locked(true),
            WTS_SESSION_UNLOCK => Change::Locked(false),
            WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => Change::Connected(true),
            WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => Change::Connected(false),
            _ => return None,
        }),
        WM_POWERBROADCAST => match what {
            PBT_APMSUSPEND => Message::Changed(Change::Asleep(true)),
            // The first comes each time the PC wakes up, the second once somebody uses it.
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Message::Awake,
            // SAFETY: this is what comes with it.
            PBT_POWERSETTINGCHANGE => Message::Changed(unsafe { screens(lparam) }?),
            _ => return None,
        },
        WM_CLOSE => Message::Close,
        WM_QUERYENDSESSION => Message::WindowsAsks,
        WM_ENDSESSION if wparam.0 != 0 => Message::WindowsEnds,
        WM_ENDSESSION => Message::WindowsStays,
        WOKEN => Message::Woken,
        SEEN => Message::Seen {
            at_hns: lparam.0 as i64,
        },
        _ => return None,
    })
}

/// Whether the screens are on, if that is the setting that has changed.
///
/// # Safety
///
/// `lparam` comes with `PBT_POWERSETTINGCHANGE`: it points to a `POWERBROADCAST_SETTING`, which has
/// as much data as it says.
unsafe fn screens(lparam: LPARAM) -> Option<Change> {
    let setting = lparam.0 as *const POWERBROADCAST_SETTING;
    if setting.is_null() {
        return None;
    }
    // SAFETY: the caller's promise, and the data is read only if there is enough of it. A
    // reference would end after the struct's one byte of data, so this reads through the pointer.
    unsafe {
        let ours = (*setting).PowerSetting == GUID_SESSION_DISPLAY_STATUS
            && (*setting).DataLength as usize >= size_of::<i32>();
        ours.then(|| {
            let state = (&raw const (*setting).Data).cast::<i32>().read_unaligned();
            Change::ScreensOn(state != PowerMonitorOff.0)
        })
    }
}

/// Whether this session is locked, and whether a screen shows it.
fn session() -> Result<[Change; 2], u32> {
    let mut answer = PWSTR::null();
    let mut size = 0_u32;
    // SAFETY: two places of ours for the answer, which is freed below.
    unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut answer,
            &mut size,
        )
    }
    .map_err(code)?;
    let whole = !answer.is_null() && size as usize >= size_of::<WTSINFOEXW>();
    // SAFETY: for this question the answer is a WTSINFOEXW, and there is all of it.
    let info = whole.then(|| unsafe { answer.0.cast::<WTSINFOEXW>().read_unaligned() });
    // SAFETY: frees what Windows allocated for the answer, once.
    unsafe { WTSFreeMemory(answer.0.cast()) };
    let info = info.filter(|info| info.Level == 1);
    let info = info.ok_or(ERROR_INVALID_DATA.0)?;
    // SAFETY: at level 1 this is what the union holds, and it is its only member.
    let info = unsafe { info.Data.WTSInfoExLevel1 };
    // The flags can also say that Windows doesn't know. Then a message will.
    Ok([
        Change::Locked(info.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK),
        Change::Connected(info.SessionState != WTSDisconnected),
    ])
}

/// Windows' error as the number that its documentation has.
fn code(error: Error) -> u32 {
    WIN32_ERROR::from_error(&error).map_or(error.code().0 as u32, |error| error.0)
}
