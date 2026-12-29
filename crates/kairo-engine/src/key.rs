// SPDX-License-Identifier: GPL-3.0-or-later
//! The save key, noticed a second way.
//!
//! Windows tells the engine of each press (`RegisterHotKey`), unless the game in front has switched
//! that off. A program that asks for the keyboard with `RIDEV_NOHOTKEYS` takes away the keys of all
//! others while it is in front, and nobody is told (Microsoft Learn, "RAWINPUTDEVICE structure").
//! In one game a press of the owner's left no trace in the log (2026-12-29); that this is why is
//! \[Unverified\].
//!
//! So while there is something to save, the engine also looks every 8 ms whether its key is down.
//! A press that it sees and that Windows doesn't tell of begins a save all the same, and the log
//! says so (`keySeen`). While a program that runs as administrator is in front, Windows says that
//! every key is up, and this way sees nothing.
//!
//! It looks at the save key and at no other, except in the moment that one goes down: then at Alt,
//! Ctrl, Shift and the Windows keys. Nothing is kept but the time of the press.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::service::{SAVE_KEY, now_hns};

/// How often the engine looks (docs/PLAN.md §2.5). Even a quick tap lasts for several looks.
const EVERY: Duration = Duration::from_millis(8);
/// How long ago a press was when it is told, in 100 ns. By then Windows has told of it, if it does.
const GRACE_HNS: i64 = 100 * 10_000;

/// Says which keys are down.
pub trait Keys: Send + 'static {
    /// Whether the save key is.
    fn down(&mut self) -> bool;

    /// Which of the keys to hold with it are, as `RegisterHotKey` takes them: `MOD_ALT` and so on.
    fn held(&mut self) -> u32;
}

/// Looks at the key while it is switched on, on a thread of its own that ends with it.
pub struct KeyWatch {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    on: AtomicBool,
    over: AtomicBool,
}

impl KeyWatch {
    /// It is off at first. `tell` gets the time of each press, QPC time in 100 ns, once Windows
    /// must have told of it too.
    pub fn new(mut keys: impl Keys, tell: impl Fn(i64) + Send + 'static) -> io::Result<KeyWatch> {
        let shared = Arc::<Shared>::default();
        let its = Arc::clone(&shared);
        let watch = move || {
            let mut seen = Seen::default();
            while !its.over.load(Ordering::Acquire) {
                if its.on.load(Ordering::Acquire) {
                    thread::sleep(EVERY);
                    if let Some(at_hns) = seen.look(now_hns(), &mut keys) {
                        tell(at_hns);
                    }
                } else {
                    seen = Seen::default();
                    thread::park();
                }
            }
        };
        let thread = thread::Builder::new().name("kairo-key".to_owned());
        let thread = Some(thread.spawn(watch)?);
        Ok(KeyWatch { shared, thread })
    }

