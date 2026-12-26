// SPDX-License-Identifier: GPL-3.0-or-later
//! One engine at a time for each user.

use std::marker::PhantomData;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::{Error, HSTRING, Owned};

use crate::log::{Event, Log};

/// How long a new engine waits for one that is just ending, as after `engine.shutdown`. The pipe
/// closes a little before the process ends.
const MOMENT_MS: u32 = 3_000;

/// Says that this is the user's only engine, for as long as it lives, to the thread that took it.
///
/// It is a mutex in Windows' `Global\` names, which all of a user's sessions share, so an engine
/// that was started over SSH counts as well. `Local\`, as in cookbook §7.7, is for one session.
pub struct OnlyEngine {
    mutex: Owned<HANDLE>,
    /// Windows takes it back only from the thread that has it.
    _on_its_thread: PhantomData<*const ()>,
}

impl OnlyEngine {
    /// Takes the place of the only engine. `address` is the pipe's (`kairo_pipe::address`), and
    /// names the user. The error says that another engine runs, and so does the log.
    pub fn take(address: &str, log: &Log) -> Result<OnlyEngine, String> {
        let user = address.rsplit('\\').next().unwrap_or_default();
        let name = HSTRING::from(format!(r"Global\Kairo.Engine.{user}"));
        let another = || {
            log.write(Event::AnotherRuns);
            log.flush(Duration::from_secs(1));
            Err("another kairo-engine is running".to_owned())
        };
        // SAFETY: `name` outlives the call. No attributes means the access that Windows gives by
        // default: to this user and SYSTEM.
        let mutex = match unsafe { CreateMutexW(None, false, &name) } {
            // SAFETY: CreateMutexW gave a handle that only we own; Owned closes it.
            Ok(mutex) => unsafe { Owned::new(mutex) },
            // It is there, and we may not touch it: that engine has more rights than this one.
            Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => return another(),
            Err(error) => return Err(format!("one engine at a time: {}", error.code())),
        };
        // SAFETY: our own handle; the wait has a limit.
        let waited = unsafe { WaitForSingleObject(*mutex, MOMENT_MS) };
        // Abandoned: the engine before this one crashed, and Windows took the mutex back.
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            Ok(OnlyEngine {
                mutex,
                _on_its_thread: PhantomData,
            })
        } else if waited == WAIT_TIMEOUT {
            another()
        } else {
            let error = Error::from_thread();
            Err(format!("one engine at a time: {}", error.code()))
        }
    }
}

impl Drop for OnlyEngine {
    fn drop(&mut self) {
        // SAFETY: this thread took it, since the type stays on its thread, and gives it back once.
        let _ = unsafe { ReleaseMutex(*self.mutex) };
    }
}
