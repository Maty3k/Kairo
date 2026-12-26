// SPDX-License-Identifier: GPL-3.0-or-later
//! What to record: a window, a monitor, or the window that fills its screen (`--front`). Kairo's
//! own list of games comes later (docs/PLAN.md §2.4, M4); until then [`Chooser`] goes by what is in
//! front. Nothing here opens a program or reads a title (CLAUDE.md, house rule 3 and privacy).

use kairo_core::timeline::HNS_PER_SECOND;

/// How long a window has to fill its screen in front until it is recorded \[proposed\]: longer than
/// a game's opening windows and a look at a video in full screen.
const STAYS_HNS: i64 = 5 * HNS_PER_SECOND;

/// A window that fills its screen in front of the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fullscreen {
    /// Its handle.
    pub window: isize,
    /// The program it belongs to.
    pub pid: u32,
}

/// Chooses what `--front` records: a window that has filled its screen in front for five seconds.
/// It stays the chosen one until another window does the same, whatever else comes to the front in
/// between. A new window of the same program is chosen at once, since a game changes its window
/// when it goes to full screen or starts its match.
#[derive(Debug, Default)]
pub struct Chooser {
    chosen: Option<Fullscreen>,
    /// The chosen window can't be recorded any more.
    ended: bool,
    /// Another window that fills its screen in front, and since when.
    waiting: Option<(Fullscreen, i64)>,
}

impl Chooser {
    /// A look at what is in front at `now_hns`: the window that fills its screen, if one does. It
    /// gives the window to record from now on, when that is another one than before.
    pub fn look(&mut self, now_hns: i64, front: Option<Fullscreen>) -> Option<Fullscreen> {
        let recorded = self.chosen.filter(|_| !self.ended);
        let Some(front) = front.filter(|front| Some(*front) != recorded) else {
            self.waiting = None;
            return None;
        };
        let since = match self.waiting {
            Some((window, since)) if window == front => since,
            _ => now_hns,
        };
        let known = self.chosen.is_some_and(|chosen| chosen.pid == front.pid);
        if !known && now_hns - since < STAYS_HNS {
            self.waiting = Some((front, since));
            return None;
        }
        *self = Chooser {
            chosen: Some(front),
            ended: false,
            waiting: None,
        };
        Some(front)
    }

    /// The chosen window has closed, or its capture has ended for another reason. It is chosen
    /// again if it is still there.
    pub fn ended(&mut self) {
        self.ended = true;
    }
}

#[cfg(windows)]
pub use found::{Found, fullscreen, is_window, monitor, window};

#[cfg(windows)]
mod found {
    use kairo_capture::capture::{self, Target};
    use kairo_capture::report::Ended;
    use kairo_display::DisplayTarget;
    use kairo_window::platform::{foreground_window, process_of};

    use super::Fullscreen;

    /// What to record, and where it is.
    #[derive(Debug, Clone)]
    pub struct Found {
        /// The monitor, or the one the window is on.
        pub display: DisplayTarget,
        /// The whole monitor, or the window.
        pub target: Target,
        /// The program whose sound goes with it. A monitor has none.
        pub pid: Option<u32>,
    }

    /// The window that fills its screen in front, if one does. Kairo's own never counts.
    pub fn fullscreen() -> Option<Fullscreen> {
        let front = foreground_window().ok().flatten()?;
        let counts = front.fullscreen && front.pid != std::process::id();
        counts.then_some(Fullscreen {
            window: front.window,
            pid: front.pid,
        })
    }

    /// Whether there is a window with this handle.
    pub fn is_window(window: isize) -> bool {
        process_of(window).is_ok()
    }

    /// The window with this handle, or [`Ended::Closed`] if it is gone. It can be on no active
    /// display for a moment, as while a monitor switches its mode: that is [`Ended::Failed`].
    pub fn window(window: isize) -> Result<Found, Ended> {
        let pid = process_of(window).map_err(|_| Ended::Closed)?;
        let monitor = capture::monitor_of(window);
        let on = |display: &DisplayTarget| Some(display.hmonitor) == monitor;
        let display = displays()?.into_iter().find(on);
        let nowhere = || Ended::Failed("the window isn't on an active display".to_owned());
        Ok(Found {
            display: display.ok_or_else(nowhere)?,
            target: Target::Window(window),
            pid: Some(pid),
        })
    }

    /// The monitor with this `monitorDevicePath`, or [`Ended::Closed`] if it isn't an active
    /// display.
    pub fn monitor(path: &str) -> Result<Found, Ended> {
        let displays = displays()?;
        let display = kairo_display::find_by_path(&displays, path);
        Ok(Found {
            display: display.ok_or(Ended::Closed)?.clone(),
            target: Target::Monitor,
            pid: None,
        })
    }