    /// Switches it on or off.
    pub fn set(&self, on: bool) {
        if self.shared.on.swap(on, Ordering::AcqRel) != on {
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }
}

impl Drop for KeyWatch {
    fn drop(&mut self) {
        self.shared.over.store(true, Ordering::Release);
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What was seen of the key.
#[derive(Default)]
struct Seen {
    /// Whether it was down at the last look.
    down: Option<bool>,
    /// When it was pressed, until that is told.
    pressed_hns: Option<i64>,
}

impl Seen {
    /// One look at this time. Gives the time of a press once it is [`GRACE_HNS`] old.
    fn look(&mut self, now_hns: i64, keys: &mut impl Keys) -> Option<i64> {
        let down = keys.down();
        // If it is down at the first look, nobody knows since when.
        let was_up = self.down.replace(down) == Some(false);
        // As with `RegisterHotKey`: one key more is another shortcut, and holding it is one press.
        if was_up && down && keys.held() == SAVE_KEY.modifiers {
            self.pressed_hns.get_or_insert(now_hns);
        }
        self.pressed_hns.take_if(|at| now_hns - *at >= GRACE_HNS)
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::atomic::{AtomicU32, AtomicU64};
    use std::time::Instant;

    use super::*;

    /// Keys that nobody presses but the test.
    #[derive(Clone, Default)]
    pub(crate) struct MadeUpKeys {
        pub(crate) down: Arc<AtomicBool>,
        pub(crate) held: Arc<AtomicU32>,
        /// How often somebody looked.
        pub(crate) looks: Arc<AtomicU64>,
        /// What this one has said last.
        said: bool,
    }

    impl Keys for MadeUpKeys {
        fn down(&mut self) -> bool {
            self.looks.fetch_add(1, SeqCst);
            self.said = self.down.load(SeqCst);
            self.said
        }

        fn held(&mut self) -> u32 {
            assert!(self.said, "asked for other keys, and the save key is up");
            self.held.load(SeqCst)
        }
    }

    impl MadeUpKeys {
        /// Taps the save key, with what belongs to it, for as long as it takes to be seen.
        pub(crate) fn tap(&self) {
            self.held.store(SAVE_KEY.modifiers, SeqCst);
            for down in [false, true, false] {
                self.down.store(down, SeqCst);
                self.wait_for_looks();
            }
        }

        fn wait_for_looks(&self) {
            let (before, began) = (self.looks.load(SeqCst), Instant::now());
            while self.looks.load(SeqCst) < before + 3 {
                assert!(began.elapsed() < Duration::from_secs(10), "nobody looks");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};

    use super::testing::MadeUpKeys;
    use super::*;

    const ALT: u32 = 0x1;
    const CTRL: u32 = 0x2;
    const SHIFT: u32 = 0x4;
    const WIN: u32 = 0x8;
    const LOOK_HNS: i64 = 80_000;

    /// What is told when each look finds this: the key down or not, and what is held with it.
    fn told(looks: &[(bool, u32)]) -> Vec<(i64, i64)> {
        let (mut seen, mut keys) = (Seen::default(), MadeUpKeys::default());
        let mut look = |(i, (down, held)): (usize, &(bool, u32))| {
            keys.down.store(*down, SeqCst);
            keys.held.store(*held, SeqCst);
            let now = i as i64 * LOOK_HNS;
            seen.look(now, &mut keys).map(|at| (at, now))
        };
        looks.iter().enumerate().filter_map(&mut look).collect()
    }

    /// Up, down for `long` looks, and up again until everything is told.
    fn tap(long: usize, held: u32) -> Vec<(bool, u32)> {
        let up = [(false, held)];
        let down = [(true, held)].repeat(long);
        [&up[..], &down, &up.repeat(20)].concat()
    }

    #[test]
    fn a_press_is_told_once_with_its_own_time() {
        // At the first look after 100 ms, which is the 13th after the press.
        let once = [(LOOK_HNS, 14 * LOOK_HNS)];
        for long in [1, 6, 200] {
            assert_eq!(told(&tap(long, ALT)), once, "held for {long} looks");
        }
        let twice = [tap(6, ALT), tap(6, ALT)].concat();
        assert_eq!(told(&twice).len(), 2);
    }

    #[test]
    fn only_the_save_key_with_what_belongs_to_it_counts() {
        for held in [0, CTRL, SHIFT, WIN, ALT | CTRL, ALT | SHIFT, ALT | WIN] {
            assert_eq!(told(&tap(6, held)), [], "{held}");
        }
        // Alt comes too late, or is only let go.
        let late = [vec![(false, 0), (true, 0)], [(true, ALT)].repeat(20)].concat();
        assert_eq!(told(&late), []);
        let gone = [vec![(false, ALT), (true, ALT)], [(true, 0)].repeat(20)].concat();
        assert_eq!(told(&gone).len(), 1);
    }

    #[test]
    fn a_key_that_is_down_from_the_start_is_no_press() {
        let looks = [vec![(true, ALT)], tap(6, ALT)].concat();
        assert_eq!(told(&looks[..15]), []);
        assert_eq!(told(&looks).len(), 1);
    }

    #[test]
    fn it_looks_only_while_it_is_switched_on() {
        let keys = MadeUpKeys::default();
        let (tell, heard) = mpsc::channel();
        let watch = KeyWatch::new(keys.clone(), move |at| tell.send(at).unwrap()).unwrap();
        // Nobody looks, so nobody sees this.
        let unseen = || {
            keys.held.store(ALT, SeqCst);
            keys.down.store(true, SeqCst);
            let told = heard.recv_timeout(Duration::from_millis(300));
            assert_eq!(told, Err(RecvTimeoutError::Timeout));
            keys.down.store(false, SeqCst);
        };
        unseen();
        assert_eq!(keys.looks.load(SeqCst), 0);

        watch.set(true);
        for _ in 0..2 {
            let before = now_hns();
            keys.tap();
            let at = heard.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!((before..=now_hns() - GRACE_HNS).contains(&at));
        }

        watch.set(false);
        let looks = keys.looks.load(SeqCst);
        thread::sleep(Duration::from_millis(100));
        unseen();
        // One may have been on its way.
        assert!(keys.looks.load(SeqCst) <= looks + 1);

        // The thread, and with it the sender, ends with the watch, also while that is on.
        watch.set(true);
        drop(watch);
        assert_eq!(heard.try_recv(), Err(TryRecvError::Disconnected));
    }
}
