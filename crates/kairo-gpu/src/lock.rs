// SPDX-License-Identifier: GPL-3.0-or-later
//! The lock around the device's immediate context (docs/research/15-implementation-cookbook.md
//! §3.1). The device protects each single call by itself (`Gpu`). This lock is for several calls
//! that belong together, such as setting up a draw and drawing.
//!
//! - The converter holds it for its draws, and FFmpeg while it uses the context: it takes the same
//!   lock, through [`enter_raw`] and [`leave_raw`].
//! - Nobody holds it while they call the encoder, whose driver uses the context on its own threads.
//! - Nobody waits for anything else while they hold it.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::Arc;

use windows::Win32::System::Threading::{
    CRITICAL_SECTION, DeleteCriticalSection, EnterCriticalSection, InitializeCriticalSection,
    LeaveCriticalSection,
};

/// The lock. A thread that holds it may take it again, which FFmpeg asks of it, so it is one of
/// Windows' critical sections and no `Mutex`.
pub struct GpuLock(Box<UnsafeCell<CRITICAL_SECTION>>);

// SAFETY: a critical section belongs to no thread until one enters it.
unsafe impl Send for GpuLock {}
// SAFETY: a critical section is made for several threads, and only Windows' own calls touch it.
unsafe impl Sync for GpuLock {}

impl GpuLock {
    /// A lock that nobody holds. FFmpeg keeps its address and frees nothing, so whoever hands it
    /// to FFmpeg keeps a clone for as long as anything of FFmpeg's may use it.
    pub fn new() -> Arc<GpuLock> {
        // In a box, since a critical section may never move.
        let section = Box::new(UnsafeCell::new(CRITICAL_SECTION::default()));
        // SAFETY: the section is where it will stay, and nothing else knows it yet.
        unsafe { InitializeCriticalSection(section.get()) };
        Arc::new(GpuLock(section))
    }

    /// Takes the lock, and gives it back when the guard goes.
    pub fn enter(&self) -> GpuGuard<'_> {
        // SAFETY: the section is set up, and lives as long as `self`.
        unsafe { EnterCriticalSection(self.0.get()) };
        GpuGuard {
            lock: self,
            this_thread: PhantomData,
        }
    }

    /// The lock as FFmpeg's `lock_ctx`, for [`enter_raw`] and [`leave_raw`].
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.get().cast()
    }
}

impl Drop for GpuLock {
    fn drop(&mut self) {
        // SAFETY: every guard borrows the lock, so nobody holds it any more.
        unsafe { DeleteCriticalSection(self.0.get()) };
    }
}

/// The lock, held. It stays on its thread, which is the only one that can give the lock back.
#[must_use = "the lock is given back when this goes"]
pub struct GpuGuard<'a> {
    lock: &'a GpuLock,
    this_thread: PhantomData<*const ()>,
}

impl Drop for GpuGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread took the lock when it got the guard, which can't change threads.
        unsafe { LeaveCriticalSection(self.lock.0.get()) };
    }
}

/// Takes the lock: FFmpeg's `AVD3D11VADeviceContext.lock`.
///
/// # Safety
///
/// `lock` is what [`GpuLock::as_ptr`] gave, and that lock is still there.
pub unsafe extern "C" fn enter_raw(lock: *mut c_void) {
    // SAFETY: a critical section that is set up, as the caller promises.
    unsafe { EnterCriticalSection(lock.cast()) };
}

/// Gives the lock back: FFmpeg's `AVD3D11VADeviceContext.unlock`.
///
/// # Safety
///
/// As for [`enter_raw`], and this thread holds the lock through it.
pub unsafe extern "C" fn leave_raw(lock: *mut c_void) {
    // SAFETY: this thread's own critical section, as the caller promises.
    unsafe { LeaveCriticalSection(lock.cast()) };
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::thread;
    use std::time::Duration;

    use super::*;

    /// As when FFmpeg uses the context on the thread that converts. With a lock that a thread can
    /// take only once, this test would hang.
    #[test]
    fn a_thread_can_take_the_lock_twice_and_the_others_wait_until_it_gave_both_back() {
        let lock = GpuLock::new();
        let guard = lock.enter();
        // SAFETY: the lock lives until the end of this test.
        unsafe { enter_raw(lock.as_ptr()) };

        let (tell, others) = mpsc::channel();
        let theirs = Arc::clone(&lock);
        let other = thread::spawn(move || {
            let _guard = theirs.enter();
            tell.send(())
        });
        let still_waits =
            || others.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout);
        assert!(still_waits());
        // SAFETY: this thread took it above, through the same pointer.
        unsafe { leave_raw(lock.as_ptr()) };
        assert!(still_waits());
        drop(guard);
        assert_eq!(others.recv_timeout(Duration::from_secs(10)), Ok(()));
        assert_eq!(other.join().unwrap(), Ok(()));
    }
}
