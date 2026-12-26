// SPDX-License-Identifier: GPL-3.0-or-later
//! A clip's file: its names, what can go wrong with it, and what a crash left behind.

use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::iter;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use kairo_core::time::unix_millis_now;
use kairo_rpc::FailedReason;

/// The first pauses between two tries to open or name a file.
const SHORT: Duration = Duration::from_millis(50);
/// The most clips of one second.
const SAME_SECOND: u32 = 99;
/// The most characters of the name's part that isn't the time.
const NAME: usize = 64;

/// Why a save gave no clip, without a path.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub(super) reason: FailedReason,
    pub(super) message: String,
}

impl Failure {
    pub(super) fn internal(message: &str) -> Failure {
        Failure {
            reason: FailedReason::Internal,
            message: message.to_owned(),
        }
    }

    pub(super) fn cannot_write(message: &str) -> Failure {
        Failure {
            reason: FailedReason::CannotWrite,
            message: message.to_owned(),
        }
    }

    /// What Windows said when `what` went wrong.
    pub(super) fn io(what: &str, e: &io::Error) -> Failure {
        match e.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Failure {
                reason: FailedReason::DiskFull,
                message: format!("the disk is full ({})", number(e)),
            },
            _ => Failure::cannot_write(&format!("{what} ({})", number(e))),
        }
    }

    /// The clip's file is [held](Unfinished::Held), and stays.
    pub(super) fn held(why: &str) -> Failure {
        Failure::cannot_write(&format!(
            "the clip is written, but Windows doesn't let Kairo finish it yet ({why}); that is tried \
             again when Kairo starts"
        ))
    }

    /// Its file didn't pass the check twice. The second one is `kept`, unless Windows didn't let it
    /// have its name.
    pub(super) fn bad_twice(why: &str, kept: bool) -> Failure {
        let kept = if kept {
            "it is kept, with \"(damaged)\" in its name"
        } else {
            "it couldn't be kept"
        };
        Failure {
            reason: FailedReason::BadFile,
            message: format!("the clip's file was bad twice ({why}); {kept}"),
        }
    }

    /// What FFmpeg's MP4 writer said. It has the words for a full disk from `libavutil/error.c`.
    pub(super) fn ffmpeg(e: &str) -> Failure {
        if e.contains("No space left on device") {
            Failure {
                reason: FailedReason::DiskFull,
                message: "the disk is full".to_owned(),
            }
        } else {
            Failure::cannot_write(e)
        }
    }
}

/// Why a written file hasn't got its name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unfinished {
    /// It was read, and it isn't the clip that it should be.
    Bad(String),
    /// It couldn't be opened, read or renamed, so nobody knows. It may well be a whole clip.
    Held(String),
}

impl From<io::Error> for Unfinished {
    fn from(e: io::Error) -> Unfinished {
        Unfinished::Held(number(&e))
    }
}

/// Windows' number for `e`. Its text would be in the PC's language.
fn number(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(number) => format!("os error {number}"),
        None => e.kind().to_string(),
    }
}

/// Tries `work` until it succeeds or `patience` is over, and at least once. A virus scanner or a
/// sync program can have a new file open for a while.
pub(super) fn patiently<T>(
    patience: Duration,
    mut work: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut pauses = pauses(patience);
    loop {
        match (work(), pauses.next()) {
            (Err(_), Some(pause)) => thread::sleep(pause),
            (done, _) => return done,
        }
    }
}

/// The pauses between the tries, short ones at first and then longer ones: `patience` in all. They
/// are counted and not measured, so a PC that sleeps in one of them has as many tries as any other.
fn pauses(patience: Duration) -> impl Iterator<Item = Duration> {
    let mut waited = Duration::ZERO;
    iter::from_fn(move || {
        let pause = SHORT.max(waited / 4).min(patience.saturating_sub(waited));
        waited += pause;
        (!pause.is_zero()).then_some(pause)
    })
}

/// A file that is being written: `.kairo-<process>-<number>-<the clip's name>.mp4.tmp`. If it isn't
/// [written](Temp::written) to its end, because of an error or a panic, it is deleted.
pub(super) struct Temp {
    path: PathBuf,
    written: bool,
}

