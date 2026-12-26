// SPDX-License-Identifier: GPL-3.0-or-later
//! Every way a save can end, with numbers for packets and files of a few bytes, so that these tests
//! run on the Mac too. `real_tests` has real ones.

use std::collections::VecDeque;
use std::panic::resume_unwind;
use std::sync::atomic::{AtomicI64, AtomicUsize};

use kairo_rpc::{Shortened, ShortenedReason};

use super::*;
use crate::store::tests::{HNS, PLENTY, Recording};

const STAMP: &str = "2026-12-26_19-31-07";
const FIRST: &str = "2026-12-26_19-31-07_Example Game.mp4";
/// Nothing in these tests takes that long.
const LONG: Duration = Duration::from_secs(20);
/// These tests have less patience than the real thing.
const SOON: Duration = Duration::from_millis(300);

/// A folder for one test, gone when the test is over.
pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new(test: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("kairo-save-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }

    /// What is in it, by name.
    pub(super) fn files(&self) -> Vec<String> {
        let names = fs::read_dir(&self.0).unwrap();
        let mut names: Vec<String> = names
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a step does.
enum Act {
    Fine,
    Fails(&'static str),
    Panics,
    /// It goes on once the sender is gone.
    Waits(Receiver<()>),
}

impl Act {
    fn run(self) -> Result<(), String> {
        match self {
            Act::Fine => Ok(()),
            Act::Fails(why) => Err(why.to_owned()),
            // Without the lines that a `panic!` writes to the test's output.
            Act::Panics => resume_unwind(Box::new("on purpose")),
            Act::Waits(until) => {
                let _ = until.recv();
                Ok(())
            }
        }
    }
}

/// What the steps do, one act for each call. Then they are fine.
#[derive(Default)]
struct Script {
    write: Mutex<VecDeque<Act>>,
    check: Mutex<VecDeque<Act>>,
    rename: Mutex<VecDeque<Act>>,
    calls: Mutex<Vec<&'static str>>,
    /// How often the saver has looked at its clock.
    looks: AtomicUsize,
    clock_panics: AtomicBool,
    /// How many of this process's files should have their temporary names at the end.
    held: AtomicUsize,
}

impl Script {
    fn next(&self, name: &'static str, of: &Mutex<VecDeque<Act>>) -> Act {
        lock(&self.calls).push(name);
        let act = lock(of).pop_front().unwrap_or(Act::Fine);
        // Nobody knows then whether the file is whole.
        if name != "write" && matches!(act, Act::Panics) {
            self.held.fetch_add(1, Ordering::SeqCst);
        }
        act
    }

    /// A save's end and its id. No message may say where the files are.
    fn end(&self, news: News) -> (String, Result<ClipSaved, ClipFailed>) {
        match news {
            News::Saved(clip) => (clip.job_id.clone(), Ok(clip)),
            News::Failed(e) => {
                let paths = ["kairo-", "/", "\\"];
                let clean = !paths.iter().any(|path| e.message.contains(path));
                assert!(clean, "{}", e.message);
                if e.message.ends_with("that is tried again when Kairo starts") {
                    self.held.fetch_add(1, Ordering::SeqCst);
                }
                (e.job_id.clone(), Err(e))
            }
            other => panic!("{other:?}"),
        }
    }
}

impl Steps<i64, &'static str> for Arc<Script> {
    /// The file says which pictures it has.
    fn write(&self, file: &Path, clip: &Clip<i64, &'static str>) -> Result<(), String> {
        fs::write(file, "half").unwrap();
        self.next("write", &self.write).run()?;
        let pictures = &clip.packets.video;
        let (first, last) = (pictures.first().unwrap(), pictures.last().unwrap());
        let says = format!("{} {} {}", clip.params, first.payload, last.payload);
        fs::write(file, says).map_err(|e| e.to_string())
    }

    fn check(&self, file: &mut File, pictures: Option<usize>) -> Result<(), Unfinished> {
        let act = self.next("check", &self.check);
        act.run().map_err(Unfinished::Bad)?;
        let says = io::read_to_string(file).unwrap();
        match says.split(' ').collect::<Vec<_>>()[..] {
            ["epoch", _, first, last, ..] => {
                let picture = |tick: &str| tick.parse::<usize>().unwrap();
                let has = picture(last) - picture(first) + 1;
                assert!(pictures.is_none_or(|pictures| pictures == has), "{says}");
                Ok(())
            }
            ["unreadable"] => Err(Unfinished::Held(says)),
            ["panic"] => resume_unwind(Box::new("on purpose")),
            _ => Err(Unfinished::Bad(says)),
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let act = self.next("rename", &self.rename);
        let stuck = fs::read_to_string(from).unwrap().ends_with("stuck");
        if act.run().is_err() || stuck {
            return Err(io::Error::from_raw_os_error(5));
        }
        fs::rename(from, to)
    }
}

/// A saver, and all that a test needs around it.
struct Rig {
    recording: Recording,
    /// What the saver's clock says.
    clock: Arc<AtomicI64>,
    script: Arc<Script>,
    saver: Saver,
    news: Receiver<News>,
    pressed: Vec<String>,
    ended: Vec<String>,
    folder: Folder,
}

impl Rig {
    /// 40 seconds have been recorded, and the buffer keeps 30.
    fn new(test: &str) -> Rig {
        let mut rig = Rig::with(test, Folder::new(test), HANGS);
        rig.record(2_400);
        rig
    }

    /// Nothing has been recorded.
    fn with(test: &str, folder: Folder, hangs: Duration) -> Rig {
        Rig::playing(Script::default(), test, folder, hangs)
    }

    /// The saver checks the first file that was left behind in `folder` until the sender is dropped.
    fn busy(test: &str, folder: Folder, hangs: Duration) -> (Rig, Sender<()>) {
        let script = Script::default();
        let go = Rig::block(&script.check);
        let rig = Rig::playing(script, test, folder, hangs);
        rig.until("the check", |rig| !lock(&rig.script.calls).is_empty());
        (rig, go)
    }

    fn playing(script: Script, test: &str, folder: Folder, hangs: Duration) -> Rig {
        let recording = Recording::new(30, PLENTY);
        let (clock, script) = (Arc::new(AtomicI64::new(0)), Arc::new(script));
        let (tell, news) = mpsc::channel();
        let (now, says) = (Arc::clone(&clock), Arc::clone(&script));
        let setup = Setup {
            folder: folder.0.clone(),
            name: "Example: Game?".to_owned(),
            steps: Arc::clone(&script),
            clock: move || {
                says.looks.fetch_add(1, Ordering::SeqCst);
                if says.clock_panics.swap(false, Ordering::SeqCst) {
                    resume_unwind(Box::new("on purpose"));
                }
                now.load(Ordering::SeqCst)
            },
            stamp: || STAMP.to_owned(),
            hangs,
            patience: SOON,
        };
        let saver = Saver::with(Arc::clone(&recording.buffer), setup, move |news| {
            let _ = tell.send(news);
        });
        Rig {
            recording,
            clock,
            script,
            saver: saver.unwrap_or_else(|e| panic!("{test}: {e}")),
            news,
            pressed: Vec::new(),
            ended: Vec::new(),
            folder,
        }
    }

    /// Records `ticks` more, and the clock goes with it.
    fn record(&mut self, ticks: i64) {
        self.recording.record(ticks);
        self.clock.store(self.recording.now(), Ordering::SeqCst);
    }

    /// Lets time go by in which nothing is recorded, and a clip waits.
    fn pass(&self, hns: i64) {
        let half = HNS / 2;
        for _ in 0..hns / half {
            self.clock.fetch_add(half, Ordering::SeqCst);
            self.look();
        }
    }

    /// Waits until the saver has seen what the clock says now.
    fn look(&self) {
        let looks = || self.script.looks.load(Ordering::SeqCst);
        let before = looks();
        self.until("a look at the clock", |_| looks() > before + 1);
    }

    /// Presses the key now, for the last `seconds`.
    fn press(&mut self, seconds: u32) {
        self.press_at(seconds, self.clock.load(Ordering::SeqCst));
    }

    fn press_at(&mut self, seconds: u32, at: i64) {
        let id = format!("job-{}", self.pressed.len() + 1);
        self.pressed.push(id.clone());
        self.saver.save(id, seconds, at);
    }

    /// Lets a step wait until what this returns is dropped.
    fn block(of: &Mutex<VecDeque<Act>>) -> Sender<()> {
        let (go, until) = mpsc::channel();
        lock(of).push_back(Act::Waits(until));
        go
    }

    fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        let since = Instant::now();
        while !done(self) {
            assert!(since.elapsed() < LONG, "{what} never came");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The next end of a save.
    fn next(&mut self) -> Result<ClipSaved, ClipFailed> {
        let news = self.news.recv_timeout(LONG).unwrap();
        let (id, end) = self.script.end(news);
        self.ended.push(id);
        end
    }

    fn saved(&mut self) -> ClipSaved {
        self.next().unwrap()
    }

    fn failed(&mut self) -> (FailedReason, String) {
        let e = self.next().unwrap_err();
        (e.reason, e.message)
    }

    /// No news for a while.
    fn quiet(&self) {
        let news = self.news.recv_timeout(Duration::from_millis(100));
        assert!(news.is_err(), "{news:?}");
    }

    fn calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *lock(&self.script.calls))
    }

    /// Stops the saver. Each save must have ended once, and no unfinished file may be left. Returns
    /// the ends that nobody had asked for yet, and the folder.
    fn stop(self) -> (Vec<Result<ClipSaved, ClipFailed>>, Folder) {
        let (shared, script) = (Arc::clone(&self.saver.shared), Arc::clone(&self.script));
        let Rig {
            saver,
            news,
            mut pressed,
            mut ended,
            folder,
            ..
        } = self;
        saver.stop();
        let mut rest = Vec::new();
        for news in news.try_iter() {
            let (id, end) = script.end(news);
            ended.push(id);
            rest.push(end);
        }
        pressed.sort();
        ended.sort();
        assert_eq!(ended, pressed);
        assert_eq!(shared.in_flight(), 0);
        let ours = format!(".kairo-{}-", std::process::id());
        let left = folder
            .files()
            .iter()
            .filter(|f| f.starts_with(&ours))
            .count();
        assert_eq!(left, script.held.load(Ordering::SeqCst));
        (rest, folder)
    }
}

/// The hotkey's thread and the pipe's both ask for clips.
#[test]
fn threads_can_share_a_saver_and_its_buffer() {
    fn shared<T: Send + Sync>() {}
    shared::<Saver>();
    shared::<Buffer<i64, &'static str>>();
    #[cfg(windows)]
    shared::<crate::store::Replay>();
}

#[test]
fn a_save_gives_a_checked_file() {
    let mut rig = Rig::new("good");
    rig.press(20);
    let clip = rig.saved();
    assert_eq!(clip.job_id, "job-1");
    assert_eq!(clip.file_name, FIRST);
    assert_eq!(clip.clip_id.len(), 26);
    // From the keyframe before.
    assert_eq!(clip.duration_ms, 21_000);
    assert_eq!((clip.shortened, &clip.missing_sound[..]), (None, &[][..]));
    assert_eq!(rig.calls(), ["write", "check", "rename"]);
    rig.until("the end", |rig| rig.saver.in_flight() == 0);
    let (_, folder) = rig.stop();
    assert_eq!(folder.files(), [FIRST]);
    let says = fs::read_to_string(folder.0.join(FIRST)).unwrap();
    assert_eq!(says, "epoch 0 1140 2399");
}

/// The answer comes at once, also while the disk is busy with another clip.
#[test]
fn nothing_recorded_yet_is_told_before_anything_is_written() {
    let nothing = (
        FailedReason::NoFootage,
        "nothing had been recorded yet".to_owned(),
    );
    let mut rig = Rig::with("nothing", Folder::new("nothing"), HANGS);
    rig.press(30);
    assert_eq!(rig.failed(), nothing);
    rig.recording.pause(600);
    rig.record(60);
    let go = Rig::block(&rig.script.write);
    rig.press(30);
    rig.press_at(30, 5 * HNS);
    assert_eq!(rig.failed(), nothing);
    assert_eq!(rig.saver.in_flight(), 1);
    drop(go);
    let asked_ms = 30_000;
    let reason = ShortenedReason::JustStarted;
    assert_eq!(rig.saved().shortened, Some(Shortened { asked_ms, reason }));
    rig.stop();
}

#[test]
fn a_clip_waits_for_its_last_packets() {
    let mut rig = Rig::new("wait");
    // The key is pressed three pictures ahead of the encoder.
    let pressed = rig.recording.now() + 3 * HNS / 60;
    rig.clock.store(pressed, Ordering::SeqCst);
    rig.press(10);
    rig.quiet();
    rig.record(2);
    rig.clock.store(pressed, Ordering::SeqCst);
    rig.quiet();
    rig.record(1);
    // It ends with the press, whatever comes after it.
    rig.record(120);
    assert_eq!(rig.saved().duration_ms, 10_050);
    let says = fs::read_to_string(rig.folder.0.join(FIRST)).unwrap();
    assert_eq!(says, "epoch 0 1800 2402");
    // A press can't be later than now: nobody would wait for that.
    rig.press_at(10, rig.recording.now() + 3_600 * HNS);
    assert!(rig.saved().shortened.is_none());
    rig.stop();
}

#[test]
fn a_pause_brings_no_packets_so_the_clock_ends_the_wait() {
    let mut rig = Rig::new("pause");
    let last = rig.recording.now();
    rig.clock.store(last + HNS, Ordering::SeqCst);
    rig.press(20);
    rig.look();
    // Three seconds after the last picture, and then a little more.
    rig.pass(2 * HNS);
    rig.quiet();
    rig.clock.fetch_add(HNS / 2, Ordering::SeqCst);
    // It lacks the second between the last picture and the press, and has more at its start.
    let clip = rig.saved();
    assert_eq!((clip.duration_ms, clip.shortened), (20_000, None));
    rig.stop();
}

/// The PC falls asleep right after the press and wakes up five hours later. The encoder still gives
/// what it has.
#[test]
fn a_clip_waits_for_its_last_packets_over_a_sleep_too() {
    let mut rig = Rig::new("sleep");
    let pressed = rig.recording.now() + 3 * HNS / 60;
    rig.clock.store(pressed, Ordering::SeqCst);
    rig.press(10);
    rig.look();
    rig.clock.fetch_add(5 * 3_600 * HNS, Ordering::SeqCst);
    rig.quiet();
    rig.record(3);
    assert_eq!(rig.saved().duration_ms, 10_050);
    let says = fs::read_to_string(rig.folder.0.join(FIRST)).unwrap();
    assert_eq!(says, "epoch 0 1800 2402");
    // If nothing comes any more, the wait ends after three seconds awake. The sleep counts as one.
    let last = rig.recording.now();
    rig.clock.store(last + HNS / 5, Ordering::SeqCst);
    rig.press(10);
    rig.look();
    rig.clock.fetch_add(5 * 3_600 * HNS, Ordering::SeqCst);
    rig.look();
    rig.pass(3 * HNS / 2);
    rig.quiet();
    rig.clock.fetch_add(HNS / 2, Ordering::SeqCst);
    assert_eq!(rig.saved().shortened, None);
    rig.stop();
}

#[test]
fn the_second_of_two_saves_still_has_its_footage() {
    let mut rig = Rig::new("two");
    let go = Rig::block(&rig.script.write);
    rig.press(30);
    rig.press(20);
    rig.until("both plans", |rig| rig.recording.planned() == 2);
    assert_eq!(rig.saver.in_flight(), 2);
    // Ten minutes later the buffer has forgotten both.
    rig.record(36_000);
    rig.quiet();
    drop(go);
    let (one, two) = (rig.saved(), rig.saved());
    assert_eq!((one.job_id.as_str(), one.duration_ms), ("job-1", 31_000));
    assert_eq!((two.job_id.as_str(), two.duration_ms), ("job-2", 21_000));
    let (_, folder) = rig.stop();
    let says = |clip: &ClipSaved| fs::read_to_string(folder.0.join(&clip.file_name)).unwrap();
    assert_eq!(says(&one), "epoch 0 540 2399");
    assert_eq!(says(&two), "epoch 0 1140 2399");
}

#[test]
fn a_folder_that_is_gone_is_made_again() {
    let folder = Folder::new("gone");
    let clips = Folder(folder.0.join("Videos").join("Kairo"));
    let mut rig = Rig::with("gone", clips, HANGS);
    rig.record(60);
    rig.press(1);
    rig.saved();
    fs::remove_dir_all(folder.0.join("Videos")).unwrap();
    rig.press(1);
    assert_eq!(rig.saved().file_name, FIRST);
    // Something else is in its place.
    fs::remove_dir_all(folder.0.join("Videos")).unwrap();
    fs::write(folder.0.join("Videos"), "a file").unwrap();
    rig.press(1);
    let (reason, message) = rig.failed();
    assert_eq!(reason, FailedReason::CannotWrite);
    let begins = "the folder for the clips can't be used (os error ";
    assert!(message.starts_with(begins), "{message}");
    fs::remove_file(folder.0.join("Videos")).unwrap();
    rig.press(1);
    rig.saved();
    rig.stop();
}

#[test]
fn a_bad_file_is_written_once_more_and_no_more() {
    let mut rig = Rig::new("bad");
    let bad = || Act::Fails("video.params: sample 7: empty NAL unit");
    lock(&rig.script.check).push_back(bad());
    rig.press(20);
    assert_eq!(rig.saved().file_name, FIRST);
    let twice = ["write", "check", "write", "check", "rename"];
    assert_eq!(rig.calls(), twice);
    fs::remove_file(rig.folder.0.join(FIRST)).unwrap();

    lock(&rig.script.check).extend([bad(), bad()]);
    rig.press(20);
    let (reason, message) = rig.failed();
    assert_eq!(reason, FailedReason::BadFile);
    let due = "the clip's file was bad twice (video.params: sample 7: empty NAL unit); it is kept, \
               with \"(damaged)\" in its name";
    assert_eq!(message, due);
    assert_eq!(rig.calls(), twice);
    // The next engine lets it be.
    let damaged = [format!("{STAMP}_Example Game (damaged).mp4")];
    let (_, folder) = rig.stop();
    assert_eq!(folder.files(), damaged);
    let mut rig = Rig::with("bad", folder, HANGS);
    rig.record(60);
    rig.press(1);
    rig.saved();
    assert_eq!(rig.calls(), ["write", "check", "rename"]);
    fs::remove_file(rig.folder.0.join(FIRST)).unwrap();
    assert_eq!(rig.folder.files(), damaged);
    rig.stop();
}

#[test]
fn a_bad_file_that_cannot_get_its_name_is_not_promised() {
    let mut rig = Rig::new("bad and held");
    lock(&rig.script.check).extend([Act::Fails("no"), Act::Fails("no")]);
    lock(&rig.script.rename).extend((0..100).map(|_| Act::Fails("")));
    rig.press(20);
    let due = "the clip's file was bad twice (no); it couldn't be kept";
    assert_eq!(rig.failed(), (FailedReason::BadFile, due.to_owned()));
    // The next engine finds it, and deletes it if it is still bad.
    rig.script.held.fetch_add(1, Ordering::SeqCst);
    let (_, folder) = rig.stop();
    assert_eq!(folder.files().len(), 1);
}

#[test]
fn a_full_disk_leaves_nothing_behind() {
    let mut rig = Rig::new("full");
    let full = "couldn't write the clip: No space left on device";
    lock(&rig.script.write).push_back(Act::Fails(full));
    rig.press(20);
    let due = (FailedReason::DiskFull, "the disk is full".to_owned());
    assert_eq!(rig.failed(), due);
    assert_eq!(rig.calls(), ["write"]);
    assert_eq!(rig.folder.files().len(), 0);
    rig.press(20);
    rig.saved();
    rig.stop();
}

/// A virus scanner may keep a new file for a moment, or for longer. Then the clip waits for the next
/// engine, and the clips behind it go on.
#[test]
fn a_whole_clip_that_cannot_get_its_name_is_never_deleted() {
    let mut rig = Rig::new("rename");
    lock(&rig.script.rename).extend([Act::Fails(""), Act::Fails("")]);
    rig.press(20);
    assert_eq!(rig.saved().file_name, FIRST);
    let calls = ["write", "check", "rename", "rename", "rename"];
    assert_eq!(rig.calls(), calls);

    lock(&rig.script.rename).extend((0..100).map(|_| Act::Fails("")));
    rig.press(30);
    let due = "the clip is written, but Windows doesn't let Kairo finish it yet (os error 5); that \
               is tried again when Kairo starts";
    assert_eq!(rig.failed(), (FailedReason::CannotWrite, due.to_owned()));
    // One at once, and one after each of the six pauses that `SOON` has.
    let tries = rig.calls().iter().filter(|c| **c == "rename").count();
    assert_eq!(tries, 7);
    lock(&rig.script.rename).clear();
    rig.press(20);
    assert_eq!(
        rig.saved().file_name,
        format!("{STAMP}_Example Game (2).mp4")
    );
    let (_, folder) = rig.stop();
    let files = folder.files();
    assert_eq!(files.len(), 3, "{files:?}");

    // A new saver of the same engine can't know whether an older one still works on it.
    let mut rig = Rig::with("rename", folder, HANGS);
    rig.script.held.store(1, Ordering::SeqCst);
    rig.record(60);
    rig.press(1);
    rig.saved();
    let (_, folder) = rig.stop();
    let held = folder.files().remove(0);
    let next = left_by_another(&held);
    fs::rename(folder.0.join(&held), folder.0.join(&next)).unwrap();
    let rig = Rig::with("rename", folder, HANGS);
    let named = format!("{STAMP}_Example Game (4).mp4");
    rig.until("the name", |rig| rig.folder.files().contains(&named));
    let (_, folder) = rig.stop();
    assert_eq!(folder.files().len(), 4);
    let says = fs::read_to_string(folder.0.join(named)).unwrap();
    assert_eq!(says, "epoch 0 540 2399");
}

/// The name that the same file would have if the engine before had written it.
pub(super) fn left_by_another(file: &str) -> String {
    let id = std::process::id();
    file.replacen(&format!("-{id}-"), &format!("-{}-", id + 1), 1)
}

#[test]
fn no_file_is_ever_overwritten() {
    let mut rig = Rig::new("names");
    fs::write(rig.folder.0.join(FIRST), "older").unwrap();
    for n in 2..5 {
        rig.press(20);
        let due = format!("{STAMP}_Example Game ({n}).mp4");
        assert_eq!(rig.saved().file_name, due);
    }
    let (_, folder) = rig.stop();
    assert_eq!(folder.files().len(), 4);
    let first = fs::read_to_string(folder.0.join(FIRST)).unwrap();
    assert_eq!(first, "older");
}

#[test]
fn a_panic_is_a_failed_save_and_the_next_one_works() {
    let mut rig = Rig::new("panic");
    let due = (
        FailedReason::Internal,
        "Kairo couldn't finish the save".to_owned(),
    );
    let script = Arc::clone(&rig.script);
    for step in [&script.write, &script.check, &script.rename] {
        lock(step).push_back(Act::Panics);
        rig.press(20);
        assert_eq!(rig.failed(), due);
    }
    // In the other thread, before the plan and after it.
    for early in [true, false] {
        let last = rig.recording.now();
        rig.clock.store(last + HNS / 30, Ordering::SeqCst);
        let planned = rig.recording.planned();
        if !early {
            rig.press(20);
            rig.until("the plan", |rig| rig.recording.planned() > planned);
        }
        rig.script.clock_panics.store(true, Ordering::SeqCst);
        if early {
            rig.press(20);
        }
        assert_eq!(rig.failed(), due);
        rig.record(2);
    }
    rig.press(20);
    rig.saved();
    rig.stop();
}

#[test]
fn stopping_finishes_what_has_begun() {
    let mut rig = Rig::new("stop");
    let go = Rig::block(&rig.script.write);
    rig.press(20);
    rig.press(30);
    // This one waits for packets that won't come any more.
    rig.clock.store(rig.recording.now() + HNS, Ordering::SeqCst);
    rig.press(10);
    rig.until("all plans", |rig| rig.recording.planned() == 3);
    let late = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        drop(go);
    });
    let (ends, folder) = rig.stop();
    late.join().unwrap();
    let ends: Vec<u32> = ends
        .into_iter()
        .map(|end| end.unwrap().duration_ms)
        .collect();
    assert_eq!(ends, [21_000, 31_000, 10_000]);
    assert_eq!(folder.files().len(), 3);
}

#[test]
fn a_disk_that_hangs_ends_every_save() {
    let mut rig = Rig::with("hangs", Folder::new("hangs"), Duration::from_millis(300));
    rig.record(2_400);
    let due = (
        FailedReason::CannotWrite,
        "the disk doesn't answer".to_owned(),
    );
    let go = Rig::block(&rig.script.write);
    rig.press(20);
    rig.press(20);
    assert_eq!((rig.failed(), rig.failed()), (due.clone(), due.clone()));
    // New ones too, as long as it hangs.
    rig.press(20);
    assert_eq!(rig.failed(), due);
    assert_eq!(rig.saver.in_flight(), 0);
    // It answers again. The file that hung is whole, so it stays; the second one had been told.
    drop(go);
    rig.until("the file", |rig| rig.folder.files() == [FIRST]);
    rig.until("the thread", |rig| {
        lock(&rig.saver.shared.writing).is_none()
    });
    rig.press(20);
    assert_eq!(rig.saved().job_id, "job-4");
    assert_eq!(rig.calls().iter().filter(|c| **c == "write").count(), 2);

    // Stopping doesn't wait for it either.
    let go = Rig::block(&rig.script.write);
    rig.press(20);
    rig.until("the file", |rig| lock(&rig.saver.shared.writing).is_some());
    let since = Instant::now();
    let Rig { saver, news, .. } = rig;
    saver.stop();
    assert!(since.elapsed() < LONG / 2, "{:?}", since.elapsed());
    let end = news.recv_timeout(LONG).unwrap();
    assert!(matches!(end, News::Failed(ClipFailed { job_id, .. }) if job_id == "job-5"));
    drop(go);
    // The sender goes with the thread that was left behind, and nothing more was told.
    assert_eq!(news.iter().count(), 0);
}

/// The PC falls asleep while a file is written, for longer than a disk may hang.
#[test]
fn a_disk_does_not_hang_because_the_pc_sleeps() {
    let mut rig = Rig::with("asleep", Folder::new("asleep"), Duration::from_secs(5));
    rig.record(2_400);
    let go = Rig::block(&rig.script.write);
    rig.press(20);
    rig.until("the file", |rig| !lock(&rig.script.calls).is_empty());
    // The last look at the disk was a minute ago.
    let before = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
    let writing = |rig: &Rig| lock(&rig.saver.shared.writing).as_ref().unwrap().looked;
    lock(&rig.saver.shared.writing).as_mut().unwrap().looked = before;
    rig.until("a look at the disk", |rig| writing(rig) > before);
    drop(go);
    assert_eq!(rig.saved().file_name, FIRST);
    rig.stop();
}

/// What an engine before this one left in `folder`: one file for each of `says`, in this order.
fn leave(folder: &Folder, says: &[&str]) -> Vec<String> {
    let other = std::process::id() + 1;
    let names = (1..).zip(says).map(|(n, says)| {
        let name = format!(".kairo-{other}-{n}-2026-12-25_20-00-0{n}_Kairo.mp4.tmp");
        fs::write(folder.0.join(&name), says).unwrap();
        name
    });
    names.collect()
}

#[test]
fn whole_clips_that_were_left_behind_get_their_names() {
    let folder = Folder::new("left");
    // The last three can't be read, make the check panic, and can't be renamed.
    let left = leave(
        &folder,
        &[
            "epoch 0 1 9",
            "half",
            "",
            "epoch 0 2 9",
            "unreadable",
            "panic",
            "epoch 0 3 9 stuck",
        ],
    );
    let named = |n, more| format!("2026-12-25_20-00-0{n}_Kairo{more}.mp4");
    let ours = std::process::id();
    let others = [
        named(4, ""),
        format!(".kairo-{ours}-3000000-2026-12-25_20-00-08_Kairo.mp4.tmp"),
        ".kairo-1-2.mp4.tmp".to_owned(),
        "notes.tmp".to_owned(),
    ];
    for file in &others {
        fs::write(folder.0.join(file), "half").unwrap();
    }
    let is_folder = left[0].replacen("-1-", "-9-", 1);
    fs::create_dir(folder.0.join(&is_folder)).unwrap();

    let mut rig = Rig::with("left", folder, HANGS);
    rig.script.held.store(1, Ordering::SeqCst);
    // Each of them is checked, and three pass.
    rig.until("the last one", |rig| lock(&rig.script.calls).len() == 7 + 3);
    // Nobody waits for them, so nobody is told.
    rig.quiet();
    rig.record(60);
    rig.press(1);
    rig.saved();
    let (_, folder) = rig.stop();
    let mut due = vec![FIRST.to_owned(), named(1, ""), named(4, " (2)"), is_folder];
    due.extend(others.into_iter().chain(left[4..].iter().cloned()));
    due.sort();
    assert_eq!(folder.files(), due);
    let says = |file: &str| fs::read_to_string(folder.0.join(file)).unwrap();
    assert_eq!(says(&named(1, "")), "epoch 0 1 9");
    assert_eq!(says(&named(4, " (2)")), "epoch 0 2 9");
    assert_eq!(says(&named(4, "")), "half");
}

#[test]
fn a_new_clip_waits_for_one_file_that_was_left_behind_at_most() {
    let folder = Folder::new("order");
    leave(&folder, &["epoch 0 1 9"; 5]);
    let (mut rig, go) = Rig::busy("order", folder, HANGS);
    rig.record(60);
    rig.press(1);
    rig.press(1);
    // The first clip was handed on before the second one was planned.
    rig.until("both plans", |rig| rig.recording.planned() == 2);
    drop(go);
    rig.saved();
    rig.saved();
    let calls = rig.calls();
    assert_eq!(calls[..5], ["check", "rename", "write", "check", "rename"]);
    rig.until("the rest", |rig| rig.folder.files().len() == 5 + 2);
    rig.stop();
}

#[test]
fn stopping_waits_for_one_file_that_was_left_behind_at_most() {
    let folder = Folder::new("rest");
    let left = leave(&folder, &["epoch 0 1 9"; 3]);
    let (rig, go) = Rig::busy("rest", folder, HANGS);
    let shared = Arc::downgrade(&rig.saver.shared);
    let users = shared.strong_count();
    let late = thread::spawn(move || {
        // Once the other thread has ended, no clip can come any more.
        let since = Instant::now();
        while shared.strong_count() == users && since.elapsed() < LONG {
            thread::sleep(Duration::from_millis(1));
        }
        drop(go);
    });
    let Rig { saver, folder, .. } = rig;
    saver.stop();
    late.join().unwrap();
    let files = folder.files();
    assert_eq!(files.len(), 3);
    assert_eq!(left.iter().filter(|file| files.contains(file)).count(), 2);
}

#[test]
fn a_disk_that_hangs_on_what_was_left_behind_is_noticed_too() {
    let folder = Folder::new("hangs too");
    leave(&folder, &["epoch 0 1 9"]);
    let (mut rig, go) = Rig::busy("hangs too", folder, SOON);
    rig.record(60);
    rig.press(1);
    assert_eq!(rig.failed().1, "the disk doesn't answer");
    drop(go);
    rig.until("the name", |rig| {
        rig.folder.files() == ["2026-12-25_20-00-01_Kairo.mp4"]
    });
    rig.until("the thread", |rig| {
        lock(&rig.saver.shared.writing).is_none()
    });
    rig.press(1);
    rig.saved();
    rig.stop();
}

/// Many saves with all kinds of trouble at once: each one ends once, and `stop` checks that no
/// unfinished file is left.
#[test]
fn whatever_happens_each_save_ends_once() {
    let mut rig = Rig::new("trouble");
    let mut chance = 7_u32;
    let mut chance = move |of: u32| {
        chance = chance.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (chance >> 16) % of
    };
    for _ in 0..300 {
        for step in [&rig.script.write, &rig.script.check] {
            lock(step).push_back(match chance(8) {
                0 => Act::Fails("No space left on device"),
                1 => Act::Panics,
                _ => Act::Fine,
            });
        }
        if chance(20) == 0 {
            rig.script.clock_panics.store(true, Ordering::SeqCst);
        }
        match chance(6) {
            0 => rig.press_at(chance(40), i64::from(chance(50)) * HNS),
            1 => rig.press_at(10, -HNS),
            _ => rig.press(chance(40)),
        }
        rig.record(i64::from(chance(90)));
    }
    // How many work depends on how the threads get their turns, and they all have the same second,
    // which is enough for 99. `stop` checks the rest.
    let (ends, folder) = rig.stop();
    let saved = ends.iter().flatten().count();
    assert!((10..=99).contains(&saved), "{saved}");
    let named = |file: &&String| !file.starts_with(".kairo-") && !file.contains("(damaged)");
    assert_eq!(folder.files().iter().filter(named).count(), saved);
}
