// SPDX-License-Identifier: GPL-3.0-or-later
//! The hand-over from WGC's callback to the thread that uses the frames
//! (docs/research/08-capture-rust.md §3.2): room for one frame, and the newest wins. The lock is
//! held only to swap a value, so the callback never waits for the consumer's work.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// When a frame was shown and when it came, in QPC 100 ns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// The frame's `SystemRelativeTime`.
    pub ts_hns: i64,
    /// When its `FrameArrived` ran.
    pub arr_hns: i64,
}

/// What came since the last [`Mailbox::take`].
#[derive(Debug, PartialEq, Eq)]
pub struct Taken<F> {
    /// The frames a newer one replaced, oldest first.
    pub replaced: Vec<Stamp>,
    /// The newest frame's times.
    pub stamp: Stamp,
    /// The newest frame.
    pub frame: F,
}

struct Inner<F> {
    newest: Option<(Stamp, F)>,
    replaced: Vec<Stamp>,
    closed: bool,
}

/// The mailbox.
pub struct Mailbox<F>(Mutex<Inner<F>>);

impl<F> Default for Mailbox<F> {
    fn default() -> Self {
        Mailbox(Mutex::new(Inner {
            newest: None,
            replaced: Vec::new(),
            closed: false,
        }))
    }
}

impl<F> Mailbox<F> {
    /// Puts a frame in, its arrival read from `now` under the lock, so arrivals never go back.
    /// Returns the frame to give back to WGC, if any: the one this one replaced, or this one once
    /// the mailbox is closed.
    pub fn put(&self, frame: F, ts_hns: i64, now: impl FnOnce() -> i64) -> Option<F> {
        let mut inner = self.lock();
        if inner.closed {
            return Some(frame);
        }
        let arr_hns = now();
        let (stamp, old) = inner.newest.replace((Stamp { ts_hns, arr_hns }, frame))?;
        inner.replaced.push(stamp);
        Some(old)
    }

    /// Takes the newest frame, if one came.
    pub fn take(&self) -> Option<Taken<F>> {
        let mut inner = self.lock();
        let (stamp, frame) = inner.newest.take()?;
        Some(Taken {
            replaced: std::mem::take(&mut inner.replaced),
            stamp,
            frame,
        })
    }

    /// Takes no more frames: every arrival is before this call's end. What is there stays.
    /// Returns whether it was open until now.
    pub fn close(&self) -> bool {
        !std::mem::replace(&mut self.lock().closed, true)
    }

    fn lock(&self) -> MutexGuard<'_, Inner<F>> {
        // Nothing panics while holding it, and every state it can be left in is a valid one.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn stamp(ts_hns: i64, arr_hns: i64) -> Stamp {
        Stamp { ts_hns, arr_hns }
    }

    #[test]
    fn the_newest_frame_wins_and_the_replaced_ones_leave_their_times() {
        let mailbox = Mailbox::default();
        assert_eq!(mailbox.take(), None);
        assert_eq!(mailbox.put("a", 10, || 11), None);
        assert_eq!(mailbox.put("b", 20, || 21), Some("a"));
        assert_eq!(mailbox.put("c", 15, || 22), Some("b"), "newest by arrival");
        let taken = mailbox.take();
        let replaced = vec![stamp(10, 11), stamp(20, 21)];
        let (stamp, frame) = (stamp(15, 22), "c");
        assert_eq!(
            taken,
            Some(Taken {
                replaced,
                stamp,
                frame
            })
        );
        assert_eq!(mailbox.take(), None);
        assert_eq!(mailbox.put("d", 30, || 31), None);
        assert_eq!(
            mailbox.take().map(|t| (t.replaced, t.frame)),
            Some((vec![], "d"))
        );
    }

    #[test]
    fn once_closed_it_hands_frames_back_and_keeps_what_it_had() {
        let mailbox = Mailbox::default();
        mailbox.put("a", 10, || 11);
        assert!(mailbox.close());
        assert!(!mailbox.close());
        let unread = || unreachable!("the clock isn't read");
        assert_eq!(mailbox.put("b", 20, unread), Some("b"));
        assert_eq!(mailbox.take().map(|t| t.frame), Some("a"));
        assert_eq!(mailbox.take(), None);
    }

    /// Every frame put in comes out once, taken or replaced, in order of arrival.
    #[test]
    fn no_frame_is_lost_or_told_twice_between_two_threads() {
        const FRAMES: i64 = 20_000;
        let mailbox = Arc::new(Mailbox::default());
        let clock = Arc::new(AtomicI64::new(0));
        let writer = {
            let (mailbox, clock) = (Arc::clone(&mailbox), Arc::clone(&clock));
            std::thread::spawn(move || {
                for n in 0..FRAMES {
                    mailbox.put(n, n, || clock.fetch_add(1, Ordering::SeqCst));
                }
                mailbox.close();
            })
        };
        let mut seen = Vec::new();
        while seen.last() != Some(&(FRAMES - 1)) {
            if let Some(taken) = mailbox.take() {
                assert_eq!(taken.stamp.ts_hns, taken.frame);
                seen.extend(taken.replaced.iter().map(|s| s.ts_hns));
                seen.push(taken.frame);
            }
        }
        writer.join().unwrap();
        assert!(seen.iter().copied().eq(0..FRAMES));
    }
}