impl Temp {
    /// For the clip that will be called `name`.
    pub(super) fn new(folder: &Path, name: &str) -> Temp {
        // One count for the whole process, since two recorders can share a folder.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (id, number) = (process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        Temp {
            path: folder.join(format!(".kairo-{id}-{number}-{name}.mp4.tmp")),
            written: false,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// All of the clip is in it. It isn't this struct's to delete any more.
    pub(super) fn written(mut self) -> PathBuf {
        self.written = true;
        self.path.clone()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.written {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A [`Temp`] file of an engine before this one: it ended too early, or the file was held.
pub(super) struct Leftover {
    pub(super) path: PathBuf,
    /// The name that its clip should have.
    pub(super) name: String,
}

/// All of them in `folder`.
pub(super) fn leftovers(folder: &Path) -> Vec<Leftover> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    let files = files.filter(|file| file.file_type().is_ok_and(|kind| kind.is_file()));
    let leftover = |file: fs::DirEntry| {
        let name = clip_of(file.file_name().to_str()?)?.to_owned();
        let path = file.path();
        Some(Leftover { path, name })
    };
    files.filter_map(leftover).collect()
}

/// The clip's name in the name of another process's [`Temp`]. There is one engine at a time, so that
/// process has ended.
fn clip_of(file: &str) -> Option<&str> {
    let rest = file.strip_prefix(".kairo-")?.strip_suffix(".mp4.tmp")?;
    let (id, rest) = rest.split_once('-')?;
    let (number, name) = rest.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let ours = digits(id) && digits(number) && !name.is_empty();
    (ours && id != process::id().to_string()).then_some(name)
}

/// Gives the whole clip in `file` its name, and returns that: `name.mp4`, or the first of
/// `name (2).mp4` and so on that is free. An empty file takes the name first, so that nobody else
/// can, and `rename` replaces that.
pub(super) fn give_name(
    folder: &Path,
    file: &Path,
    name: &str,
    patience: Duration,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<String> {
    for n in 1..=SAME_SECOND {
        let named = match n {
            1 => format!("{name}.mp4"),
            _ => format!("{name} ({n}).mp4"),
        };
        let to = folder.join(&named);
        match File::create_new(&to) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        return match patiently(patience, || rename(file, &to)) {
            Ok(()) => Ok(named),
            Err(e) => {
                let _ = fs::remove_file(&to);
                Err(e)
            }
        };
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// The name of a clip that was asked for at `stamp`: `2026-12-26_19-31-07_Example Game`.
pub(super) fn clip_name(stamp: &str, name: &str) -> String {
    match clean_name(name) {
        name if name.is_empty() => stamp.to_owned(),
        name => format!("{stamp}_{name}"),
    }
}

/// `name` without what Windows refuses in a file's name.
fn clean_name(name: &str) -> String {
    let allowed = |c: char| !c.is_control() && !r#"<>:"/\|?*"#.contains(c);
    let spaced: String = name
        .chars()
        .map(|c| if allowed(c) { c } else { ' ' })
        .collect();
    let words = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = words.chars().take(NAME).collect();
    // Windows drops dots and spaces at the end of a name.
    short.trim_end_matches(['.', ' ']).to_owned()
}

/// A new clip's id in the library: a ULID, 48 bits of time and 80 of chance.
pub(super) fn new_id() -> String {
    // The standard library's source of chance: each state has keys of its own.
    let chance = || u128::from(RandomState::new().hash_one(process::id()));
    ulid(unix_millis_now(), chance() << 64 | chance())
}

/// ULID's text: 26 of Crockford's 32 characters, the highest bits first (github.com/ulid/spec).
fn ulid(unix_ms: u64, chance: u128) -> String {
    let id = u128::from(unix_ms) << 80 | chance & ((1 << 80) - 1);
    let digits = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    (0..26)
        .rev()
        .filter_map(|n| digits.get((id >> (5 * n)) as usize & 31))
        .map(|&digit| char::from(digit))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clips_name_has_the_time_and_what_windows_takes() {
        let named = |name| clip_name("2026-12-26_19-31-07", name);
        assert_eq!(named("Example Game"), "2026-12-26_19-31-07_Example Game");
        assert_eq!(named(" ... "), "2026-12-26_19-31-07");
        assert_eq!(named(""), "2026-12-26_19-31-07");
        for (name, clean) in [
            (r"C:\Users\x/y", "C Users x y"),
            (r#"a<b>c:d"e|f?g*h"#, "a b c d e f g h"),
            ("tab\there\nand\0there", "tab here and there"),
            ("Vol. 2...", "Vol. 2"),
            ("..\\..", ""),
            ("Pokémon 日本", "Pokémon 日本"),
        ] {
            assert_eq!(clean_name(name), clean, "{name:?}");
        }
        let long = clean_name(&"日本 ".repeat(100));
        assert!(long.chars().count() <= NAME && !long.ends_with(' '));
        // Windows allows 255 UTF-16 units for a file's name, and some characters take two.
        let longest = Temp::new(Path::new(""), &named(&"🎮".repeat(100)));
        let units = longest.path().to_str().unwrap().encode_utf16().count();
        assert!(units < 220, "{units}");
    }

    #[test]
    fn only_another_engines_files_are_leftovers() {
        let (ours, other) = (process::id(), process::id() + 1);
        let clip = "2026-12-26_19-31-07_A-b (2)";
        let left = format!(".kairo-{other}-7-{clip}.mp4.tmp");
        assert_eq!(clip_of(&left), Some(clip));
        let temp = Temp::new(Path::new(""), clip);
        let name = temp.path().to_str().unwrap();
        assert_eq!(clip_of(name), None);
        let name = name.replacen(&ours.to_string(), &other.to_string(), 1);
        assert_eq!(clip_of(&name), Some(clip));
        for name in [
            &format!(".kairo-{ours}-7-{clip}.mp4.tmp"),
            ".kairo-12-7-x.mp4",
            ".kairo-12-7-x.tmp",
            ".kairo-12-7-.mp4.tmp",
            ".kairo-12-7.mp4.tmp",
            ".kairo-12.mp4.tmp",
            ".kairo--7-x.mp4.tmp",
            ".kairo-12--x.mp4.tmp",
            ".kairo-12a-7-x.mp4.tmp",
            "kairo-12-7-x.mp4.tmp",
            "x.kairo-12-7-x.mp4.tmp",
            "2026-12-26_19-31-07_Example Game.mp4",
            ".mp4.tmp",
        ] {
            assert_eq!(clip_of(name), None, "{name}");
        }
    }

    #[test]
    fn the_names_of_one_second_come_to_an_end() {
        let folder = std::env::temp_dir().join(format!("kairo-names-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        let temp = folder.join("temp");
        fs::write(&temp, "").unwrap();
        let give = || give_name(&folder, &temp, "now", Duration::ZERO, |_, _| Ok(()));
        let names: Vec<String> = (0..99).map(|_| give().unwrap()).collect();
        let last = give().map_err(|e| e.kind());
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(names[0], "now.mp4");
        assert_eq!(names[98], "now (99).mp4");
        assert_eq!(last, Err(ErrorKind::AlreadyExists));
    }

    #[test]
    fn a_full_disk_has_its_own_reason_and_no_message_has_a_path() {
        let enospc = if cfg!(windows) { 112 } else { 28 };
        let full = Failure::io("x", &io::Error::from_raw_os_error(enospc));
        assert_eq!(full.reason, FailedReason::DiskFull);
        assert_eq!(
            full.message,
            format!("the disk is full (os error {enospc})")
        );
        let quota = Failure::io("x", &io::Error::from(ErrorKind::QuotaExceeded));
        assert_eq!(quota.reason, FailedReason::DiskFull);
        let ffmpeg = Failure::ffmpeg("couldn't write the clip: No space left on device");
        assert_eq!(ffmpeg.reason, FailedReason::DiskFull);
        let other = Failure::ffmpeg("couldn't write the clip: Permission denied");
        assert_eq!(other.reason, FailedReason::CannotWrite);
        let gone = fs::read_dir("no/such/folder").map(|_| ()).unwrap_err();
        let gone = Failure::io("the folder for the clips can't be used", &gone);
        assert_eq!(gone.reason, FailedReason::CannotWrite);
        let number = if cfg!(windows) { 3 } else { 2 };
        assert_eq!(
            gone.message,
            format!("the folder for the clips can't be used (os error {number})")
        );
        let Unfinished::Held(why) = io::Error::from_raw_os_error(32).into() else {
            panic!("an error of Windows' says nothing about the clip");
        };
        let held = Failure::held(&why);
        assert_eq!(held.reason, FailedReason::CannotWrite);
        assert_eq!(
            held.message,
            "the clip is written, but Windows doesn't let Kairo finish it yet (os error 32); that \
             is tried again when Kairo starts"
        );
    }

    #[test]
    fn patience_has_an_end_and_starts_with_a_try() {
        let tries = |patience, fails: u32| {
            let mut count = 0;
            let end = patiently(patience, || {
                count += 1;
                let error = io::Error::from_raw_os_error(32);
                if count > fails { Ok(()) } else { Err(error) }
            });
            (end.is_ok(), count)
        };
        assert_eq!(tries(Duration::ZERO, 0), (true, 1));
        assert_eq!(tries(Duration::ZERO, 1), (false, 1));
        assert_eq!(tries(Duration::from_secs(20), 3), (true, 4));
        assert_eq!(tries(Duration::from_millis(125), u32::MAX), (false, 4));

        let pauses: Vec<Duration> = pauses(Duration::from_secs(10)).collect();
        assert_eq!(pauses.iter().sum::<Duration>(), Duration::from_secs(10));
        assert_eq!(pauses[..5], [SHORT; 5]);
        assert!(pauses.len() > 20, "{}", pauses.len());
        assert!(pauses.iter().max() < Some(&Duration::from_secs(3)));
    }

    #[test]
    fn ids_are_ulids() {
        // The time of the specification's own example.
        assert_eq!(ulid(1_469_918_176_385, 0), "01ARYZ6S410000000000000000");
        assert_eq!(ulid(0, u128::MAX), "0000000000ZZZZZZZZZZZZZZZZ");
        assert_eq!(ulid((1 << 48) - 1, 1), "7ZZZZZZZZZ0000000000000001");
        let (one, two) = (new_id(), new_id());
        assert_eq!((one.len(), two.len()), (26, 26));
        assert_ne!(one, two);
    }
}
