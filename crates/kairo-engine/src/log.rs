// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine's log: one JSON line for each [`Event`], in `engine.log`, with one older file kept.
//!
//! No title, path, name or typed key can get in. [`Log::write`] takes an [`Event`], and an event
//! holds numbers, yes or no, and our own enums. With a text of any kind in it, this file doesn't
//! compile. Another part of the engine that has something to log adds an event here.
//!
//! Nobody waits for the disk. The events go through a queue to a thread that writes them. If the
//! queue is full or the file can't be written, lines are lost, and the next one says how many.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::layout::Layout;
use kairo_core::time;
use kairo_rpc::{EngineState, FailedReason, ShortenedReason, Track};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::recorder::Broke;
use crate::service::{By, End};

/// The log's file, and the older one.
const FILES: [&str; 2] = ["engine.log", "engine.log.1"];
/// A file never gets larger than this: `kairo-devrun`'s limit for its own log.
const FULL: u64 = 5 * 1024 * 1024;
/// How many lines can wait for the disk.
const QUEUE: usize = 256;

/// What the log can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// The engine runs.
    Started,
    /// This engine ends at once, because another one runs for this user.
    AnotherRuns,
    /// This engine ends at once, for another reason or for that one.
    NotStarted {
        /// The program's exit code, which says why (`cli::exit`).
        code: u8,
    },
    /// Nothing can be written to the clips' folder, so each save will fail until that changes. The
    /// engine looks once, at its start.
    NoFolder {
        /// Windows' error: 5 if this account may not write there. Missing if it has no number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<i32>,
    },
    /// The engine can't make its pipe, so nobody could ask it for anything, and it ends.
    NoPipe {
        /// Windows' error: 5 or 231 if another program has one with this name. Missing if it has no
        /// number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<i32>,
    },
    /// Windows draws its yellow border around the window that is recorded, since its user hasn't
    /// let apps turn that off (Settings, Privacy & security, Screenshot borders). This comes before
    /// each recording of a window. If the window fills the screen, the border is in its picture, two
    /// pixels at each edge, and `kairo-verify`'s `content.bars` fails for that reason (GitHub's
    /// machine, 2026-12-26).
    Border,
    /// Windows gave the engine this.
    Ready {
        /// What it is.
        what: Need,
    },
    /// Windows didn't, and the engine asks again every few seconds. This comes once, not each time.
    NotReady {
        /// What it is.
        what: Need,
        /// Windows' error: 1409 if another program holds the key.
        error: u32,
    },
    /// The PC is locked or shows another user's session, or that is over.
    Locked {
        /// Whether it is.
        on: bool,
    },
    /// The screens are off or the PC sleeps, or that is over.
    ScreensOff {
        /// Whether they are.
        on: bool,
    },
    /// The recorder does something else now.
    Recorder {
        /// What.
        state: EngineState,
    },
    /// The recording broke off, although its window or monitor is still there.
    Broke {
        /// What did it.
        what: Broke,
        /// How long until it is tried again. Missing if it isn't.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        again_ms: Option<u32>,
    },
    /// The game or the microphone is recorded now, or it isn't any more.
    Sound {
        /// Its track. Missing if there won't be any sound at all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<Track>,
        /// Whether it is recorded.
        there: bool,
    },
    /// The recorder's video has ended, because its window closed, it broke off, or the engine ends.
    /// This is what it did (`video::Counts`).
    VideoEnded {
        /// Its ticks, without those on hold.
        ticks: u64,
        /// Ticks for which a new picture had come.
        fresh: u64,
        /// Ticks with nothing to show.
        empty: u64,
        /// Ticks that show an older picture than their own, since the encoder was behind.
        filled: u64,
        /// Ticks without a packet, since the encoder was too far behind or the PC asleep.
        left_out: u64,
        /// Pictures that went into the encoder and never came out.
        skipped: u64,
        /// The mean time from a tick to its packet in the buffer.
        delay_ms: u32,
        /// The longest.
        longest_delay_ms: u32,
    },
    /// Its sound has ended, and with it all of the recording (`sound::Counts`).
    SoundEnded {
        /// How often the game's sound jumped to another time.
        game_jumps: u64,
        /// How often the microphone's did.
        mic_jumps: u64,
        /// Samples of both that were thrown away because nobody took them in time.
        lost: u64,
        /// Samples left out because the mixer got no turn for a second, or the PC slept.
        skipped: i64,
        /// How often an encoder failed.
        failures: u64,
        /// Packets of the picture and the sound that didn't fit into the buffer.
        refused: u64,
    },
    /// The engine saw its key go down, when it looked for itself ([`crate::key`]).
    KeySeen {
        /// Whether Windows told of this press too. If it didn't, a save begins because of this.
        told: bool,
    },
    /// A save has begun.
    SaveBegan {
        /// Which one, counted from the engine's start.
        job: u64,
        /// The length asked for.
        seconds: u32,
        /// What asked.
        by: By,
        /// How long after the press.
        late_ms: u32,
    },
    /// A save was asked for while the engine was ending.
    SaveRefused {
        /// What asked.
        by: By,
    },
    /// A save gave a clip.
    Saved {
        /// Which one.
        job: u64,
        /// How long it took.
        took_ms: u32,
        /// How long the clip is.
        clip_ms: u32,
        /// Why it is shorter than asked, if it is.
        #[serde(skip_serializing_if = "Option::is_none")]
        shortened: Option<ShortenedReason>,
    },
    /// A save gave no clip.
    Failed {
        /// Which one.
        job: u64,
        /// How long it took.
        took_ms: u32,
        /// Why.
        reason: FailedReason,
    },
    /// Windows wants to end. If something is being saved, it is asked to wait.
    WindowsEnds {
        /// How many saves haven't ended.
        saving: u32,
    },
    /// The engine begins to end.
    Ending {
        /// Why.
        why: End,
        /// How many saves haven't ended.
        saving: u32,
    },
    /// The recorder didn't stop in time, and the engine ends without it.
    TimeUp,
    /// Everything has ended but the process.
    Ended,
}

