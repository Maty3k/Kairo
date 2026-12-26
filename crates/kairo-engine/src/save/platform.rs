// SPDX-License-Identifier: GPL-3.0-or-later
//! The two things that only Windows can tell or do for a save.

#![allow(unsafe_code)]

use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

/// Lets every thread of normal priority go before this one. If Windows refuses, the save goes on as
/// it is.
pub(super) fn below_normal() {
    // SAFETY: `GetCurrentThread` gives a constant that always means the calling thread, so there is
    // no handle that could be wrong or that needs closing.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// Now, on the PC's clock and in its time zone: `2026-12-26_19-31-07`.
pub(super) fn stamp() -> String {
    // SAFETY: it takes nothing and fills a struct of numbers that `windows` made for it.
    let now = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    )
}

#[cfg(test)]
pub(super) mod tests {
    use windows::Win32::System::Threading::GetThreadPriority;

    use super::*;

    /// The calling thread's priority: 0 is normal, -1 one step below it.
    pub(in crate::save) fn priority() -> i32 {
        // SAFETY: as in `below_normal`.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }

    #[test]
    fn only_its_own_thread_gets_less() {
        let changed = std::thread::spawn(|| {
            below_normal();
            priority()
        });
        assert_eq!(changed.join().unwrap(), -1);
        assert_eq!(priority(), 0);
    }

    #[test]
    fn the_stamp_is_the_time_of_day_here() {
        let (now, utc) = (stamp(), kairo_core::time::now_utc());
        let shape: String = now
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00_00-00-00");
        // Every time zone is whole minutes away from UTC. Two readings may be a second apart.
        let second = |time: &str| time[17..19].parse::<i32>().unwrap();
        let apart = (second(&now) - second(&utc)).rem_euclid(60);
        assert!([0, 1, 59].contains(&apart), "{now} {utc}");
    }
}
