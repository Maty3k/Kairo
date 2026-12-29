// SPDX-License-Identifier: GPL-3.0-or-later
//! The first thread with a real window, on GitHub's desktop (`KAIRO_CI_DESKTOP`). The recorder and
//! the clients are made up. Without the variable they are skipped, so that a plain `cargo test`
//! never takes the owner's key.
//!
//! No test presses a key, and none posts a `WM_HOTKEY`: tools/ci/house_rules.py takes that for
//! made input, even to our own window. The press here is a call of the window's own procedure.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kairo_pipe::Service;
use kairo_rpc::{ClipSaveParams, EngineState, EngineStatus, Notification};
use kairo_window::platform::now_hns;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, WPARAM};
use windows::Win32::System::Shutdown::ShutdownBlockReasonQuery;
use windows::Win32::System::SystemServices::{GUID_SESSION_DISPLAY_STATUS, GUID_SYSTEM_AWAYMODE};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, VK_F8};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GA_PARENT, GetAncestor, GetDesktopWindow, GetForegroundWindow, IsWindow,
    IsWindowVisible, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    PBT_POWERSETTINGCHANGE, SendMessageW, WM_CLOSE, WM_ENDSESSION, WM_HOTKEY, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT,
    WTS_REMOTE_CONNECT, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{GUID, PWSTR};

use super::window::{CLASS, KEY, Message, Window, dispatch, window_proc};
use super::{Keyboard, OnlyEngine};
use crate::cli::exit;
use crate::key::Keys;
use crate::key::testing::MadeUpKeys;
use crate::log::testing::Folder;
use crate::log::{Event, Log, Need};
use crate::pipeline::{Hold, News, Pipeline};
use crate::service::testing::{Asked, Listening, MadeUp, clip};
use crate::service::{Change, Control, End, SAVE_KEY};
use crate::shell::{First, Shell};

/// How long one wait may take.
const LIMIT: Duration = Duration::from_secs(10);
/// How long one test may take.
const TEST_LIMIT: Duration = Duration::from_secs(60);

/// The desktop, for one test at a time.
struct Desktop {
    _running: Sender<()>,
    _alone: MutexGuard<'static, ()>,
}

fn desktop() -> Option<Desktop> {
    static ALONE: Mutex<()> = Mutex::new(());
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (running, done) = mpsc::channel::<()>();
    thread::spawn(move || {
        if done.recv_timeout(TEST_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a test of the first thread hangs");
            std::process::exit(101);
        }
    });
    Some(Desktop {
        _running: running,
        _alone: alone,
    })
}

/// The engine's window.
fn found() -> HWND {
    // SAFETY: a constant for the class, and no title.
    unsafe { FindWindowW(CLASS, None) }.unwrap()
}

/// Sends the window what Windows would, and gives its answer.
fn send(window: HWND, message: u32, what: u32, more: isize) -> isize {
    let (what, more) = (Some(WPARAM(what as usize)), Some(LPARAM(more)));
    // SAFETY: a message to our own window, with the parameters that belong to it.
    unsafe { SendMessageW(window, message, what, more) }.0
}

/// Says that a setting of the screens has changed.
fn send_setting(window: HWND, id: GUID, value: u32) {
    #[repr(C)]
    struct Setting {
        id: GUID,
        length: u32,
        value: u32,
    }
    let setting = Setting {
        id,
        length: 4,
        value,
    };
    let setting = &raw const setting as isize;
    assert_eq!(
        send(window, WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, setting),
        1
    );
}

/// What Windows would show if it had to wait for the window.
fn reason(window: HWND) -> Option<String> {
    let mut text = [0_u16; 64];
    let mut size = text.len() as u32;
    // SAFETY: `text` has room for `size` characters.
    unsafe { ShutdownBlockReasonQuery(window, Some(PWSTR(text.as_mut_ptr())), &mut size) }.ok()?;
    let end = text.iter().position(|c| *c == 0).unwrap();
    Some(String::from_utf16_lossy(&text[..end]))
}

/// An engine whose recorder is made up, with its first thread on a thread of its own.
struct Engine {
    folder: Folder,
    log: Log,
    recorder: Arc<MadeUp>,
    control: Arc<Control>,
    heard: Receiver<Option<Notification>>,
    first: JoinHandle<u8>,
}

/// Starts one whose saves take this long, and waits until it has asked Windows for everything.
fn engine(takes: Duration) -> Engine {
    engine_with(takes, Keyboard)
}

