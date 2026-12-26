// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows' named pipe (cookbook §7.4).
//!
//! **Who gets in:** SYSTEM and the user the engine runs as. Windows' own access list would let
//! everyone read. It names the user and not the session, because the same user's SSH session runs
//! `kairo-cli`. Clients on other machines are refused. The label also refuses this user's programs
//! of low integrity. That is how Windows runs what it trusts less, such as the inside of a browser.
//!
//! **Who answers:** while no engine runs, any program can make a pipe of this name. An engine that
//! finds one there fails, and doesn't join it. A client lets the other end see who calls, and not
//! act as the caller. It also looks at the pipe's owner and label, and leaves unless they are the
//! engine's. Another user can't give a pipe this owner, and a program of low integrity can't give
//! it this label. The user's other programs can do both. But they could change the engine's files
//! just as well, so there is nothing to gain from a closer look.

#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};
use std::time::Duration;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::task;
use tokio::time::{sleep, timeout};
use windows::Win32::Foundation::{
    ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, LABEL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    SecurityIdentification, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, Owned, PWSTR};

/// How long a client waits before it tries again.
const RETRY: Duration = Duration::from_millis(50);
/// The pipe's label, as text (SDDL): programs below medium integrity may neither write nor read.
/// Without one, Windows only forbids them to write, and a client that just reads takes a place too.
const LABEL: &str = "(ML;;NWNR;;;ME)";

/// A client's end of a connection.
pub type Connection = NamedPipeClient;

/// Where the engine listens: a pipe named after the user, so each user can have one engine.
pub fn address() -> io::Result<String> {
    Ok(format!(r"\\.\pipe\kairo-{}", current_user()?))
}

/// A place for one client after another: one instance of the pipe.
pub struct Place {
    pipe: NamedPipeServer,
}

/// The places of a new pipe. Fails if anybody has a pipe of this name, such as another engine. They
/// are all there from the start, so nobody can add one, and the name is never free in between.
pub fn places(address: &str, count: usize) -> io::Result<Vec<Place>> {
    let user = current_user()?;
    // The owner is named because clients look at it. Windows would take the token's default owner,
    // and that can be a group, such as the administrators (learn.microsoft.com, on TOKEN_OWNER).
    let security = format!("O:{user}D:P(A;;GA;;;SY)(A;;GA;;;{user})S:{LABEL}");
    places_with(&security, address, count)
}

/// The same, with the owner, the access list and the label as text (SDDL).
fn places_with(security: &str, address: &str, count: usize) -> io::Result<Vec<Place>> {
    let descriptor = descriptor(security)?;
    let mut options = ServerOptions::new();
    options.reject_remote_clients(true).max_instances(count);
    let place = |index| {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        options.first_pipe_instance(index == 0);
        // SAFETY: a whole SECURITY_ATTRIBUTES. It and its descriptor outlive the call, and Windows
        // keeps a copy of its own.
        let pipe = unsafe {
            options.create_with_security_attributes_raw(address, (&raw mut attributes).cast())
        }?;
        Ok(Place { pipe })
    };
    (0..count).map(place).collect()
}

impl Place {
    /// Waits for the next client.
    pub async fn next(&mut self) -> io::Result<&mut NamedPipeServer> {
        self.pipe.connect().await?;
        Ok(&mut self.pipe)
    }

    /// Waits until the client has read everything, or until the time is up.
    pub async fn finish(&self, limit: Duration) {
        // That is when FlushFileBuffers comes back (learn.microsoft.com, on DisconnectNamedPipe).
        // It blocks, so it gets a thread. Hanging up sets that free (measured on CI's runner).
        if let Ok(pipe) = self.pipe.as_handle().try_clone_to_owned() {
            let read = task::spawn_blocking(move || File::from(pipe).sync_all());
            let _ = timeout(limit, read).await;
        }
    }

    /// Ends the connection. What the client hasn't read is lost.
    pub fn hang_up(&mut self) {
        let _ = self.pipe.disconnect();
    }
}

impl Drop for Place {
    /// A write that waits for the client would keep the pipe's name taken.
    fn drop(&mut self) {
        self.hang_up();
    }
}

/// Opens a connection. It tries again while all places are taken, so it needs a time limit.
pub async fn connect(address: &str) -> io::Result<NamedPipeClient> {
    // The second is a server that hung up before we could look at its pipe, as one does that is
    // closing. The next try finds nobody.
    let not_yet =
        [ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED].map(|code| Some(code.0.cast_signed()));
    loop {
        match open(address) {
            Err(error) if not_yet.contains(&error.raw_os_error()) => sleep(RETRY).await,
            opened => return opened,
        }
    }
}

