// SPDX-License-Identifier: GPL-3.0-or-later
//! The job runner's safety stops (docs/milestones/M1.md, Formats): `kairo-devrun` runs no job while
//! a game runs or another program's fullscreen window is in front, so no test gets in the way of
//! whoever uses the PC.
//!
//! `kairo-devrun` looks twice a second, and a [`Lookout`] judges each [`Look`]. The rules are here,
//! as functions of plain values, so CI tests them on every system:
//!
//! - **A game runs**: a program's file name is on the committed list, `known-games.txt`, or on the
//!   owner's own, `C:\kairo\state\games.txt`. It counts minimised or in a small window too, and
//!   whoever started it.
//! - **Another program's fullscreen window is in front**: the window covers its whole monitor
//!   ([`watch::is_fullscreen`]), and its process isn't one of the job's.
//! - **A check is blind**: it got no answer from Windows [`BLIND_AFTER`] looks in a row, which takes
//!   2 seconds. A missed look or two stops nothing, but a new job waits until a look saw everything.
//!
//! "No window is in front" is an answer, not a missed look. Windows gives it on the sign-in screen,
//! behind a permission prompt and on an empty desktop: nobody plays there, and a game that waits
//! behind it is still seen by its name.

use std::collections::BTreeMap;
use std::fmt;

use crate::job::EndReason;
use crate::watch;

/// How often `kairo-devrun` looks, in milliseconds. A job must have stopped within 2 seconds.
pub const LOOK_EVERY_MS: u64 = 500;
/// How many looks in a row a check may miss before it counts as blind: 2 seconds of them.
pub const BLIND_AFTER: u32 = 4;

/// The committed list of well-known games.
const KNOWN_GAMES: &str = include_str!("known-games.txt");

/// Those of them that run with an anti-cheat.
const ANTI_CHEAT_GAMES: &str = include_str!("anti-cheat-games.txt");

/// Whether `program`, a file name in any case, is a well-known game with an anti-cheat: Kairo's
/// first run in one is a practice or unranked match with its player at the PC (CLAUDE.md), never a
/// benchmark.
pub fn has_anti_cheat(program: &str) -> bool {
    let program = program.trim().to_lowercase();
    file_names(ANTI_CHEAT_GAMES).any(|name| name == program)
}

/// The programs that count as games, by file name and without case.
#[derive(Debug, Clone)]
pub struct Games {
    /// Each name in lower case, and whether it is on the committed list.
    names: BTreeMap<String, bool>,
}

impl Games {
    /// The games on the committed list.
    pub fn known() -> Self {
        Self {
            names: file_names(KNOWN_GAMES).map(|name| (name, true)).collect(),
        }
    }

    /// Adds the owner's own list: one file name a line, as Task Manager's Details tab shows it.
    /// Empty lines and lines that start with # don't count.
    pub fn add_own(&mut self, list: &str) {
        for name in file_names(list) {
            self.names.entry(name).or_insert(false);
        }
    }

    /// The first game among the running programs.
    fn find(&self, running: &[Program]) -> Option<Stop> {
        running.iter().find_map(|program| {
            let known = self.names.get(&program.name.to_lowercase())?;
            Some(Stop::Game(known.then(|| program.name.clone())))
        })
    }
}

/// The file names on a list, in lower case. A folder, quotes or a missing `.exe` don't matter: the
/// owner should be able to trust a line they typed or pasted.
fn file_names(list: &str) -> impl Iterator<Item = String> {
    list.lines()
        .map(|line| line.trim().trim_matches('"'))
        .filter(|line| !line.starts_with('#'))
        .filter_map(watch::exe_file_name)
        .map(|name| {
            let name = name.trim().to_lowercase();
            if name.ends_with(".exe") {
                name
            } else {
                name + ".exe"
            }
        })
}

/// A running program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// Its process id.
    pub pid: u32,
    /// Its file name, without a folder.
    pub name: String,
}

/// Which window is in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// None at all.
    Nothing,
    /// A window of the process `pid`; `fullscreen` if it covers its whole monitor.
    Window { pid: u32, fullscreen: bool },
}

