// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder: its threads, joined, as one [`crate::pipeline::Pipeline`]
//! (docs/milestones/M3.md, PR 12). It has two layers, and both are such a pipeline:
//!
//! - `Recorder` (Windows) records one window or monitor. Tests bring their own pictures and sound.
//! - [`Follower`] is what `kairo-engine.exe` runs. It finds what to record, has a `Recorder` for
//!   it, and keeps the last one's buffer for a minute after its window has closed.
//!
//! `rules` says what follows from what, without Windows and with the time as an argument.
//! `program` has the program's start, and what the `Follower` needs of Windows.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::pipeline::News;

mod follow;
mod one;
mod program;
mod rules;

pub use follow::Follower;
#[cfg(windows)]
pub use one::Recorder;
#[cfg(windows)]
pub use program::run;
pub use rules::Broke;

/// The news' way to whoever listens. It never waits.
type Tell = Arc<dyn Fn(News) + Send + Sync>;

/// Tells that everything has stopped, once this is dropped: also if the thread that has it panics.
struct LastWord(Tell);

impl Drop for LastWord {
    fn drop(&mut self) {
        (self.0)(News::Stopped);
    }
}

/// Ends `last` on this thread, which may wait. The other threads can't get at it any more, and
/// those that still have it are in a call that doesn't wait. If one takes longer than a second all
/// the same, it ends there.
fn end<T: ?Sized>(last: Arc<T>) {
    for _ in 0..1_000 {
        if Arc::strong_count(&last) == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    drop(last);
}

/// Looks whether files can be made in `folder`, which is made itself if it isn't there. Only a file
/// that was made shows that. It is deleted again.
#[cfg_attr(not(windows), allow(dead_code))]
fn takes_files(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    // Always the same name: if it can't be deleted now, the next start does it.
    let file = folder.join(".kairo.tmp");
    File::create(&file)?;
    let _ = fs::remove_file(file);
    Ok(())
}

/// Writes a line for whoever has started the program and listens. The words name no path, no
/// window and no program. If nobody listens any more, nothing happens, where `eprintln!` would
/// panic.
fn say(words: &str) {
    let _ = writeln!(io::stderr(), "kairo-engine: {words}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_takes_files_or_says_why_not() {
        let name = format!("kairo-takes-files-{}", std::process::id());
        let ours = std::env::temp_dir().join(name);
        let clips = ours.join("new").join("clips");
        assert!(takes_files(&clips).is_ok());
        assert_eq!(fs::read_dir(&clips).unwrap().count(), 0, "nothing stays");
        // A file is in its way.
        File::create(clips.join("file")).unwrap();
        assert!(takes_files(&clips.join("file")).is_err());
        assert!(takes_files(&clips.join("file").join("clips")).is_err());
        fs::remove_dir_all(ours).unwrap();
    }
}