/// Opens the pipe, if it is the engine's.
fn open(address: &str) -> io::Result<NamedPipeClient> {
    // SECURITY_IDENTIFICATION, as winbase.h has it: the other end may see who calls, and no more.
    let level = SecurityIdentification.0.cast_unsigned() << 16;
    let pipe = ClientOptions::new()
        .security_qos_flags(level)
        .open(address)?;
    let parts = OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let engines = descriptor(&format!("O:{}S:{LABEL}", current_user()?))?;
    // Windows marks a label that a pipe was made with (AI, measured on CI's runner).
    let there = security(pipe.as_handle(), parts)?.replace("S:AI(", "S:(");
    if there != written(&engines, parts)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(pipe)
}

/// The SID of the user this process runs as, such as `S-1-5-21-…-1001`.
fn current_user() -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess gives a pseudo-handle, which needs no closing, and `token` is a
    // place for the new handle.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    // SAFETY: OpenProcessToken succeeded, so `token` is a handle that only we have.
    let token = unsafe { Owned::new(token) };
    let mut size = 0;
    // SAFETY: without a buffer it only writes the size it needs, and says that it had no room.
    let _ = unsafe { GetTokenInformation(*token, TokenUser, None, 0, &mut size) };
    // A TOKEN_USER has a pointer in it, and u64s are aligned well enough for that.
    let mut buffer = vec![0_u64; (size as usize).div_ceil(size_of::<u64>())];
    let room = Some(buffer.as_mut_ptr().cast());
    // SAFETY: the buffer has at least `size` bytes and outlives the call.
    unsafe { GetTokenInformation(*token, TokenUser, room, size, &mut size) }?;
    // SAFETY: the call succeeded, so the buffer begins with a TOKEN_USER.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    // SAFETY: its SID lies in the same buffer, which lives until the end of this function.
    unsafe { sid_text(user.User.Sid) }
}

/// A SID as text.
///
/// # Safety
///
/// `sid` points to a whole SID.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: the caller has a whole SID there, and `text` is a place for the pointer.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }?;
    // SAFETY: the call made the text with LocalAlloc, and only we have it.
    let _text = unsafe { Owned::new(HLOCAL(text.0.cast())) };
    // SAFETY: the call succeeded, so the text is there and ends with a zero.
    unsafe { text.to_string() }.map_err(io::Error::other)
}

/// A security descriptor from its text.
fn descriptor(text: &str) -> io::Result<Owned<HLOCAL>> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let text = HSTRING::from(text);
    // SAFETY: the text outlives the call, and `descriptor` is a place for the pointer.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &text,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }?;
    // SAFETY: the call made the descriptor with LocalAlloc, and only we have it.
    Ok(unsafe { Owned::new(HLOCAL(descriptor.0)) })
}

/// What Windows says about these parts of a pipe's security, as text (SDDL).
fn security(pipe: BorrowedHandle<'_>, parts: OBJECT_SECURITY_INFORMATION) -> io::Result<String> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let (pipe, place) = (HANDLE(pipe.as_raw_handle()), Some(&raw mut descriptor));
    // SAFETY: the handle is open while it is borrowed, and `place` is `descriptor`, for the pointer.
    let error =
        unsafe { GetSecurityInfo(pipe, SE_KERNEL_OBJECT, parts, None, None, None, None, place) };
    if error != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(error.0.cast_signed()));
    }
    // SAFETY: the call made the descriptor with LocalAlloc, and only we have it.
    written(&unsafe { Owned::new(HLOCAL(descriptor.0)) }, parts)
}