/// What the engine asks Windows for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Need {
    /// The key.
    Key,
    /// To be told when the PC is locked.
    Lock,
    /// To be told when the screens go off.
    Screens,
}

/// No text gets into the log: a `String` isn't `Copy`, and a `&str` can't be read back as a value
/// of its own.
const _: () = {
    const fn no_text<T: Copy + DeserializeOwned>() {}
    no_text::<Event>();
};

/// One line of the file.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
struct Line {
    ts_utc: String,
    pid: u32,
    #[serde(flatten)]
    event: Event,
    /// How many lines are missing before this one.
    #[serde(default, skip_serializing_if = "is_zero")]
    lost: u64,
}

fn is_zero(lost: &u64) -> bool {
    *lost == 0
}

enum Entry {
    Line(Line),
    /// Answered when everything before it is written.
    Flush(Sender<()>),
}

/// The log. Its clones write to the same file, from any thread.
#[derive(Clone)]
pub struct Log {
    queue: SyncSender<Entry>,
    lost: Arc<AtomicU64>,
}

/// The log's folder: `C:\kairo\logs`, where `pc logs engine` finds it, because everything of
/// Kairo's on the dev PC stays in `C:\kairo` (docs/PLAN.md §3.1). An installed Kairo will have its
/// own under `%LOCALAPPDATA%` (cookbook §7.5 and §7.7).
pub fn folder() -> PathBuf {
    PathBuf::from(Layout::default().logs_dir())
}

impl Log {
    /// Opens the log in `folder`. It never fails: what can't be written is lost.
    pub fn open(folder: &Path) -> Log {
        let folder = folder.to_owned();
        Log::start(move |line| append(&folder, FULL, line))
    }

