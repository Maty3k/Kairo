// SPDX-License-Identifier: GPL-3.0-or-later
//! The report of `--probe`: one JSON object on standard output, with a line for each step, written
//! as soon as the step is over. A step that failed says why, and `at` says what it was doing.
//!
//! **Hangs and crashes.** A graphics driver can hang while an encoder opens, and with a lost card
//! for as long as it likes. Nobody can end such a call. So each step runs on a thread of its own,
//! which has to show a sign of life now and then. One that doesn't stays behind. A crash inside a
//! driver stops its thread in the same way.
//!
//! What still cuts the report off is a library that ends the program itself, as FFmpeg does when it
//! finds a mistake of its own. The lines until then are there, and the last step that standard
//! error names is the one that did it.

use std::any::Any;
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::platform;

/// The version of the report.
const VERSION: u32 = 1;
/// How often a step is looked after.
const LOOK: Duration = Duration::from_millis(100);

/// What a step finds. The step's thread writes it, and what is there by then counts even if that
/// thread never ends.
#[derive(Clone)]
pub(super) struct Said(Arc<Mutex<Finds>>);

struct Finds {
    /// For the report.
    line: Map<String, Value>,
    /// The last sign of life.
    seen: Instant,
    /// Whether nobody waits for the step any more.
    given_up: bool,
}

impl Said {
    pub(super) fn new() -> Said {
        Said(Arc::new(Mutex::new(Finds {
            line: Map::new(),
            seen: Instant::now(),
            given_up: false,
        })))
    }

    /// Adds a find, which is a sign of life too. If it comes too late, the step's thread ends here
    /// and closes what it has open: the next session may be running by now.
    pub(super) fn set(&self, name: &str, value: impl Into<Value>) {
        let mut finds = self.lock();
        if finds.given_up {
            drop(finds);
            panic::resume_unwind(Box::new("too late"));
        }
        finds.line.insert(name.to_owned(), value.into());
        finds.seen = Instant::now();
    }

    /// What the step does from here on.
    pub(super) fn at(&self, what: &str) {
        self.set("at", what);
    }

    fn lock(&self) -> MutexGuard<'_, Finds> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The report.
pub(super) struct Report {
    out: Box<dyn Write>,
    /// For how long a step may show no sign of life, and how long all of them may take together.
    limits: (Duration, Duration),
    began: Instant,
    failed: Vec<String>,
    /// Whether a step's thread stayed behind.
    pub(super) left: bool,
}

impl Report {
    pub(super) fn new(out: Box<dyn Write>, limits: (Duration, Duration)) -> Report {
        let mut report = Report {
            out,
            limits,
            began: Instant::now(),
            failed: Vec::new(),
            left: false,
        };
        let version = env!("CARGO_PKG_VERSION");
        report.write(&format!(
            r#"{{"kairo_probe":{VERSION},"engine":"{version}","#
        ));
        report
    }

    /// Writes a line. If nobody reads it, the steps go on all the same.
    fn write(&mut self, line: &str) {
        let written = writeln!(self.out, "{line}");
        let _ = written.and_then(|()| self.out.flush());
    }

    pub(super) fn line(&mut self, name: &str, value: &Value) {
        self.write(&format!("\"{name}\":{value},"));
    }

    /// Runs the step `name` on a thread of its own, and adds its line: what it found, how long it
    /// took, and if it failed, why.
    pub(super) fn step<T: Send + 'static>(
        &mut self,
        name: &str,
        work: impl FnOnce(&Said) -> Result<T, String> + Send + 'static,
    ) -> Option<T> {
        let (began, said) = (Instant::now(), Said::new());
        let done = if self.began.elapsed() >= self.limits.1 {
            Err("not run: no time is left".to_owned())
        } else {
            let _ = writeln!(io::stderr(), "kairo-engine: {name}");
            let (tell, told) = mpsc::channel();
            let theirs = said.clone();
            let thread = thread::Builder::new().name(name.to_owned()).spawn(move || {
                let done = panic::catch_unwind(AssertUnwindSafe(|| work(&theirs)));
                let _ = tell.send(done.unwrap_or_else(|panic| Err(words(&*panic))));
            });
            match thread {
                Ok(_) => self.wait(&told, &said),
                Err(e) => Err(format!("no thread: {}", e.kind())),
            }
        };
        let mut line = said.lock().line.clone();
        line.insert("ok".to_owned(), done.is_ok().into());
        line.insert("ms".to_owned(), (began.elapsed().as_millis() as u64).into());
        if let Err(why) = &done {
            line.insert("error".to_owned(), why.as_str().into());
            self.failed.push(name.to_owned());
        } else {
            line.remove("at");
        }
        self.line(name, &line.into());
        done.ok()
    }