/// These parts of a security descriptor as text. Windows has short names for some users, so two
/// texts are only the same if both come from here.
fn written(descriptor: &Owned<HLOCAL>, parts: OBJECT_SECURITY_INFORMATION) -> io::Result<String> {
    let mut text = PWSTR::null();
    let descriptor = PSECURITY_DESCRIPTOR(descriptor.0);
    // SAFETY: `descriptor` is a whole one, and `text` is a place for the pointer.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            parts,
            &mut text,
            None,
        )
    }?;
    // SAFETY: the call made the text with LocalAlloc, and only we have it.
    let _text = unsafe { Owned::new(HLOCAL(text.0.cast())) };
    // SAFETY: the call succeeded, so the text is there and ends with a zero.
    unsafe { text.to_string() }.map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use windows::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::{
        DACL_SECURITY_INFORMATION, ImpersonateSelf, RevertToSelf, SECURITY_IMPERSONATION_LEVEL,
        SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation, TOKEN_ACCESS_MASK,
        TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL, TokenImpersonationLevel, TokenIntegrityLevel,
    };
    use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    use super::*;
    use crate::tests::{LIMIT, new_address, new_runtime};
    use crate::{CallError, Client};

    /// How Windows writes the two levels of integrity below an administrator's.
    const LOW: &str = "S-1-16-4096";
    const MEDIUM: &str = "S-1-16-8192";

    #[test]
    fn only_the_user_and_system_may_open_the_pipe() {
        let runtime = new_runtime();
        let _inside = runtime.enter();
        let user = current_user().unwrap();
        let parts = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        // FA is everything that can be done with a pipe. Windows writes the GA of `places` so, and
        // some users in two letters, so the expected text goes the same way.
        let expected = descriptor(&format!("O:{user}D:P(A;;FA;;;SY)(A;;FA;;;{user})"));
        let expected = written(&expected.unwrap(), parts).unwrap();
        for place in places(&new_address(), 2).unwrap() {
            assert_eq!(security(place.pipe.as_handle(), parts).unwrap(), expected);
        }
    }

    #[test]
    fn a_program_of_low_integrity_neither_gets_in_nor_passes_for_the_engine() {
        let runtime = new_runtime();
        let _inside = runtime.enter();
        let address = new_address();
        let _places = places(&address, 1).unwrap();
        for (read, write) in [(true, true), (true, false), (false, true)] {
            let open = || ClientOptions::new().read(read).write(write).open(&address);
            let refused = at(LOW, open).map(drop).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
        }

        // While no engine runs, it can make a pipe that belongs to the user. Its label tells.
        let user = current_user().unwrap();
        let address = new_address();
        let make = |label: &str| {
            let security = format!("O:{user}D:(A;;GA;;;WD){label}");
            at(LOW, || places_with(&security, &address, 1))
        };
        let refused = make(&format!("S:{LABEL}")).map(drop).unwrap_err();
        let expected = ERROR_PRIVILEGE_NOT_HELD.0.cast_signed();
        assert_eq!(refused.raw_os_error(), Some(expected), "{refused}");
        // Of two labels, Windows keeps the first.
        for label in ["", &format!("S:(ML;;NW;;;LW){LABEL}")] {
            let _theirs = make(label).unwrap();
            let refused = Client::open(&address, LIMIT).map(drop);
            assert_eq!(refused, Err(CallError::Denied), "{label}");
        }
    }

    /// The engine has medium integrity, and `kairo-cli` over SSH an administrator's.
    #[test]
    fn a_client_may_have_more_or_less_rights_than_the_engine() {
        let runtime = new_runtime();
        let _inside = runtime.enter();
        let address = new_address();
        let _places = at(MEDIUM, || places(&address, 1)).unwrap();
        open(&address).unwrap();
        let address = new_address();
        let _places = places(&address, 1).unwrap();
        at(MEDIUM, || open(&address)).unwrap();
    }

    #[test]
    fn the_other_end_sees_who_calls_and_cannot_act_as_the_caller() {
        let runtime = new_runtime();
        runtime.block_on(async {
            let address = new_address();
            let mut places = places(&address, 1).unwrap();
            let mut client = open(&address).unwrap();
            client.write_u8(1).await.unwrap();
            // Windows tells who calls once something has been read.
            let server = places[0].next().await.unwrap();
            server.read_u8().await.unwrap();
            // SAFETY: the pipe keeps its handle open. It changes nothing but this thread's token.
            unsafe { ImpersonateNamedPipeClient(HANDLE(server.as_raw_handle())) }.unwrap();
            let _back = Back;
            let token = thread_token(TOKEN_QUERY);
            let (mut level, mut size) = (SECURITY_IMPERSONATION_LEVEL::default(), 0);
            // SAFETY: `level` is what this class gives, and has the size that the call is told.
            unsafe {
                GetTokenInformation(
                    *token,
                    TokenImpersonationLevel,
                    Some((&raw mut level).cast()),
                    size_of_val(&level) as u32,
                    &mut size,
                )
            }
            .unwrap();
            assert_eq!(level, SecurityIdentification);
        });
    }

    #[test]
    fn nobody_adds_a_place_or_is_joined() {
        let runtime = new_runtime();
        let _inside = runtime.enter();
        let address = new_address();
        let _places = places(&address, 8).unwrap();
        let refused = ServerOptions::new().create(&address).map(drop).unwrap_err();
        let expected = ERROR_PIPE_BUSY.0.cast_signed();
        assert_eq!(refused.raw_os_error(), Some(expected), "{refused}");

        // This one takes any number of instances, and lets this user add them.
        let address = new_address();
        let _there = ServerOptions::new().create(&address).unwrap();
        ServerOptions::new().create(&address).unwrap();
        let refused = places(&address, 8).map(drop).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
    }

    #[test]
    fn a_client_refuses_a_pipe_that_is_not_its_users() {
        let runtime = new_runtime();
        let _inside = runtime.enter();
        let address = new_address();
        // Everybody may open this one, and it has the right label. It belongs to the
        // administrators, and only one of them can make it so.
        let theirs = match places_with(&format!("O:BAD:(A;;GA;;;WD)S:{LABEL}"), &address, 1) {
            Ok(theirs) => theirs,
            Err(error) => {
                assert!(!on_ci(), "{error}");
                eprintln!("skipped: this user can't make a pipe that isn't its own: {error}");
                return;
            }
        };
        let owner = security(theirs[0].pipe.as_handle(), OWNER_SECURITY_INFORMATION);
        assert_eq!(owner.unwrap(), "O:BA");
        let refused = Client::open(&address, LIMIT).map(drop);
        assert_eq!(refused, Err(CallError::Denied));
    }

    #[test]
    fn nobody_gets_in_over_the_network() {
        if !on_ci() {
            eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
            return;
        }
        let runtime = new_runtime();
        let _inside = runtime.enter();
        // Through Windows' file sharing, as from another PC.
        let remote = |address: &str| {
            let address = address.replace(r"\\.\", r"\\localhost\");
            ClientOptions::new().open(address)
        };
        // The way there works: a pipe that takes such clients gets one.
        let address = new_address();
        let _pipe = ServerOptions::new()
            .reject_remote_clients(false)
            .create(&address)
            .unwrap();
        remote(&address).unwrap();
        let address = new_address();
        let _places = places(&address, 1).unwrap();
        let refused = remote(&address).map(drop).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
        ClientOptions::new().open(&address).unwrap();
    }

    fn on_ci() -> bool {
        std::env::var_os("KAIRO_CI_DESKTOP").is_some()
    }

    /// Does something as a program of this integrity would. It can only be less than this program's
    /// own: the thread gets a copy of the program's token, and the copy loses rights.
    fn at<T>(integrity: &str, work: impl FnOnce() -> T) -> T {
        // SAFETY: it changes nothing but this thread's token.
        unsafe { ImpersonateSelf(SecurityImpersonation) }.unwrap();
        let _back = Back;
        let mut sid = PSID::default();
        // SAFETY: the text outlives the call, and `sid` is a place for the pointer.
        unsafe { ConvertStringSidToSidW(&HSTRING::from(integrity), &mut sid) }.unwrap();
        // SAFETY: the call made the SID with LocalAlloc, and only we have it.
        let _sid = unsafe { Owned::new(HLOCAL(sid.0)) };
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0x20, // SE_GROUP_INTEGRITY (winnt.h)
            },
        };
        let token = thread_token(TOKEN_ADJUST_DEFAULT);
        // SAFETY: `label` is what this class takes, has the size that the call is told, and points
        // to a whole SID.
        unsafe {
            SetTokenInformation(
                *token,
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32,
            )
        }
        .unwrap();
        work()
    }

    /// Gives this thread the program's token back.
    struct Back;

    impl Drop for Back {
        fn drop(&mut self) {
            // SAFETY: it changes nothing but this thread's token.
            unsafe { RevertToSelf() }.unwrap();
        }
    }

    /// The token that this thread has instead of the program's.
    fn thread_token(access: TOKEN_ACCESS_MASK) -> Owned<HANDLE> {
        let mut token = HANDLE::default();
        // SAFETY: this thread's own handle needs no closing, and `token` is a place for the other.
        unsafe { OpenThreadToken(GetCurrentThread(), access, true, &mut token) }.unwrap();
        // SAFETY: the call succeeded, so the handle is ours to close.
        unsafe { Owned::new(token) }
    }
}