    fn start(append: impl Fn(&Line) -> io::Result<()> + Send + 'static) -> Log {
        let (queue, entries) = mpsc::sync_channel(QUEUE);
        let lost = Arc::new(AtomicU64::new(0));
        let unwritten = Arc::clone(&lost);
        let write_all = move || {
            for entry in entries {
                match entry {
                    Entry::Line(line) => {
                        if append(&line).is_err() {
                            unwritten.fetch_add(line.lost + 1, Ordering::Relaxed);
                        }
                    }
                    Entry::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        };
        // Without a thread the queue has no other end, and every line is lost.
        let _ = thread::Builder::new()
            .name("log".to_owned())
            .spawn(write_all);
        Log { queue, lost }
    }

    /// Writes a line. It waits for nothing.
    pub fn write(&self, event: Event) {
        let lost = self.lost.swap(0, Ordering::Relaxed);
        let line = Line {
            ts_utc: time::now_utc(),
            pid: std::process::id(),
            event,
            lost,
        };
        if self.queue.try_send(Entry::Line(line)).is_err() {
            self.lost.fetch_add(lost + 1, Ordering::Relaxed);
        }
    }

    /// Waits until everything so far is in the file, but no longer than `limit`: whether it is.
    pub fn flush(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        let left = || until.saturating_duration_since(Instant::now());
        let (done, written) = mpsc::channel();
        loop {
            match self.queue.try_send(Entry::Flush(done.clone())) {
                Ok(()) => return written.recv_timeout(left()).is_ok(),
                Err(TrySendError::Full(_)) if !left().is_zero() => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return false,
            }
        }
    }
}

/// Appends one line. A file it no longer fits in becomes the older one first, and if that can't be
/// done, the line is lost: the limit holds. The file isn't kept open, so that anybody can read,
/// move or delete it.
fn append(folder: &Path, full: u64, line: &Line) -> io::Result<()> {
    let mut text = serde_json::to_string(line)?;
    text.push('\n');
    let [file, older] = FILES.map(|name| folder.join(name));
    fs::create_dir_all(folder)?;
    if fs::metadata(&file).is_ok_and(|meta| meta.len() + text.len() as u64 > full) {
        fs::rename(&file, older)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&file)?;
    // One write, so that a second engine's line never lands inside this one.
    file.write_all(text.as_bytes())
}

/// What the control side's tests need: a folder of their own, and the log read back.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// A folder that goes when the test ends. A line that is still on its way then doesn't bring it
    /// back.
    pub(crate) struct Folder {
        pub(super) path: PathBuf,
        /// Whether it hasn't gone yet. Locked while a line is written.
        there: Arc<Mutex<bool>>,
    }

    impl Folder {
        pub(crate) fn new() -> Folder {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let (pid, next) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(format!("kairo-engine-{pid}-{next}"));
            let _ = fs::remove_dir_all(&path);
            let there = Arc::new(Mutex::new(true));
            Folder { path, there }
        }

        /// A log in it.
        pub(crate) fn log(&self) -> Log {
            let (path, there) = (self.path.clone(), Arc::clone(&self.there));
            Log::start(move |line| {
                let there = there.lock().unwrap();
                if *there {
                    append(&path, FULL, line)
                } else {
                    Err(io::ErrorKind::NotFound.into())
                }
            })
        }

        /// The log's text, the older file first.
        pub(crate) fn text(&self) -> String {
            let read = |name: &&str| fs::read_to_string(self.path.join(name)).unwrap_or_default();
            FILES.iter().rev().map(read).collect()
        }

        /// The events in the log, after a flush.
        pub(crate) fn events(&self, log: &Log) -> Vec<Event> {
            assert!(log.flush(Duration::from_secs(10)));
            self.lines().iter().map(|line| line.event).collect()
        }

        pub(super) fn lines(&self) -> Vec<Line> {
            let line = |line| serde_json::from_str(line).unwrap();
            self.text().lines().map(line).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let mut there = self.there.lock().unwrap_or_else(PoisonError::into_inner);
            *there = false;
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Folder;
    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    fn save(job: u64) -> Event {
        Event::SaveBegan {
            job,
            seconds: 30,
            by: By::Key,
            late_ms: 0,
        }
    }

    /// How many lines these say are missing.
    fn lost(lines: &[Line]) -> u64 {
        lines.iter().map(|line| line.lost).sum()
    }

    #[test]
    fn a_line_has_its_time_in_utc_and_reads_back() {
        let folder = Folder::new();
        let line = Line {
            ts_utc: time::format_utc_millis(1_792_613_703_123),
            pid: 5,
            event: save(7),
            lost: 0,
        };
        append(&folder.path, FULL, &line).unwrap();
        assert_eq!(
            folder.text(),
            "{\"ts_utc\":\"2026-10-21T20:15:03.123Z\",\"pid\":5,\"event\":\"saveBegan\",\
             \"job\":7,\"seconds\":30,\"by\":\"key\",\"lateMs\":0}\n"
        );
        assert_eq!(folder.lines()[0].event, save(7));
    }

    #[test]
    fn two_files_and_neither_ever_over_the_limit() {
        const SMALL: u64 = 1_000;
        let folder = Folder::new();
        let path = folder.path.clone();
        let log = Log::start(move |line| append(&path, SMALL, line));
        (0..100).for_each(|n| log.write(save(n)));
        let events = folder.events(&log);
        let sizes: Vec<u64> = fs::read_dir(&folder.path)
            .unwrap()
            .map(|file| file.unwrap().metadata().unwrap().len())
            .collect();
        assert_eq!(sizes.len(), 2);
        assert!(sizes.iter().all(|size| *size <= SMALL), "{sizes:?}");
        // The two hold the newest lines, without a gap.
        assert!(events.len() > 7, "{}", events.len());
        let first = 100 - events.len() as u64;
        assert_eq!(events, (first..100).map(save).collect::<Vec<_>>());
    }

    #[test]
    fn what_cant_be_written_is_lost_and_counted() {
        let folder = Folder::new();
        // A file stands where the folder should be.
        fs::write(&folder.path, "in the way").unwrap();
        let log = Log::open(&folder.path);
        (0..3).for_each(|n| log.write(save(n)));
        assert!(log.flush(LIMIT));
        fs::remove_file(&folder.path).unwrap();
        log.write(save(3));
        assert_eq!(folder.events(&log), [save(3)]);
        assert_eq!(folder.lines()[0].lost, 3);
    }

    #[test]
    fn a_disk_that_hangs_holds_nobody_up() {
        let folder = Folder::new();
        let (disk, hangs) = mpsc::channel::<()>();
        let path = folder.path.clone();
        let log = Log::start(move |line| {
            // It goes on once `disk` is dropped.
            let _ = hangs.recv();
            append(&path, FULL, line)
        });
        let began = Instant::now();
        (0..1_000).for_each(|n| log.write(save(n)));
        assert!(!log.flush(Duration::from_millis(20)));
        assert!(began.elapsed() < Duration::from_secs(5));
        drop(disk);
        assert!(log.flush(LIMIT));
        log.write(save(1_000));
        assert!(log.flush(LIMIT));
        // What fitted in the queue is there, and one more if the thread had taken that off it.
        let lines = folder.lines();
        assert!((QUEUE + 1..=QUEUE + 2).contains(&lines.len()));
        assert_eq!(lines.last().unwrap().event, save(1_000));
        assert_eq!(lines.len() as u64 + lost(&lines), 1_001);
    }

    #[test]
    fn eight_threads_at_once_leave_whole_lines() {
        let folder = Folder::new();
        let log = Log::open(&folder.path);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..100).for_each(|n| log.write(save(n))));
            }
        });
        assert!(log.flush(LIMIT));
        let lines = folder.lines();
        let last = log.lost.load(Ordering::Relaxed);
        assert_eq!(lines.len() as u64 + lost(&lines) + last, 800);
    }
}
