// SPDX-License-Identifier: GPL-3.0-or-later
//! The real `kairo-cli` against an engine: on the Mac and Linux the real `kairo-mock-engine`, on
//! Windows CI a made-up one on the pipe that the real one will have.

// clippy.toml allows these in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use kairo_core::rpc::RpcError;
use kairo_pipe::{Server, Service};
use kairo_rpc::{BufferStatus, ClipSaveParams, EngineInfo, EngineState, EngineStatus, JobRef};
use serde_json::{Value, json};

/// Runs `kairo-cli`: its exit code and the object that it printed.
fn run(mut cli: Command, line: &str) -> (i32, Value) {
    let ended = cli.args(line.split_whitespace()).output().unwrap();
    let printed = String::from_utf8(ended.stdout).unwrap();
    eprintln!("{line}: {printed}");
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "", "{line}");
    let report = serde_json::from_str(&printed).unwrap();
    // It names neither the pipe, which has the user's SID in it, nor the socket.
    let address = kairo_pipe::address().unwrap();
    let name = address.rsplit(['\\', '/']).next().unwrap();
    assert!(!printed.contains(name), "{printed}");
    (ended.status.code().unwrap(), report)
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kairo-cli"))
}

/// A made-up engine. It takes every save, and leaves the rest to its test.
struct Fake {
    saves: Mutex<Vec<ClipSaveParams>>,
    /// Goes with the shutdown.
    begun: Mutex<Option<mpsc::Sender<()>>>,
}

impl Fake {
    /// Starts one: the engine, its server, and what hears of each save as it begins.
    fn start(address: &str) -> (Arc<Self>, Server, mpsc::Receiver<()>) {
        let (begun, saves) = mpsc::channel();
        let fake = Arc::new(Self {
            saves: Mutex::default(),
            begun: Mutex::new(Some(begun)),
        });
        let info = EngineInfo {
            name: "made-up".to_owned(),
            version: "0".to_owned(),
            pid: std::process::id(),
            started_at: "2026-12-26T18:04:11.250Z".to_owned(),
        };
        let server = Server::start(address, info, fake.clone()).unwrap();
        (fake, server, saves)
    }
}

impl Service for Fake {
    fn status(&self) -> EngineStatus {
        EngineStatus {
            state: EngineState::Idle,
            buffer: BufferStatus {
                buffered_ms: 0,
                capacity_ms: 300_000,
                bytes: 0,
            },
            game: None,
            saves_in_flight: 0,
            session_locked: false,
            display_on: true,
        }
    }

    fn save(&self, save: ClipSaveParams) -> Result<JobRef, RpcError> {
        self.saves.lock().unwrap().push(save);
        self.begun
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .send(())
            .unwrap();
        Ok(JobRef {
            job_id: "ours".to_owned(),
        })
    }

    fn shutdown(&self) {
        *self.begun.lock().unwrap() = None;
    }
}

#[test]
fn a_bad_command_line_exits_with_2() {
    for line in ["", "save", "save --length 301", "status now"] {
        let ended = cli().args(line.split_whitespace()).output().unwrap();
        assert_eq!(ended.status.code(), Some(2), "{line}");
        assert!(
            ended.stdout.is_empty() && !ended.stderr.is_empty(),
            "{line}"
        );
    }
}