    fn displays() -> Result<Vec<DisplayTarget>, Ended> {
        kairo_display::targets().map_err(|e| Ended::Failed(format!("the displays: {e}")))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use kairo_window::platform::{Frame, Window};

        #[test]
        fn a_window_and_its_monitor_are_found_until_the_window_has_gone() {
            if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
                return eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
            }
            kairo_display::make_dpi_aware();
            let first = displays().unwrap().remove(0);
            let whole = monitor(&first.device_path.to_ascii_uppercase()).unwrap();
            assert_eq!((whole.target, whole.pid), (Target::Monitor, None));
            assert_eq!(whole.display, first);
            assert_eq!(monitor("\\\\?\\DISPLAY#NOWHERE").err(), Some(Ended::Closed));

            let (left, top) = (first.rect.left + 8, first.rect.top + 8);
            let make =
                |left| Window::create("KairoTarget", "Kairo", Frame::Popup, left, top, 64, 64);
            let own = make(left).unwrap();
            own.show(false);
            let found = window(own.hwnd()).unwrap();
            assert_eq!(found.target, Target::Window(own.hwnd()));
            assert_eq!(found.pid, Some(std::process::id()));
            assert_eq!(found.display, first);
            let away = make(first.rect.left - 30_000).unwrap();
            away.show(false);
            assert!(matches!(window(away.hwnd()), Err(Ended::Failed(_))));
            let gone = own.hwnd();
            assert!(is_window(gone));
            drop(own);
            assert_eq!(window(gone).err(), Some(Ended::Closed));
            assert!(!is_window(gone));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: Fullscreen = Fullscreen {
        window: 11,
        pid: 100,
    };
    const VIDEO: Fullscreen = Fullscreen {
        window: 22,
        pid: 200,
    };

    /// Looks twice a second and says when what was chosen, in half seconds.
    fn choices(chooser: &mut Chooser, looks: &[(usize, Option<Fullscreen>)]) -> Vec<(i64, isize)> {
        let looks = looks.iter().flat_map(|(times, front)| vec![*front; *times]);
        let looks = (0..).zip(looks);
        let chosen = looks.filter_map(|(n, front)| {
            let now_hns = n * HNS_PER_SECOND / 2;
            Some((n, chooser.look(now_hns, front)?.window))
        });
        chosen.collect()
    }

    #[test]
    fn a_window_is_chosen_after_five_seconds_in_front_and_only_once() {
        let looks = [(3, None), (60, Some(GAME))];
        assert_eq!(choices(&mut Chooser::default(), &looks), [(13, 11)]);
    }

    #[test]
    fn a_short_look_at_something_else_starts_the_wait_again_and_changes_no_choice() {
        let mut chooser = Chooser::default();
        let looks = [(9, Some(GAME)), (1, None), (11, Some(GAME))];
        assert_eq!(choices(&mut chooser, &looks), [(20, 11)]);
        // Out to the desktop for a minute, four seconds of a video, and back.
        let looks = [(120, None), (8, Some(VIDEO)), (30, Some(GAME))];
        assert_eq!(choices(&mut chooser, &looks), []);
        // Two others in turn: neither stays.
        let other = Fullscreen {
            window: 33,
            pid: 300,
        };
        let looks = [(8, Some(VIDEO)), (8, Some(other)), (8, Some(VIDEO))];
        assert_eq!(choices(&mut chooser, &looks), []);
    }

    #[test]
    fn another_window_that_stays_takes_over() {
        let mut chooser = Chooser::default();
        let looks = [(20, Some(GAME)), (20, Some(VIDEO)), (20, Some(GAME))];
        assert_eq!(
            choices(&mut chooser, &looks),
            [(10, 11), (30, 22), (50, 11)]
        );
    }

    #[test]
    fn a_new_window_of_the_same_program_takes_over_at_once() {
        let mut chooser = Chooser::default();
        let bigger = Fullscreen { window: 12, ..GAME };
        let looks = [(20, Some(GAME)), (20, Some(bigger))];
        assert_eq!(choices(&mut chooser, &looks), [(10, 11), (20, 12)]);
    }

    #[test]
    fn a_window_whose_capture_ended_is_chosen_again_if_it_is_still_there() {
        let mut chooser = Chooser::default();
        assert_eq!(choices(&mut chooser, &[(20, Some(GAME))]), [(10, 11)]);
        chooser.ended();
        assert_eq!(
            choices(&mut chooser, &[(4, None), (9, Some(GAME))]),
            [(4, 11)]
        );
        chooser.ended();
        // It has gone: the next program waits its five seconds.
        assert_eq!(choices(&mut chooser, &[(20, Some(VIDEO))]), [(10, 22)]);
    }
}