/// What `kairo-devrun` saw in one look; `None` where Windows gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// The window in front.
    pub front: Option<Front>,
    /// Every running program.
    pub running: Option<Vec<Program>>,
    /// The processes of the job, and `kairo-devrun`'s own.
    pub ours: Option<Vec<u32>>,
}

/// Why a job has to stop, or can't start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// A game runs: its name, or `None` if only the owner's own list has it, which stays private.
    Game(Option<String>),
    /// Another program's fullscreen window is in front: the program's name, if it is known.
    Fullscreen(Option<String>),
    /// A check is blind: what Windows didn't say.
    Blind(&'static str),
}

impl Stop {
    /// The reason that the job's result gives.
    pub fn reason(&self) -> EndReason {
        match self {
            Self::Game(_) => EndReason::Game,
            Self::Fullscreen(_) => EndReason::Fullscreen,
            Self::Blind(_) => EndReason::Blind,
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Game(Some(name)) => write!(f, "a game runs: {name}"),
            Self::Game(None) => f.write_str("a game on the owner's own list runs"),
            Self::Fullscreen(Some(name)) => {
                write!(f, "another program's fullscreen window is in front: {name}")
            }
            Self::Fullscreen(None) => {
                f.write_str("another program's fullscreen window is in front")
            }
            Self::Blind(what) => write!(f, "for 2 seconds Windows didn't say {what}"),
        }
    }
}

/// What a look means for a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing is in the way.
    Clear,
    /// A check missed this look. A running job goes on; a new one waits for the next look.
    Missed,
    /// The job has to stop, or can't start.
    Stop(Stop),
}

/// Judges the looks of one job.
#[derive(Debug, Clone)]
pub struct Lookout {
    games: Games,
    /// How many looks in a row each check has missed.
    missed_front: u32,
    missed_running: u32,
}

impl Lookout {
    /// A lookout for these games, and for other programs' fullscreen windows.
    pub fn new(games: Games) -> Self {
        Self {
            games,
            missed_front: 0,
            missed_running: 0,
        }
    }