#[cfg(unix)]
mod mock {
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ExitStatus, Stdio};
    use std::sync::Once;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    use super::*;

    /// A running mock engine, in a temp folder of its own.
    struct Mock {
        folder: PathBuf,
        program: Child,
    }

    impl Mock {
        fn start(more: &[&str]) -> Self {
            let folder = folder();
            let program = Command::new(mock_engine())
                .args(more)
                .env("TMPDIR", &folder)
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mock = Self { folder, program };
            until("the mock listens", || {
                mock.folder.join("kairo-engine.sock").exists().then_some(())
            });
            mock
        }

        fn run(&self, line: &str) -> (i32, Value) {
            run(cli_in(&self.folder), line)
        }

        fn end(mut self) -> ExitStatus {
            until("the mock ends", || self.program.try_wait().unwrap())
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            let _ = self.program.kill();
            let _ = self.program.wait();
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    /// A new temp folder, with a name short enough for a socket in it.
    fn folder() -> PathBuf {
        static USED: AtomicU32 = AtomicU32::new(0);
        let number = USED.fetch_add(1, Ordering::Relaxed);
        let folder = env::temp_dir().join(format!("kcli-{}-{number}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn cli_in(folder: &Path) -> Command {
        let mut cli = cli();
        cli.env("TMPDIR", folder);
        cli
    }

    /// The mock engine's program, built once: Cargo builds only those of the package it tests.
    fn mock_engine() -> PathBuf {
        static BUILT: Once = Once::new();
        BUILT.call_once(|| {
            let mut build = Command::new(env!("CARGO"));
            build.args(["build", "--locked", "-p", "kairo-mock-engine"]);
            if !cfg!(debug_assertions) {
                build.arg("--release");
            }
            assert!(build.status().unwrap().success());
        });
        Path::new(env!("CARGO_BIN_EXE_kairo-cli")).with_file_name("kairo-mock-engine")
    }

    fn until<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let began = Instant::now();
        loop {
            if let Some(done) = done() {
                return done;
            }
            assert!(began.elapsed() < Duration::from_secs(20), "not yet: {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn talks_to_the_mock_engine() {
        let mock = Mock::start(&[]);
        let (code, report) = mock.run("status");
        assert_eq!((code, &report["ok"]), (0, &json!(true)), "{report}");
        assert_eq!(report["method"], "engine.status");
        assert_eq!(report["result"]["state"], "recording");
        assert!(report["round_trip_ms"].as_f64().unwrap() > 0.0);

        // The mock says how a save ended up to half a second later.
        let (code, report) = mock.run("save --length 10");
        assert_eq!((code, &report["ok"]), (0, &json!(true)), "{report}");
        assert_eq!(report["method"], "clip.save");
        assert_eq!(report["result"]["durationMs"], 10_000);
        let name = report["result"]["fileName"].as_str().unwrap();
        assert!(name.ends_with("_Mock Game.mp4"), "{name}");
        assert!(report["took_ms"].as_f64() > report["round_trip_ms"].as_f64());
        assert_eq!(report.get("pressed_qpc"), None);

        let (code, report) = mock.run("shutdown");
        assert_eq!((code, &report["ok"]), (0, &json!(true)), "{report}");
        assert_eq!(
            (&report["method"], &report["result"]),
            (&json!("engine.shutdown"), &json!({}))
        );
        assert!(mock.end().success());
    }

    #[test]
    fn a_save_without_a_clip_is_a_failure() {
        let mock = Mock::start(&["--fail-saves"]);
        let (code, report) = mock.run("save --length=30");
        assert_eq!((code, &report["ok"]), (1, &json!(false)), "{report}");
        let error = &report["error"];
        assert_eq!(
            (&error["code"], &error["data"]["reason"]),
            (&json!(0), &json!("diskFull"))
        );
        assert_eq!(error["message"], "the mock was started with --fail-saves");
        assert!(report["took_ms"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn says_which_save_an_engine_took_before_it_went() {
        let folder = folder();
        let address = folder.join("kairo-engine.sock");
        let (_fake, server, saves) = Fake::start(address.to_str().unwrap());
        let engine = thread::spawn(move || {
            saves.recv().unwrap();
            server.close();
        });
        let (code, report) = run(cli_in(&folder), "save --length 30");
        assert_eq!((code, &report["ok"]), (1, &json!(false)), "{report}");
        let error = json!({
            "code": 0,
            "message": "the engine closed the connection",
            "data": {"jobId": "ours"},
        });
        assert_eq!(report["error"], error);
        engine.join().unwrap();
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn says_that_no_engine_runs() {
        let folder = folder();
        for line in ["status", "save --length 30", "shutdown"] {
            let (code, report) = run(cli_in(&folder), line);
            assert_eq!((code, &report["ok"]), (1, &json!(false)), "{report}");
            let error = json!({"code": 0, "message": "the engine isn't running"});
            assert_eq!(report["error"], error, "{line}");
        }
        let _ = fs::remove_dir_all(folder);
    }
}

#[cfg(windows)]
mod pipe {
    use kairo_rpc::{ClipSaved, Notification};

    use super::*;

    /// A save takes this long.
    const SAVE: Duration = Duration::from_millis(200);

    fn clip(job_id: &str) -> Notification {
        Notification::ClipSaved(ClipSaved {
            job_id: job_id.to_owned(),
            clip_id: "clip".to_owned(),
            file_name: format!("{job_id}.mp4"),
            duration_ms: 30_100,
            shortened: None,
            missing_sound: Vec::new(),
        })
    }

    #[test]
    fn talks_to_the_engine_on_its_own_pipe() {
        if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
            eprintln!("skipped: KAIRO_CI_DESKTOP isn't set, and a real engine may have the pipe");
            return;
        }
        let address = kairo_pipe::address().unwrap();
        let (code, report) = run(cli(), "status");
        assert_eq!((code, &report["error"]["code"]), (1, &json!(0)), "{report}");

        let (fake, server, saves) = Fake::start(&address);
        // Each save ends a little later, after somebody else's. It goes on until the shutdown.
        let saver = thread::spawn(move || {
            for () in saves {
                server.tell(clip("another"));
                thread::sleep(SAVE);
                server.tell(clip("ours"));
            }
            server.close();
        });

        let (code, report) = run(cli(), "status");
        assert_eq!(
            (code, &report["result"]["state"]),
            (0, &json!("idle")),
            "{report}"
        );
        let before = kairo_window::platform::now_hns();
        let (code, report) = run(cli(), "save --length 30");
        let after = kairo_window::platform::now_hns();
        assert_eq!((code, &report["ok"]), (0, &json!(true)), "{report}");
        assert_eq!(report["result"]["fileName"], "ours.mp4");
        // The engine was told the time of the press, and the clip came as much later as it says.
        let save = fake.saves.lock().unwrap().pop().unwrap();
        assert_eq!((save.length_s, save.binding_id), (Some(30), None));
        let pressed = save.qpc.unwrap();
        assert_eq!(report["pressed_qpc"], pressed);
        let took = report["took_ms"].as_f64().unwrap();
        let most = (after - pressed) as f64 / 10_000.0;
        assert!(
            before < pressed && SAVE.as_secs_f64() * 1_000.0 < took && took < most,
            "{report}"
        );

        let (code, report) = run(cli(), "shutdown");
        assert_eq!((code, &report["result"]), (0, &json!({})), "{report}");
        saver.join().unwrap();
        let (code, _) = run(cli(), "status");
        assert_eq!(code, 1);
    }
}
