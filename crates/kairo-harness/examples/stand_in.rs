// SPDX-License-Identifier: GPL-3.0-or-later
//! Plays the programs of `engine_run`'s tests, whichever its file is called: the testbed,
//! kairo-engine, kairo-cli, kairo-verify, or an FFmpeg that only runs. Nothing is shown or recorded:
//! the testbed's frames are only in its log, and the "clips" are a few words each.
//!
//! The file `script` beside it says what happens, a line each: first how the engine is, then how
//! each save goes. `monitor` has the adapter and the refresh rate of the testbed's, and `testbed`
//! says how its frames are. The programs tell each other the rest by files there: `out` has the
//! engine's folder for clips, `end` how it is to end, and `saves` a letter for each save so far.

#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Nothing runs on for longer, whatever a test does.
const LONGEST: Duration = Duration::from_secs(120);
/// How often the testbed and the engine look around.
const LOOK: Duration = Duration::from_millis(20);
/// The testbed's frames are even for this long, so that its warm-up ends.
const EVEN: Duration = Duration::from_millis(3_500);
/// What Windows makes of a program that crashed: an access violation.
const CRASH: u32 = 0xC000_0005;

fn main() -> ExitCode {
    let exe = std::env::current_exe().unwrap();
    let here = exe.parent().unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let script = said(here, "script");
    let script: Vec<&str> = script.lines().collect();
    ExitCode::from(match exe.file_stem().unwrap().to_str().unwrap() {
        "testbed" => testbed(here, &args),
        "kairo-engine" => engine(here, &args, script[0]),
        "kairo-cli" => cli(here, &args, &script),
        "kairo-verify" => verify(&args),
        "ffmpeg" => {
            thread::sleep(LONGEST);
            0
        }
        _ => 2,
    })
}

/// What `file` beside this program says, if it is there.
fn said(here: &Path, file: &str) -> String {
    fs::read_to_string(here.join(file)).unwrap_or_default()
}

/// What follows `flag`.
fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let at = args.iter().position(|arg| arg == flag).unwrap();
    &args[at + 1]
}

/// Every frame is on time. Or it is `uneven` after [`EVEN`], or `uneven later`, once an engine is
/// there: then one in ten is missed. Or it has `no times`: it can't tell when they were shown.
fn testbed(here: &Path, args: &[String]) -> u8 {
    let (monitor, how) = (said(here, "monitor"), said(here, "testbed"));
    let (luid, refresh_mhz) = monitor.split_once(' ').unwrap();
    let refresh_mhz: u64 = refresh_mhz.parse().unwrap();
    let fps: u64 = after(args, "--fps").parse().unwrap();
    let vblanks = (refresh_mhz as f64 / 1_000.0 / fps as f64).round();
    let step_hns = vblanks * 1e10 / refresh_mhz as f64;
    let (start, start_hns) = (Instant::now(), now_hns());
    let run = after(args, "--run-tag");
    let mut log = File::create(after(args, "--log")).unwrap();
    let head = format!(
        "# kairo-testbed 1\nh pattern=1 run={run} mode=borderless pace=vsync fps={fps} F={fps} \
         size=1024x768 refresh_mhz={refresh_mhz} hdr=0 sdr_white_nits=- max_nits=- \
         start_hns={start_hns}\n"
    );
    log.write_all(head.as_bytes()).unwrap();
    if how == "no times" {
        log.write_all(b"e no_frame_statistics\n").unwrap();
    }
    let ready = json!({"kairo_testbed_ready": 1, "pid": std::process::id(), "hwnd": 1,
        "client": {"left": 0, "top": 0, "width": 1024, "height": 768}, "refresh_mhz": refresh_mhz,
        "adapter_luid": luid, "format": "bgra8", "mode": "borderless", "fps": fps});
    fs::write("ready.tmp", ready.to_string()).unwrap();
    fs::rename("ready.tmp", after(args, "--ready")).unwrap();
    let told = thread::spawn(|| std::io::stdin().read_to_end(&mut Vec::new()));
    let mut next = 0;
    while !told.is_finished() && start.elapsed() < LONGEST {
        let due = (start.elapsed().as_secs_f64() * 1e7 / step_hns) as u64;
        let uneven = match how.as_str() {
            "uneven" => start.elapsed() > EVEN,
            "uneven later" => here.join("out").exists(),
            _ => false,
        };
        let mut lines = String::new();
        for n in next..due {
            let drawn_for = start_hns + (n as f64 * step_hns) as i64;
            lines += &if uneven && n % 10 == 0 {
                format!("m {n} vblank\n")
            } else if how == "no times" {
                format!("f {n} {drawn_for} {drawn_for} -\n")
            } else {
                format!("f {n} {drawn_for} {drawn_for} {drawn_for}\n")
            };
        }
        log.write_all(lines.as_bytes()).unwrap();
        next = due;
        thread::sleep(LOOK);
    }
    log.write_all(b"e end reason=stdin\n").unwrap();
    0
}

/// `records`, or it does so and is `dirty`, which crashes when it is told to end, or `stays` then. Or
/// it `hangs`: it answers, but never records, nor ends. Or it is `mute`: it doesn't even answer.
fn engine(here: &Path, args: &[String], how: &str) -> u8 {
    assert!(after(args, "--window").parse::<isize>().unwrap() != 0);
    if how != "mute" {
        fs::write(here.join("out"), after(args, "--out")).unwrap();
    }
    let start = Instant::now();
    while start.elapsed() < LONGEST {
        match (said(here, "end").as_str(), how) {
            ("crash", _) => break,
            ("quit", _) | ("shutdown", "records") => return 0,
            ("shutdown", "dirty") => std::process::exit(CRASH.cast_signed()),
            _ => thread::sleep(LOOK),
        }
    }
    eprintln!("the stand-in crashed");
    1
}

