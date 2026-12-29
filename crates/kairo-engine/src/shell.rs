// SPDX-License-Identifier: GPL-3.0-or-later
//! The first thread: a hidden window that hears the key, the lock, the screens and Windows' end.
//! It never waits, except at the engine's end.
//!
//! # How the engine ends
//!
//! There are four reasons ([`End`]) and one way. The first reason counts, and any thread can give
//! it to [`Control::end`].
//!
//! 1. No save begins from here on, and the log says so if one is asked for. The recorder is told to
//!    stop, and finishes the saves it has.
//! 2. The news' thread passes on what the recorder tells until that has stopped. A clip that is
//!    being written gets the time it needs: on a slow disk, five minutes of footage take longer than
//!    anything else here. After the last one the recorder has 15 s to stop. A save that has no end by
//!    then ends as `clip.failed`. Then this thread closes the pipe, which sends what is still
//!    queued.
//! 3. The first thread waits for that, for at most 3 s more, and still hears its messages. Then it
//!    sees to it that the log is in its file, for at most 1 s. [`Shell::run`] returns, and the
//!    window goes with all it asked Windows for, such as the key.
//! 4. The caller drops the recorder, and last of all [`OnlyEngine`], so that a new engine can start.
//!
//! **When Windows ends**, the first three happen before the window answers `WM_ENDSESSION`, because
//! the process can be gone right after. For that Windows gives a program without a visible window
//! 5 s, and 30 s if it said why when it was asked. (Microsoft Learn, "Application Shutdown Changes
//! in Windows Vista", ms700677.) So if a clip is being saved, the engine says so in its answer to
//! `WM_QUERYENDSESSION`. The answer itself is always yes. The 15 s are then for the saves too, also
//! if the engine was already ending: a clip that takes longer is lost.
//!
//! [`OnlyEngine`]: crate::platform::OnlyEngine

#![cfg(windows)]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use kairo_rpc::Notification;

use crate::cli::exit;
use crate::key::{KeyWatch, Keys};
use crate::log::{Event, Need};
use crate::pipeline::News;
use crate::platform::Keyboard;
use crate::platform::window::{self, Message, Window};
use crate::service::{self, Change, Clients, Control, End, SAVE_KEY};

/// How often the first thread asks Windows again for what it didn't get. Another program can give
/// the key up at any time, and Windows tells nobody.
const AGAIN: Duration = Duration::from_secs(2);
/// How long the log may take at the end.
const FLUSH_LIMIT: Duration = Duration::from_secs(1);

/// The first thread, once it has its window.
pub struct Shell {
    window: Window,
    /// Tells the window of the presses that Windows doesn't.
    watch: KeyWatch,
}

impl Shell {
    /// Makes the hidden window. [`Shell::run`] then belongs on the same thread.
    pub fn new() -> Result<Shell, String> {
        Shell::with_keys(Keyboard)
    }

    pub(crate) fn with_keys(keys: impl Keys) -> Result<Shell, String> {
        let window = Window::new()?;
        let watch = KeyWatch::new(keys, window.seer());
        let watch = watch.map_err(|error| format!("the key's thread: {}", error.kind()))?;
        Ok(Shell { window, watch })
    }

    /// Runs the engine until it ends, and gives its exit code. `news` comes from the recorder, and
    /// `clients` is the pipe's server. Without one the engine ends at once, by the same way.
    pub fn run(
        self,
        control: &Arc<Control>,
        news: Receiver<News>,
        clients: Option<Box<dyn Clients>>,
    ) -> u8 {
        let first = First::new(self, control);
        if clients.is_none() {
            control.end(End::Pipe);
        }
        service::pass_on(control, news, clients.unwrap_or_else(|| Box::new(Nobody)));
        while control.ending().is_none() {
            first.ask();
            window::dispatch(AGAIN);
        }
        first.finish();
        control.ending().map_or(exit::FAILED, End::code)
    }
}

struct Nobody;

impl Clients for Nobody {
    fn tell(&self, _news: Notification) {}
    fn close(self: Box<Self>) {}
}

/// What the window's messages lead to.
pub(crate) struct First {
    window: Window,
    watch: KeyWatch,
    control: Arc<Control>,
    /// What Windows said last about each [`Need`].
    got: [Cell<Option<Result<(), u32>>>; 3],
}

impl First {
    pub(crate) fn new(shell: Shell, control: &Arc<Control>) -> Rc<First> {
        let first = Rc::new(First {
            window: shell.window,
            watch: shell.watch,
            control: Arc::clone(control),
            got: Default::default(),
        });
        let listener = Rc::downgrade(&first);
        first.window.listen(Rc::new(move |message| {
            if let Some(first) = listener.upgrade() {
                first.hear(message);
            }
        }));
        control.wake_with(first.window.waker());
        first
    }

    pub(crate) fn hear(&self, message: Message) {
        let control = &self.control;
        match message {
            Message::Pressed { at_hns } => control.pressed(at_hns),
            Message::Seen { at_hns } => control.seen(at_hns),
            Message::Changed(change) => control.changed(change),
            Message::Awake => {
                control.changed(Change::Asleep(false));
                // What it said about the screens before may no longer be true.
                self.got[Need::Screens as usize].set(None);
                self.ask();
            }
            Message::Close => control.end(End::Asked),
            Message::WindowsAsks => {
                let saving = control.saving();
                control.log().write(Event::WindowsEnds { saving });
                self.window.hold_windows_end(saving > 0);
            }
            Message::WindowsEnds => {
                // A save may have begun since it asked.
                self.window.hold_windows_end(control.saving() > 0);
                control.end(End::Windows);
                self.finish();
            }
            Message::WindowsStays => self.window.hold_windows_end(false),
            Message::Woken => {
                if control.saving() == 0 {
                    self.window.hold_windows_end(false);
                }
            }
        }
    }

    /// Asks Windows for whatever the engine doesn't have yet. It looks at the key itself while it
    /// records, if the key is its own: another program's press is none of its business.
    pub(crate) fn ask(&self) {
        self.need(Need::Key, || self.window.take_key(SAVE_KEY));
        self.need(Need::Lock, || {
            for change in self.window.hear_lock()? {
                self.control.changed(change);
            }
            Ok(())
        });
        self.need(Need::Screens, || self.window.hear_screens());
        let has_key = self.got[Need::Key as usize].get() == Some(Ok(()));
        self.watch.set(has_key && self.control.records());
    }

    fn need(&self, what: Need, ask: impl FnOnce() -> Result<(), u32>) {
        let got = &self.got[what as usize];
        if got.get() == Some(Ok(())) {
            return;
        }
        let now = ask();
        if got.replace(Some(now)) != Some(now) {
            self.control.log().write(match now {
                Ok(()) => Event::Ready { what },
                Err(error) => Event::NotReady { what, error },
            });
        }
    }

    /// The third step of the end. If Windows ends while the engine is already waiting here, this
    /// runs again inside itself, and both leave when the wait is over.
    fn finish(&self) {
        while !self.control.has_ended() {
            window::dispatch(Duration::from_millis(100));
        }
        self.control.log().flush(FLUSH_LIMIT);
    }
}