    /// What the step's thread tells in the end, or why it stays behind.
    fn wait<T>(&mut self, told: &Receiver<Result<T, String>>, said: &Said) -> Result<T, String> {
        let why = loop {
            if let Ok(done) = told.recv_timeout(LOOK) {
                return done;
            }
            let quiet = said.lock().seen.elapsed();
            if let Some(crash) = platform::crash() {
                break format!("crashed: {crash:#010x}");
            } else if quiet >= self.limits.0 {
                break format!("hung: no sign of life for {} s", quiet.as_secs());
            } else if self.began.elapsed() >= self.limits.1 {
                break "stopped: no time is left".to_owned();
            }
        };
        self.left = true;
        let mut finds = said.lock();
        finds.given_up = true;
        Err(match finds.line.get("error").and_then(Value::as_str) {
            Some(before) => format!("{before}; then it {why}"),
            None => why,
        })
    }

    /// The last line, which closes the object.
    pub(super) fn end(&mut self, code: u8) {
        let seconds = super::round(self.began.elapsed().as_secs_f64());
        let last = json!({ "exit": code, "failed": self.failed, "seconds": seconds });
        self.write(&format!("\"result\":{last}}}"));
    }
}

/// What a panic said.
fn words(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    let text = text.or(panic.downcast_ref::<&str>().copied());
    format!("a panic: {}", text.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;
    use crate::cli::exit;

    static ALONE: Mutex<()> = Mutex::new(());

    /// What a report writes, for a test to read. There is one at a time: a crash is told only once,
    /// to whichever report asks first.
    #[derive(Clone)]
    struct Paper {
        text: Rc<RefCell<Vec<u8>>>,
        _alone: Rc<MutexGuard<'static, ()>>,
    }

    impl Write for Paper {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.text.borrow_mut().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Paper {
        /// A report with these limits, in milliseconds, and the paper it writes on.
        fn report(quiet: u64, run: u64) -> (Report, Paper) {
            let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
            let paper = Paper {
                text: Rc::default(),
                _alone: Rc::new(alone),
            };
            let limits = [quiet, run].map(Duration::from_millis);
            (Report::new(Box::new(paper.clone()), limits.into()), paper)
        }

        fn read(&self) -> Value {
            serde_json::from_slice(&self.text.borrow()).unwrap()
        }
    }

    /// Longer than any test here waits.
    fn hang() {
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn each_step_adds_a_line_and_the_whole_is_one_object() {
        let (mut report, paper) = Paper::report(60_000, 60_000);
        let works = report.step("works", |said| {
            said.at("the start");
            said.set("found", vec![1, 2]);
            Ok(2)
        });
        assert_eq!(works, Some(2));
        let fails: Option<()> = report.step("fails", |said| {
            said.at("the start");
            said.set("found", "before");
            Err("no".to_owned())
        });
        let panics: Option<()> = report.step("panics", |_| panic!("too {}", "bad"));
        assert_eq!((fails, panics, report.left), (None, None, false));
        report.end(exit::FAILED);

        assert_eq!(paper.text.borrow().split(|b| *b == b'\n').count(), 5 + 1);
        let mut read = paper.read();
        assert_eq!(read["kairo_probe"], json!(VERSION));
        for step in ["works", "fails", "panics", "result"] {
            // How long it took.
            let line = read[step].as_object_mut().unwrap();
            assert!(line.remove("ms").or(line.remove("seconds")).is_some());
        }
        assert_eq!(read["works"], json!({ "ok": true, "found": [1, 2] }));
        let fails = json!({ "ok": false, "found": "before", "at": "the start", "error": "no" });
        assert_eq!(read["fails"], fails);
        assert_eq!(read["panics"]["error"], json!("a panic: too bad"));
        let result = json!({ "exit": 1, "failed": ["fails", "panics"] });
        assert_eq!(read["result"], result);
    }

    /// As when a driver hangs: the report has what came before, and the next step still runs.
    #[test]
    fn a_step_that_hangs_stays_behind_and_the_next_one_runs() {
        let (mut report, paper) = Paper::report(300, 60_000);
        let began = Instant::now();
        let hangs = report.step("hangs", |said| {
            said.at("opening");
            hang();
            Ok(())
        });
        let fails_first = report.step("fails_first", |said| {
            said.set("error", "no");
            hang();
            Ok(())
        });
        assert_eq!((hangs, fails_first, report.left), (None, None, true));
        assert_eq!(report.step("next", |_| Ok(())), Some(()));
        report.end(exit::DEVICE);
        assert!(began.elapsed() < Duration::from_secs(10));
        let read = paper.read();
        assert_eq!(read["hangs"]["at"], json!("opening"));
        let hung = "hung: no sign of life for 0 s";
        assert_eq!(read["hangs"]["error"], json!(hung));
        let both = format!("no; then it {hung}");
        assert_eq!(read["fails_first"]["error"], json!(both));
        assert_eq!(read["next"]["ok"], json!(true));
    }

    /// As when a driver's call comes back after all: its session mustn't go on beside the next one.
    #[test]
    fn a_step_that_comes_back_too_late_ends_there() {
        let (mut report, paper) = Paper::report(300, 60_000);
        let (tell, told) = mpsc::channel();
        let late = report.step("late", move |said| {
            let _open = tell;
            thread::sleep(Duration::from_millis(900));
            said.set("open_ms", 900);
            hang();
            Ok(())
        });
        assert_eq!(late, None);
        // What it had open goes long before it would have ended by itself.
        let open: Result<(), _> = told.recv_timeout(Duration::from_secs(10));
        assert_eq!(open, Err(RecvTimeoutError::Disconnected));
        report.end(exit::DEVICE);
        assert_eq!(paper.read()["late"].get("open_ms"), None);
    }

    /// A slow card isn't one that hangs.
    #[test]
    fn a_step_that_shows_signs_of_life_goes_on() {
        let (mut report, _) = Paper::report(1_000, 60_000);
        let slow = report.step("slow", |said| {
            for picture in 0..15 {
                said.set("pictures", picture);
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        assert_eq!((slow, report.left), (Some(()), false));
    }

    #[test]
    fn a_crash_stops_only_its_step() {
        let (mut report, paper) = Paper::report(60_000, 60_000);
        platform::survive_crashes();
        let crashes = report.step("crashes", |said| {
            said.at("opening");
            platform::crashes::here();
            Ok(())
        });
        platform::crashes::end_the_program();
        assert_eq!((crashes, report.left), (None, true));
        assert_eq!(report.step("next", |_| Ok(())), Some(()));
        report.end(exit::DEVICE);
        let read = paper.read();
        assert_eq!(read["crashes"]["error"], json!("crashed: 0xc0000005"));
        assert_eq!(read["crashes"]["at"], json!("opening"));
        assert_eq!(read["next"]["ok"], json!(true));
    }

    /// However many signs of life there are, the job's time isn't used up.
    #[test]
    fn no_step_goes_on_or_begins_once_the_time_is_up() {
        let (mut report, paper) = Paper::report(60_000, 300);
        let slow = report.step("slow", |said| {
            for picture in 0..300 {
                said.set("pictures", picture);
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        let late: Option<()> = report.step("late", |_| panic!("it began"));
        report.end(exit::DEVICE);
        assert_eq!((slow, late), (None, None));
        let read = paper.read();
        assert_eq!(read["slow"]["error"], json!("stopped: no time is left"));
        assert_eq!(read["late"]["error"], json!("not run: no time is left"));
    }
}