fn cli(here: &Path, args: &[String], script: &[&str]) -> u8 {
    let pressed = now_hns();
    let took = |mut answer: Value| {
        answer["pressed_qpc"] = json!(pressed);
        answer["took_ms"] = json!((now_hns() - pressed) as f64 / 10_000.0);
        answer
    };
    let good = |result: Value| json!({"ok": true, "result": result});
    let bad = |message: &str| json!({"ok": false, "error": {"code": 0, "message": message}});
    let lost = |reason: &str, message: &str| {
        let mut lost = bad(message);
        lost["error"]["data"] = json!({"jobId": "j", "reason": reason, "message": message});
        took(lost)
    };
    // The engine ends in that time, if it has been told to.
    let gone = |message: &str| {
        thread::sleep(20 * LOOK);
        bad(message)
    };
    let (out, saves) = (said(here, "out"), said(here, "saves").len());
    if out.is_empty() {
        return print(&bad("the engine isn't running"));
    }
    let clip = |name: &str, shortened: Value| {
        took(good(
            json!({"jobId": "j", "clipId": "c", "fileName": name, "durationMs": 30_000,
            "shortened": shortened, "missingSound": []}),
        ))
    };
    let end = |how: &str| fs::write(here.join("end"), how).unwrap();
    print(&match args[0].as_str() {
        "status" if said(here, "end") == "quit" => gone("the engine isn't running"),
        "status" => {
            let locked = saves > 0 && script[saves] == "good, then the PC is locked";
            let state = match script[0] {
                "hangs" => "idle",
                _ if locked => "paused",
                _ => "recording",
            };
            good(json!({
                "state": state,
                "buffer": {"bufferedMs": 60_000, "capacityMs": 120_000, "bytes": 1},
                "savesInFlight": 0, "sessionLocked": locked, "displayOn": true
            }))
        }
        "shutdown" => {
            end("shutdown");
            good(json!({}))
        }
        "save" => {
            assert_eq!(after(args, "--length"), "30");
            let n = saves + 1;
            fs::write(here.join("saves"), "s".repeat(n)).unwrap();
            let name = format!("2027-01-05_20-15-{n:02}_Test Pattern.mp4");
            match script[n] {
                "full" => lost("diskFull", "no room"),
                "damaged" => {
                    let kept = name.replace(".mp4", " (damaged).mp4");
                    fs::write(Path::new(&out).join(kept), "7 s").unwrap();
                    let why = "the clip's file was bad twice (duration: 7 s); it is kept";
                    lost("badFile", why)
                }
                "silent" => took(bad("no clip after 25 s")),
                "elsewhere" => clip(&name, Value::Null),
                "hang" => {
                    thread::sleep(LONGEST);
                    return 1;
                }
                "crash" => {
                    end("crash");
                    took(gone("the engine closed the connection"))
                }
                words => {
                    fs::write(Path::new(&out).join(&name), words).unwrap();
                    if words == "good, then the engine ends" {
                        end("quit");
                    }
                    let paused = json!({"askedMs": 30_000, "reason": "paused"});
                    clip(
                        &name,
                        if words == "paused" {
                            paused
                        } else {
                            Value::Null
                        },
                    )
                }
            }
        }
        _ => return 2,
    })
}

/// Prints an answer; its exit code.
fn print(answer: &Value) -> u8 {
    println!("{answer:#}");
    u8::from(answer["ok"] != true)
}

/// The clip's own words say what is wrong with it. `earlier.clips` warns of one that is still there
/// although it was judged.
fn verify(args: &[String]) -> u8 {
    assert!(Path::new(after(args, "--testbed-log")).is_file());
    assert!(after(args, "--pressed-at").parse::<i64>().unwrap() > 0);
    let clip = Path::new(after(args, "check"));
    let words = fs::read_to_string(clip).unwrap();
    if words == "no report" {
        return 3;
    }
    let (failing, detail) = match words.as_str() {
        "bad" | "bad, uneven" => ("cadence.drops_dups", "12 drops"),
        "paused" => ("duration", "10 s"),
        "muted" => (
            "audio.routing",
            "Mic: never above -90 dBFS, so no microphone was recorded",
        ),
        _ => ("", ""),
    };
    let left = fs::read_dir(clip.parent().unwrap()).unwrap();
    let first = left.map(|clip| clip.unwrap().file_name()).min();
    let warn = |warns| if warns { "warn" } else { "pass" };
    let missed = if words.contains("uneven") { 540 } else { 0 };
    let checks = json!([
        {"id": failing, "status": "fail", "detail": detail},
        {"id": "video.gop", "status": "pass", "detail": "-"},
        {"id": "earlier.clips", "status": warn(first.as_deref() != clip.file_name()), "detail": "-"},
        {"id": "source.stability", "status": warn(missed > 0), "detail": "-",
            "value": {"frames": 5_400, "missed": missed, "unlogged": 0,
                "share": f64::from(missed) / 5_400.0},
            "limit": {"max_share": 0.001}}
    ]);
    let good = failing.is_empty();
    let checks = &checks.as_array().unwrap()[usize::from(good)..];
    let verdict = if good { "pass" } else { "fail" };
    let report = json!({"kairo_verify": 1, "verdict": verdict, "checks": checks});
    fs::write(after(args, "--json"), report.to_string()).unwrap();
    u8::from(!good)
}

/// The clock that kairo-cli reads at the press.
fn now_hns() -> i64 {
    #[cfg(windows)]
    return kairo_window::platform::now_hns();
    #[cfg(not(windows))]
    0
}
