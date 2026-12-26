// SPDX-License-Identifier: GPL-3.0-or-later
//! The Windows calls `run` needs (docs/research/16-verify-testbed/README.md §8.3 phase 0): no
//! error dialog from a child that can't load a DLL, the free space in the logs folder, and a
//! count of running processes by image name, to refuse a second FFmpeg (one hardware encoder
//! session at a time, M1:94). The snapshot lists processes only and reads their image names; no
//! other process is ever opened (CLAUDE.md). For `ddagrab`, a count of the windows that lie over
//! the testbed's (§8.4), by place alone. For `compare`, the window in front: whose it is and what
//! it covers, never its title. The displays stay on through `kairo-window`'s `KeepDisplayOn`,
//! which the testbed uses too (research 17 §3.1).

use std::io;
use std::path::Path;

use kairo_display::Rect;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GetForegroundWindow, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible,
};
use windows::core::HSTRING;

use crate::capture::overlap;

/// `CreateProcess`'s flag for a console program with no console window: FFmpeg, kairo-verify
/// and kairo-tone, started from a hidden job, must never show one on the owner's screen.
pub const CREATE_NO_WINDOW: u32 = windows::Win32::System::Threading::CREATE_NO_WINDOW.0;

/// No critical-error or fault dialog for this process and the children it starts, which
/// inherit the mode: a child that can't find a DLL then exits with an error code instead of
/// leaving a dialog on the owner's screen.
pub fn no_error_dialogs() {
    // SAFETY: sets this process's error mode; no pointer is passed.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
}

/// The bytes free to this account on the volume of `dir`.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let mut free = 0_u64;
    let name = HSTRING::from(dir.as_os_str());
    // SAFETY: `name` lives across the call; the one out pointer is to a local u64 and the
    // others are null, which the call accepts.
    unsafe { GetDiskFreeSpaceExW(&name, Some(&raw mut free), None, None) }
        .map_err(io::Error::other)?;
    Ok(free)
}

/// A snapshot handle, closed on drop.
struct Snapshot(HANDLE);

impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateToolhelp32Snapshot and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Calls `each` with the id and the image name of every running process, out of one snapshot.
fn each_process(mut each: impl FnMut(u32, &str)) -> io::Result<()> {
    // SAFETY: a process snapshot of the whole system; the handle is closed by `Snapshot`.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map(Snapshot)
        .map_err(io::Error::other)?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: `entry` is a PROCESSENTRY32W with dwSize set, as the call requires.
    let mut more = unsafe { Process32FirstW(snapshot.0, &raw mut entry) }.is_ok();
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        each(entry.th32ProcessID, &name);
        // SAFETY: as above, the same entry.
        more = unsafe { Process32NextW(snapshot.0, &raw mut entry) }.is_ok();
    }
    Ok(())
}

/// How many running processes have the image name `image` (any case). Only the names are read,
/// and none is kept or logged.
pub fn count_processes_named(image: &str) -> io::Result<usize> {
    let mut count = 0;
    each_process(|_, name| count += usize::from(name.eq_ignore_ascii_case(image)))?;
    Ok(count)
}

/// Whether the process `pid` runs and has the image name `image` (any case).
pub fn is_named(pid: u32, image: &str) -> bool {
    let mut found = false;
    let listed = each_process(|id, name| found |= id == pid && name.eq_ignore_ascii_case(image));
    listed.is_ok() && found
}

/// The window in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Front {
    /// Its handle.
    pub window: isize,
    /// The process it belongs to.
    pub pid: u32,
}

/// The window in front, if there is one: Windows names none for a moment while the front changes,
/// and on the sign-in screen.
pub fn front() -> Option<Front> {
    // SAFETY: no preconditions; the result may be null.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return None;
    }
    let mut pid = 0;
    // SAFETY: `pid` is ours; for a window that has gone meanwhile the call writes nothing.
    unsafe { GetWindowThreadProcessId(window, Some(&raw mut pid)) };
    (pid != 0).then_some(Front {
        window: window.0 as isize,
        pid,
    })
}

/// What `window` covers, in desktop pixels; `None` once it has gone.
pub fn place_of(window: isize) -> Option<Rect> {
    place(HWND(window as *mut _))
}

/// The most windows a look goes through. The z-order can change under it, so it needs an end.
const WALK_MAX: usize = 10_000;