    /// Judges the next look.
    pub fn judge(&mut self, look: &Look) -> Verdict {
        let running = look.running.as_deref();
        if let Some(stop) = running.and_then(|programs| self.games.find(programs)) {
            return Verdict::Stop(stop);
        }
        let mut front_seen = look.front.is_some();
        if let Some(Front::Window {
            pid,
            fullscreen: true,
        }) = look.front
        {
            match &look.ours {
                Some(ours) if ours.contains(&pid) => {}
                Some(_) => {
                    let program = running.and_then(|all| all.iter().find(|p| p.pid == pid));
                    return Verdict::Stop(Stop::Fullscreen(program.map(|p| p.name.clone())));
                }
                // Whose window it is can't be told.
                None => front_seen = false,
            }
        }
        self.missed_front = if front_seen { 0 } else { self.missed_front + 1 };
        self.missed_running = if running.is_some() {
            0
        } else {
            self.missed_running + 1
        };
        if self.missed_front >= BLIND_AFTER {
            Verdict::Stop(Stop::Blind("which window is in front"))
        } else if self.missed_running >= BLIND_AFTER {
            Verdict::Stop(Stop::Blind("which programs run"))
        } else if self.missed_front > 0 || self.missed_running > 0 {
            Verdict::Missed
        } else {
            Verdict::Clear
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVRUN: u32 = 100;
    const TESTBED: u32 = 101;
    const BROWSER: u32 = 200;

    fn program(pid: u32, name: &str) -> Program {
        Program {
            pid,
            name: name.to_owned(),
        }
    }

    /// A look with `front` in front, while the job's testbed and a browser run.
    fn look(front: Front) -> Look {
        Look {
            front: Some(front),
            running: Some(vec![
                program(4, "System"),
                program(DEVRUN, "kairo-devrun.exe"),
                program(TESTBED, "testbed.exe"),
                program(BROWSER, "browser.exe"),
            ]),
            ours: Some(vec![DEVRUN, TESTBED]),
        }
    }

    fn window(pid: u32, fullscreen: bool) -> Front {
        Front::Window { pid, fullscreen }
    }

    fn lookout() -> Lookout {
        Lookout::new(Games::known())
    }

    /// `look` with one more program running.
    fn with(mut look: Look, name: &str) -> Look {
        look.running.as_mut().unwrap().push(program(300, name));
        look
    }

    #[test]
    fn games_with_an_anti_cheat_are_known_by_name_in_any_case() {
        for game in [
            "VALORANT-Win64-Shipping.exe",
            "valorant-win64-shipping.EXE",
            "League of Legends.exe",
            "FortniteClient-Win64-Shipping.exe",
            "r5apex_dx12.exe",
            "cs2.exe",
        ] {
            assert!(has_anti_cheat(game), "{game}");
        }
        // PLAN's own games, and names that only look like one.
        for game in [
            "SandFall-Win64-Shipping.exe",
            "HorizonForbiddenWest.exe",
            "HorizonZeroDawnRemastered.exe",
            "notcs2.exe",
            "cs2",
            "",
        ] {
            assert!(!has_anti_cheat(game), "{game}");
        }
        // The list is part of the other one, in the same order: devrun knows every game on it.
        let mut known = KNOWN_GAMES.lines();
        for name in ANTI_CHEAT_GAMES
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            assert!(
                known.any(|k| k == name),
                "{name} isn't in known-games.txt, or out of order"
            );
        }
    }

    #[test]
    fn the_committed_list_is_tidy() {
        let names: Vec<&str> = KNOWN_GAMES
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect();
        assert!(names.len() > 200, "{}", names.len());
        for name in &names {
            assert!(
                name.is_ascii() && *name == name.trim() && !name.contains(['\\', '/', '"']),
                "{name}"
            );
            assert!(name.to_ascii_lowercase().ends_with(".exe"), "{name}");
        }
        for pair in names.windows(2) {
            let (a, b) = (pair[0].to_ascii_lowercase(), pair[1].to_ascii_lowercase());
            assert!(a < b, "{} belongs after {}", pair[0], pair[1]);
        }
        // One of these would keep every job from running on many PCs: launchers and chat run all
        // day, the rest is what jobs start or Windows itself.
        let games = Games::known();
        for name in [
            "steam.exe",
            "EpicGamesLauncher.exe",
            "RiotClientServices.exe",
            "Battle.net.exe",
            "Discord.exe",
            "javaw.exe",
            "explorer.exe",
            "pwsh.exe",
            "cargo.exe",
            "rustc.exe",
            "link.exe",
            "ffmpeg.exe",
            "testbed.exe",
            "kairo-devrun.exe",
            "kairo-harness.exe",
        ] {
            assert_eq!(games.find(&[program(1, name)]), None, "{name}");
        }
    }

    #[test]
    fn a_game_stops_the_job_wherever_its_window_is() {
        for front in [Front::Nothing, window(BROWSER, false), window(300, true)] {
            for name in ["cs2.exe", "CS2.EXE"] {
                assert_eq!(
                    lookout().judge(&with(look(front), name)),
                    Verdict::Stop(Stop::Game(Some(name.to_owned())))
                );
            }
        }
        // Even one that the job itself started.
        let mut own = with(look(window(300, true)), "cs2.exe");
        own.ours.as_mut().unwrap().push(300);
        assert!(matches!(
            lookout().judge(&own),
            Verdict::Stop(Stop::Game(_))
        ));
        // The whole name counts, not a part of it.
        for name in ["cs2", "cs2.exe.bak", "mycs2.exe"] {
            let verdict = lookout().judge(&with(look(Front::Nothing), name));
            assert_eq!(verdict, Verdict::Clear, "{name}");
        }
    }

    #[test]
    fn the_owners_list_counts_but_is_never_repeated() {
        let mut games = Games::known();
        games.add_own(
            "# my games\r\n\r\n  My Game.exe  \r\n\"C:\\Games\\Other\\other.EXE\"\r\nthird\r\nCS2.exe\r\n",
        );
        for name in ["my game.exe", "Other.exe", "THIRD.exe"] {
            let verdict = Lookout::new(games.clone()).judge(&with(look(Front::Nothing), name));
            assert_eq!(verdict, Verdict::Stop(Stop::Game(None)), "{name}");
        }
        // A game on both lists is public knowledge.
        assert_eq!(
            Lookout::new(games.clone()).judge(&with(look(Front::Nothing), "cs2.exe")),
            Verdict::Stop(Stop::Game(Some("cs2.exe".to_owned())))
        );
        // The note is no game, and an empty list adds none.
        for name in ["# my games.exe", ".exe", "games.exe"] {
            assert_eq!(games.find(&[program(1, name)]), None, "{name}");
        }
        let before = Games::known().names.len();
        let mut games = Games::known();
        games.add_own("\n \n#\n\\\n");
        assert_eq!(games.names.len(), before);
    }

    #[test]
    fn only_another_programs_fullscreen_window_stops_the_job() {
        for front in [
            Front::Nothing,
            window(BROWSER, false),
            window(TESTBED, false),
            window(TESTBED, true),
            window(DEVRUN, true),
        ] {
            assert_eq!(lookout().judge(&look(front)), Verdict::Clear, "{front:?}");
        }
        assert_eq!(
            lookout().judge(&look(window(BROWSER, true))),
            Verdict::Stop(Stop::Fullscreen(Some("browser.exe".to_owned())))
        );
        // Without its name too: one that has just started isn't in this look's programs yet.
        assert_eq!(
            lookout().judge(&look(window(999, true))),
            Verdict::Stop(Stop::Fullscreen(None))
        );
        // Nor does it matter that the check for games got no answer.
        let mut half = look(window(BROWSER, true));
        half.running = None;
        assert_eq!(
            lookout().judge(&half),
            Verdict::Stop(Stop::Fullscreen(None))
        );
    }

    #[test]
    fn a_check_that_stays_blind_stops_the_job_and_a_missed_look_does_not() {
        let clear = look(window(BROWSER, false));
        let mut no_front = clear.clone();
        no_front.front = None;
        let mut no_running = clear.clone();
        no_running.running = None;
        // A fullscreen window that can't be told apart from the job's own.
        let mut no_owner = look(window(TESTBED, true));
        no_owner.ours = None;
        for (blind, what) in [
            (&no_front, "which window is in front"),
            (&no_owner, "which window is in front"),
            (&no_running, "which programs run"),
        ] {
            let mut lookout = lookout();
            for _ in 0..3 {
                // One look that saw everything starts the count again.
                for _ in 1..BLIND_AFTER {
                    assert_eq!(lookout.judge(blind), Verdict::Missed, "{what}");
                }
                assert_eq!(lookout.judge(&clear), Verdict::Clear, "{what}");
            }
            for _ in 1..BLIND_AFTER {
                assert_eq!(lookout.judge(blind), Verdict::Missed, "{what}");
            }
            assert_eq!(lookout.judge(blind), Verdict::Stop(Stop::Blind(what)));
        }
        // Each check has its own count: two that miss a look in turn are never blind.
        let mut lookout = lookout();
        for _ in 0..10 {
            assert_eq!(lookout.judge(&no_front), Verdict::Missed);
            assert_eq!(lookout.judge(&no_running), Verdict::Missed);
        }
        // Without the job's processes, a window that isn't fullscreen is still nobody's business.
        let mut no_list = clear.clone();
        no_list.ours = None;
        assert_eq!(lookout.judge(&no_list), Verdict::Clear);
    }

    #[test]
    fn blind_takes_two_seconds() {
        assert_eq!(LOOK_EVERY_MS * u64::from(BLIND_AFTER), 2_000);
    }

    #[test]
    fn each_stop_has_its_reason_and_its_words() {
        let name = Some("x.exe".to_owned());
        for (stop, reason, words) in [
            (
                Stop::Game(name.clone()),
                EndReason::Game,
                "a game runs: x.exe",
            ),
            (
                Stop::Game(None),
                EndReason::Game,
                "a game on the owner's own list runs",
            ),
            (
                Stop::Fullscreen(name),
                EndReason::Fullscreen,
                "another program's fullscreen window is in front: x.exe",
            ),
            (
                Stop::Fullscreen(None),
                EndReason::Fullscreen,
                "another program's fullscreen window is in front",
            ),
            (
                Stop::Blind("which programs run"),
                EndReason::Blind,
                "for 2 seconds Windows didn't say which programs run",
            ),
        ] {
            assert_eq!(stop.reason(), reason);
            assert!(reason.is_abort());
            assert_eq!(stop.to_string(), words);
        }
    }
}