fn engine_with(takes: Duration, keys: impl Keys) -> Engine {
    let folder = Folder::new();
    let log = folder.log();
    let (recorder, news) = MadeUp::new(Some(takes));
    let pipeline: Arc<dyn Pipeline> = Arc::clone(&recorder) as _;
    let control = Control::new(pipeline, log.clone());
    let (tell, heard) = mpsc::channel();
    let its = Arc::clone(&control);
    let first = thread::spawn(move || {
        let shell = Shell::with_keys(keys).unwrap();
        shell.run(&its, news, Some(Box::new(Listening(tell))))
    });
    let engine = Engine {
        folder,
        log,
        recorder,
        control,
        heard,
        first,
    };
    let screens = Need::Screens;
    engine.wait_for(|event| matches!(event, Event::Ready { what } if what == screens));
    engine
}

impl Engine {
    fn wait_for(&self, wanted: impl Fn(Event) -> bool) {
        let began = Instant::now();
        while !self.folder.events(&self.log).into_iter().any(&wanted) {
            assert!(began.elapsed() < LIMIT, "{}", self.folder.text());
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn save(&self) -> String {
        let save = ClipSaveParams {
            length_s: Some(5),
            ..ClipSaveParams::default()
        };
        self.control.save(save).unwrap().job_id
    }
}

#[test]
fn the_save_key_is_alt_f8() {
    assert_eq!(SAVE_KEY.modifiers, MOD_ALT.0);
    assert_eq!(SAVE_KEY.vk, u32::from(VK_F8.0));
}

/// Windows tells only such a window that the PC sleeps or that Windows ends.
#[test]
fn the_window_is_an_ordinary_one_that_nobody_sees() {
    let Some(_desktop) = desktop() else { return };
    let _window = Window::new().unwrap();
    let window = found();
    // SAFETY: these only ask about windows.
    unsafe {
        // The parent of one that is only for messages is another.
        assert_eq!(GetAncestor(window, GA_PARENT), GetDesktopWindow());
        assert!(!IsWindowVisible(window).as_bool());
        assert_ne!(GetForegroundWindow(), window);
    }
}

#[test]
fn a_press_is_one_save_that_ends_at_the_press_and_holds_up_nothing() {
    let Some(_desktop) = desktop() else { return };
    let folder = Folder::new();
    let (recorder, _news) = MadeUp::new(Some(Duration::from_secs(3)));
    let pipeline: Arc<dyn Pipeline> = Arc::clone(&recorder) as _;
    let control = Control::new(pipeline, folder.log());
    let first = First::new(Shell::new().unwrap(), &control);
    let window = found();
    // SAFETY: this thread's own window, and the message has no pointer.
    let press = |id: i32| unsafe {
        window_proc(window, WM_HOTKEY, WPARAM(id as usize), LPARAM(0));
    };
    let before = now_hns();
    press(KEY);
    let after = now_hns();
    // Not one of ours.
    press(KEY + 1);
    // The recorder has seconds to go with the save, and the window goes on.
    send(window, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 0);
    let took_ms = (now_hns() - before) / 10_000;
    assert!(took_ms < 1_000, "{took_ms} ms");
    // The clip ends at the press, however late the engine gets to it.
    let earlier = before - 20_000_000;
    first.hear(Message::Pressed { at_hns: earlier });
    let asked = recorder.asked();
    let [
        Asked::Save(_, 30, at),
        Asked::Hold(Hold::Locked, true),
        Asked::Save(_, 30, late),
    ] = &asked[..]
    else {
        panic!("{asked:?}");
    };
    assert!((before..=after).contains(at));
    assert_eq!(*late, earlier);
}

/// As in a game that has switched off everybody else's keys.
#[test]
fn a_press_that_windows_doesnt_tell_of_is_seen_while_the_engine_records() {
    let Some(_desktop) = desktop() else { return };
    let keys = MadeUpKeys::default();
    let engine = engine_with(Duration::ZERO, keys.clone());
    let recorder = |state| {
        let status = engine.recorder.status();
        let status = News::Status(EngineStatus { state, ..status });
        engine.recorder.news.send(status).unwrap();
        engine.wait_for(|event| event == Event::Recorder { state });
    };
    recorder(EngineState::Recording);
    let before = now_hns();
    keys.tap();
    engine.recorder.wait_until_asked(1);
    let after = now_hns();
    let asked = engine.recorder.asked();
    let [Asked::Save(_, 30, at)] = &asked[..] else {
        panic!("{asked:?}");
    };
    // The clip ends at the press, not when the engine gave up waiting for Windows.
    assert!((before..after - 1_000_000).contains(at));
    engine.wait_for(|event| event == Event::KeySeen { told: false });

    // Without a recording there is nothing to save, and nobody looks.
    recorder(EngineState::Idle);
    thread::sleep(Duration::from_millis(500));
    let looks = keys.looks.load(Ordering::SeqCst);
    assert!(looks > 0);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(keys.looks.load(Ordering::SeqCst), looks);
    engine.control.shutdown();
    assert_eq!(engine.first.join().unwrap(), exit::OK);
}

/// Another program's press is none of the engine's business.
#[test]
fn a_key_that_isnt_the_engines_own_isnt_looked_at() {
    let Some(_desktop) = desktop() else { return };
    let other = Window::new().unwrap();
    other.take_key(SAVE_KEY).unwrap();
    let keys = MadeUpKeys::default();
    let engine = engine_with(Duration::ZERO, keys.clone());
    let status = News::Status(engine.recorder.status());
    engine.recorder.news.send(status).unwrap();
    let state = EngineState::Recording;
    engine.wait_for(|event| event == Event::Recorder { state });
    thread::sleep(Duration::from_millis(500));
    assert_eq!(keys.looks.load(Ordering::SeqCst), 0);
    // Until it is.
    drop(other);
    engine.wait_for(|event| event == Event::Ready { what: Need::Key });
    keys.tap();
    engine.recorder.wait_until_asked(1);
    engine.control.shutdown();
    assert_eq!(engine.first.join().unwrap(), exit::OK);
}

/// Nobody presses a key at GitHub.
#[test]
fn the_real_keys_are_up() {
    let Some(_desktop) = desktop() else { return };
    assert!(!Keyboard.down());
    assert_eq!(Keyboard.held(), 0);
}

#[test]
fn a_key_that_another_window_has_is_taken_once_it_is_free() {
    let Some(_desktop) = desktop() else { return };
    let other = Window::new().unwrap();
    other.take_key(SAVE_KEY).unwrap();
    let engine = engine(Duration::from_millis(50));
    let taken = Event::NotReady {
        what: Need::Key,
        error: ERROR_HOTKEY_ALREADY_REGISTERED.0,
    };
    // It records without the key, and says so once however often it asks.
    let job = engine.save();
    let saved = Some(Notification::ClipSaved(clip(&job)));
    assert_eq!(engine.heard.recv_timeout(LIMIT).unwrap(), saved);
    thread::sleep(Duration::from_secs(5));
    let events = engine.folder.events(&engine.log);
    assert_eq!(events.iter().filter(|event| **event == taken).count(), 1);
    drop(other);
    engine.wait_for(|event| event == Event::Ready { what: Need::Key });
    let other = Window::new().unwrap();
    assert!(other.take_key(SAVE_KEY).is_err());
    // It gives the key back at the end.
    engine.control.shutdown();
    assert_eq!(engine.first.join().unwrap(), exit::OK);
    other.take_key(SAVE_KEY).unwrap();
}

#[test]
fn the_lock_the_screens_and_sleep_hold_the_recorder() {
    let Some(_desktop) = desktop() else { return };
    let engine = engine(Duration::ZERO);
    let window = found();
    let lock = |what| send(window, WM_WTSSESSION_CHANGE, what, 0);
    let screens = |value| send_setting(window, GUID_SESSION_DISPLAY_STATUS, value);
    let power = |what| assert_eq!(send(window, WM_POWERBROADCAST, what, 0), 1);
    for twice in [WTS_SESSION_LOCK, WTS_SESSION_UNLOCK] {
        lock(twice);
        lock(twice);
    }
    // Somebody else signs in at the PC. This user comes back from another PC.
    lock(WTS_SESSION_LOCK);
    lock(WTS_CONSOLE_DISCONNECT);
    lock(WTS_REMOTE_CONNECT);
    lock(WTS_SESSION_UNLOCK);
    lock(WTS_CONSOLE_CONNECT);
    // Off, off, dimmed, on. Another setting says nothing about them.
    for value in [0, 0, 2, 1] {
        screens(value);
        send_setting(window, GUID_SYSTEM_AWAYMODE, 0);
    }
    // The screens go off, and then the PC sleeps. When it wakes up, nobody says that they are on,
    // but the engine asks, and they really are.
    screens(0);
    power(PBT_APMSUSPEND);
    power(PBT_APMRESUMEAUTOMATIC);
    engine.recorder.wait_until_asked(8);
    // This time it sleeps with its screens on.
    power(PBT_APMSUSPEND);
    power(PBT_APMRESUMEAUTOMATIC);
    power(PBT_APMRESUMESUSPEND);
    let (locked, off) = (Hold::Locked, Hold::DisplayOff);
    let holds = [
        (locked, true),
        (locked, false),
        (locked, true),
        (locked, false),
        (off, true),
        (off, false),
        (off, true),
        (off, false),
        (off, true),
        (off, false),
    ];
    let holds = holds.map(|(why, on)| Asked::Hold(why, on));
    assert_eq!(engine.recorder.asked(), holds);
    engine.control.shutdown();
    assert_eq!(engine.first.join().unwrap(), exit::OK);
}

/// The control side believes the opposite of what is true here, and Windows corrects it.
#[test]
fn how_things_are_at_the_start_counts() {
    let Some(_desktop) = desktop() else { return };
    let folder = Folder::new();
    let (recorder, _news) = MadeUp::new(None);
    let pipeline: Arc<dyn Pipeline> = Arc::clone(&recorder) as _;
    let control = Control::new(pipeline, folder.log());
    control.changed(Change::Locked(true));
    control.changed(Change::ScreensOn(false));
    let first = First::new(Shell::new().unwrap(), &control);
    first.ask();
    let began = Instant::now();
    while recorder.asked().len() < 4 && began.elapsed() < LIMIT {
        dispatch(Duration::from_millis(100));
    }
    let holds = [
        Asked::Hold(Hold::Locked, true),
        Asked::Hold(Hold::DisplayOff, true),
        Asked::Hold(Hold::Locked, false),
        Asked::Hold(Hold::DisplayOff, false),
    ];
    assert_eq!(recorder.asked(), holds);
}

/// The engine needs this when it starts with the screens off, and after the PC has slept.
#[test]
fn windows_begins_with_how_things_are() {
    let Some(_desktop) = desktop() else { return };
    let window = Window::new().unwrap();
    let heard = Rc::new(RefCell::new(Vec::new()));
    let listener = Rc::clone(&heard);
    window.listen(Rc::new(move |message| listener.borrow_mut().push(message)));
    for time in ["first", "again"] {
        heard.borrow_mut().clear();
        window.hear_screens().unwrap();
        let during = heard.borrow().len();
        let began = Instant::now();
        while heard.borrow().is_empty() && began.elapsed() < LIMIT {
            dispatch(Duration::from_millis(100));
        }
        let heard = heard.borrow();
        eprintln!(
            "the screens, {time}: {heard:?}, {during} of them during the call, after {:?}",
            began.elapsed()
        );
        assert!(heard.contains(&Message::Changed(Change::ScreensOn(true))));
    }
    let session = window.hear_lock().unwrap();
    eprintln!("the session: {session:?}");
    assert_eq!(session, [Change::Locked(false), Change::Connected(true)]);
}

#[test]
fn windows_waits_for_a_save_at_its_end() {
    let Some(_desktop) = desktop() else { return };
    let engine = engine(Duration::from_millis(1_500));
    let window = found();
    let asks = || assert_eq!(send(window, WM_QUERYENDSESSION, 0, 0), 1);
    // With nothing to save there is nothing to wait for.
    asks();
    assert_eq!(reason(window), None);
    let first_job = engine.save();
    asks();
    let why = Some("A clip is being saved.".to_owned());
    assert_eq!(reason(window), why);
    // It stays after all, and then asks again.
    send(window, WM_ENDSESSION, 0, 0);
    assert_eq!((reason(window), engine.control.ending()), (None, None));
    asks();
    assert_eq!(reason(window), why);
    // The save ends before Windows goes on.
    let began = Instant::now();
    while reason(window).is_some() {
        assert!(began.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(engine.control.saving(), 0);

    let second_job = engine.save();
    asks();
    assert_eq!(engine.control.saving(), 1);
    send(window, WM_ENDSESSION, 1, 0);
    // From here on the process could be gone. The clip is saved, the clients know, the pipe is
    // closed, and the log is in its file.
    let heard: Vec<_> = engine.heard.try_iter().collect();
    let saved = |job: &str| Some(Notification::ClipSaved(clip(job)));
    assert_eq!(heard, [saved(&first_job), saved(&second_job), None]);
    let text = engine.folder.text();
    assert!(text.ends_with("\"event\":\"ended\"}\n"), "{text}");
    assert_eq!(engine.first.join().unwrap(), exit::OK);
    assert_eq!(engine.control.ending(), Some(End::Windows));
}

/// The first thread waits for the save already when Windows ends, and then does so once more inside
/// that wait.
#[test]
fn windows_ends_while_the_engine_is_ending() {
    let Some(_desktop) = desktop() else { return };
    let engine = engine(Duration::from_millis(1_500));
    let window = found();
    let job = engine.save();
    send(window, WM_CLOSE, 0, 0);
    assert_eq!(engine.control.ending(), Some(End::Asked));
    assert_eq!(send(window, WM_QUERYENDSESSION, 0, 0), 1);
    let why = Some("A clip is being saved.".to_owned());
    assert_eq!(reason(window), why);
    send(window, WM_ENDSESSION, 1, 0);
    let heard: Vec<_> = engine.heard.try_iter().collect();
    assert_eq!(heard, [Some(Notification::ClipSaved(clip(&job))), None]);
    assert_eq!(engine.first.join().unwrap(), exit::OK);
    assert_eq!(engine.control.ending(), Some(End::Asked));
}

#[test]
fn closing_the_window_ends_the_engine_in_order() {
    let Some(_desktop) = desktop() else { return };
    let engine = engine(Duration::from_millis(500));
    let window = found();
    engine.save();
    send(window, WM_CLOSE, 0, 0);
    assert_eq!(engine.first.join().unwrap(), exit::OK);
    // SAFETY: only asks whether there is such a window.
    assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
    let events = engine.folder.events(&engine.log);
    let [
        Event::Started,
        Event::Ready { what: Need::Key },
        Event::Ready { what: Need::Lock },
        Event::Ready {
            what: Need::Screens,
        },
        Event::SaveBegan { job: 1, .. },
        Event::Ending {
            why: End::Asked,
            saving: 1,
        },
        Event::Saved { job: 1, .. },
        Event::Ended,
    ] = events[..]
    else {
        panic!("{events:?}");
    };
}

#[test]
fn an_engine_without_a_pipe_ends() {
    let Some(_desktop) = desktop() else { return };
    let folder = Folder::new();
    let (recorder, news) = MadeUp::new(Some(Duration::ZERO));
    let control = Control::new(recorder, folder.log());
    let code = Shell::new().unwrap().run(&control, news, None);
    assert_eq!(code, exit::FAILED);
    assert_eq!(control.ending(), Some(End::Pipe));
}

#[test]
fn a_panic_stays_out_of_windows() {
    let Some(_desktop) = desktop() else { return };
    let window = Window::new().unwrap();
    window.listen(Rc::new(|_| panic!("made up")));
    let window = found();
    assert_eq!(send(window, WM_QUERYENDSESSION, 0, 0), 1);
    assert_eq!(send(window, WM_CLOSE, 0, 0), 0);
    // SAFETY: only asks whether there is such a window.
    assert!(unsafe { IsWindow(Some(window)) }.as_bool());
}

#[test]
fn one_engine_at_a_time() {
    let folder = Folder::new();
    let log = folder.log();
    let address = format!(r"\\.\pipe\kairo-test-{}", std::process::id());
    let take = || OnlyEngine::take(&address, &log).map(drop);
    let first = OnlyEngine::take(&address, &log).unwrap();
    thread::scope(|scope| {
        let second = scope.spawn(take).join().unwrap();
        assert_eq!(second, Err("another kairo-engine is running".to_owned()));
        // One that comes while the first is ending gets its place.
        let third = scope.spawn(take);
        thread::sleep(Duration::from_millis(300));
        drop(first);
        assert_eq!(third.join().unwrap(), Ok(()));
        // One that crashes leaves its place, too.
        let crashes = || std::mem::forget(OnlyEngine::take(&address, &log).unwrap());
        scope.spawn(crashes).join().unwrap();
        assert_eq!(scope.spawn(take).join().unwrap(), Ok(()));
    });
    assert_eq!(folder.events(&log), [Event::AnotherRuns]);
}