/// How many windows lie over `window`, a top-level window: above it in the z-order, shown, and
/// sharing a pixel with it. Each is asked for its place and whether it is shown, never for its
/// title, class or process. `None` if it can't be told: `window` has gone.
pub fn windows_over(window: isize) -> Option<usize> {
    // A window that goes while the walk stands on it breaks the walk, which then starts again.
    (0..3).find_map(|_| walk(HWND(window as *mut _)))
}

fn walk(window: HWND) -> Option<usize> {
    let own = place(window)?;
    let mut count = 0;
    let mut at = window;
    for _ in 0..WALK_MAX {
        // SAFETY: takes a handle, which may name a window that has gone: the call then fails.
        let Ok(above) = (unsafe { GetWindow(at, GW_HWNDPREV) }) else {
            // Nothing above it, unless it has just gone.
            // SAFETY: asks whether the handle still names a window.
            return unsafe { IsWindow(Some(at)) }.as_bool().then_some(count);
        };
        if shown(above) && place(above).is_some_and(|other| overlap(own, other)) {
            count += 1;
        }
        at = above;
    }
    None
}

/// What a window covers, in desktop pixels. `GetWindowRect` alone would add its invisible resize
/// borders, which reach a few pixels onto the next monitor when it lies against that edge.
fn place(window: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: the attribute is a RECT; `rect` is ours, and its size is passed.
    let visible = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if visible.is_err() {
        // SAFETY: `rect` is ours; the call reads any window's place by its handle.
        unsafe { GetWindowRect(window, &mut rect) }.ok()?;
    }
    Some(Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

/// Whether a window is shown: visible, and not cloaked, as Windows keeps the shell's own windows
/// and suspended apps' while they're out of sight. One that won't say counts as shown.
fn shown(window: HWND) -> bool {
    // SAFETY: reads a flag of any window by its handle.
    if !unsafe { IsWindowVisible(window) }.as_bool() {
        return false;
    }
    let mut cloaked = 0_u32;
    // SAFETY: the attribute is a u32; `cloaked` is ours, and its size is passed.
    let read = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_err() || cloaked == 0
}

/// The window behind all others, which covers the first screen.
#[cfg(test)]
pub(crate) fn whole_screen() -> isize {
    // SAFETY: no preconditions.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() }.0 as isize
}

/// The desktop, for one test at a time: one test's windows would lie over another's.
#[cfg(test)]
pub(crate) fn desktop() -> std::sync::MutexGuard<'static, ()> {
    use std::sync::{Mutex, PoisonError};
    static DESKTOP: Mutex<()> = Mutex::new(());
    DESKTOP.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_window::platform::{CaptureExclusion, Cover, Frame, Window};

    #[test]
    fn only_shown_windows_above_and_over_it_count() {
        let _alone = desktop();
        kairo_display::make_dpi_aware();
        let display = kairo_display::targets()
            .ok()
            .and_then(|t| Some(t.first()?.rect));
        let Some(d) = display.filter(|r| r.width() >= 400 && r.height() >= 200) else {
            // CI says it has a desktop (as kairo-window's tests): there this must run.
            assert!(std::env::var_os("KAIRO_CI_DESKTOP").is_none());
            return eprintln!("no usable desktop here: reported, not failed");
        };
        // 200 pixels square, `x` from the display's left edge.
        let square = |x: i32| Rect {
            left: d.left + x,
            top: d.top,
            right: d.left + x + 200,
            bottom: d.top + 200,
        };
        // Covers, since Windows puts each new one on top. It doesn't always lift a window that is there
        // already: not while another program's is in front, unless this one may take the front.
        let show = |x: i32| Cover::show(square(x), CaptureExclusion::Off).unwrap();
        let look = || {
            let window = show(0);
            let alone = windows_over(window.hwnd());
            // A later one lies over it only where they share pixels.
            let _beside = show(200);
            let one_beside = windows_over(window.hwnd());
            let _over = show(199);
            let one_over = windows_over(window.hwnd());
            // The last, in the first one's place, has them all below it.
            let last = show(0);
            [alone, one_beside, one_over, windows_over(last.hwnd())]
        };
        // Another program's window may come or go between two counts: then all of it once more.
        let mut seen = Vec::new();
        let right = (0..5).any(|_| {
            let counts = look();
            seen.push(counts);
            let n = counts[0];
            n.is_some() && counts == [n, n, n.map(|n| n + 1), n]
        });
        assert!(right, "{seen:?}");
        let gone = show(0).hwnd();
        assert_eq!(windows_over(gone), None, "gone");
    }

    /// What lies over `window`: class, extended style, place and program.
    fn who_is_over(window: isize) -> Vec<String> {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetClassNameW, GetWindowLongW};
        let own = place(HWND(window as *mut _)).unwrap();
        let mut found = Vec::new();
        let mut at = HWND(window as *mut _);
        while let Ok(above) = unsafe { GetWindow(at, GW_HWNDPREV) } {
            at = above;
            let Some(r) = place(above).filter(|r| shown(above) && overlap(own, *r)) else {
                continue;
            };
            let mut class = [0_u16; 128];
            let len = unsafe { GetClassNameW(above, &mut class) }.max(0) as usize;
            let style = unsafe { GetWindowLongW(above, GWL_EXSTYLE) };
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(above, Some(&raw mut pid)) };
            let mut image = String::new();
            let _ = each_process(|id, name| if id == pid { image = name.to_owned() });
            let class = String::from_utf16_lossy(&class[..len]);
            found.push(format!("{class} {style:#x} {},{},{},{} {image}", r.left, r.top, r.right, r.bottom));
        }
        found
    }

    #[test]
    fn zz_diagnose() {
        use kairo_window::platform::{foreground_lock_timeout_ms, idle_ms};
        let _alone = desktop();
        kairo_display::make_dpi_aware();
        let d = kairo_display::targets().unwrap().first().unwrap().rect;
        let square = |x: i32| Rect {
            left: d.left + x,
            top: d.top,
            right: d.left + x + 200,
            bottom: d.top + 200,
        };
        let start = std::time::Instant::now();
        let long: u64 = std::env::var("DIAG_S").unwrap().parse().unwrap();
        while start.elapsed().as_secs() < long {
            let up = unsafe { windows::Win32::System::SystemInformation::GetTickCount() } / 1000;
            let (idle, lock) = (idle_ms() / 1000, foreground_lock_timeout_ms() / 1000);
            let mut image = String::new();
            if let Some(f) = front() {
                let _ = each_process(|id, name| if id == f.pid { image = name.to_owned() });
            }
            let window = Window::create("KairoHarnessTest", "t", Frame::Popup, d.left, d.top, 200, 200).unwrap();
            window.show(false);
            let count = || windows_over(window.hwnd()).map_or(-1, |n| n as i64);
            let plain = count();
            assert!(window.keep_on_top());
            let before = count();
            let first = who_is_over(window.hwnd());
            let beside = Cover::show(square(200), CaptureExclusion::Off).unwrap();
            let with_beside = count();
            let over = Cover::show(square(199), CaptureExclusion::Off).unwrap();
            let with_over = count();
            let overs_own = windows_over(over.hwnd());
            let raised = window.keep_on_top();
            let style = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(HWND(window.hwnd() as *mut _), windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) };
            let back = count();
            let last = who_is_over(window.hwnd());
            drop(over);
            let gone = count();
            drop(beside);
            eprintln!(
                "DIAG process {} s, own style {style:#x}, up {up} s, idle {idle} s, lock {lock} s, front [{image}]: shown {plain}, sequence {before} {with_beside} {with_over} {back} (raised {raised}), over's own {overs_own:?}, over gone {gone}; first {first:?}; last {last:?}",
                start.elapsed().as_secs()
            );
            drop(window);
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    }

    #[test]
    fn the_temp_folder_has_free_space() {
        assert!(free_bytes(&std::env::temp_dir()).unwrap() > 0);
    }

    #[test]
    fn this_test_is_a_running_process() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(count_processes_named(&name).unwrap() >= 1);
        assert!(count_processes_named(&name.to_ascii_uppercase()).unwrap() >= 1);
        assert_eq!(count_processes_named("no-such-image-kairo.exe").unwrap(), 0);
        let own = std::process::id();
        assert!(is_named(own, &name) && is_named(own, &name.to_ascii_uppercase()));
        assert!(!is_named(own, "no-such-image-kairo.exe"));
        assert!(!is_named(0, &name), "another process");
    }

    /// Whatever window is in front here, if any: it has a process, and that process runs.
    #[test]
    fn the_window_in_front_belongs_to_a_running_process() {
        let Some(front) = front() else {
            return eprintln!("no window is in front here: reported, not failed");
        };
        let mut runs = false;
        each_process(|pid, _| runs |= pid == front.pid).unwrap();
        assert!(runs, "{front:?}");
    }

    // KeepDisplayOn's half of this test moved to kairo-window with the code.
    #[test]
    fn error_dialogs_can_be_turned_off() {
        no_error_dialogs();
    }
}
