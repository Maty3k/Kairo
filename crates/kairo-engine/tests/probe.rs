// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe --probe` as `kairo-devrun` starts it on the PC: the real program, which has no
//! console, with files for its output. Only where `KAIRO_CI_DESKTOP` is set: elsewhere it would
//! keep the processor busy for a minute, or use a real AMD card.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use kairo_verify::Clip;
use serde_json::{Value, json};

/// A folder for one test, gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("kairo-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a run of the probe gave.
struct Run {
    code: Option<i32>,
    report: Value,
    lines: usize,
}

/// Runs the probe in software with `args` and the folder `out`, if this is CI's desktop. One at a
/// time, since each keeps every core busy, and a step that is quiet for 20 seconds counts as hung.
fn probe(folder: &Folder, out: &Path, args: &[&str]) -> Option<Run> {
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let output = |name: &str| folder.0.join(name);
    let mut child = Command::new(env!("CARGO_BIN_EXE_kairo-engine"))
        .args(["--probe", "--device", "software"])
        .args(args)
        .arg("--out")
        .arg(out)
        .stdout(File::create(output("out.log")).unwrap())
        .stderr(File::create(output("err.log")).unwrap())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code();
        }
        if began.elapsed() > Duration::from_secs(400) {
            child.kill().unwrap();
            panic!("the probe didn't end by itself");
        }
        thread::sleep(Duration::from_millis(100));
    };
    let [text, errors] = ["out.log", "err.log"].map(|f| fs::read_to_string(output(f)).unwrap());
    eprintln!(
        "exit {code:?} after {:?}\n{text}\n{errors}",
        began.elapsed()
    );

    // The report goes to the Mac, and may be shared from there (CLAUDE.md, Privacy).
    let home = std::env::var("USERNAME").unwrap();
    for private in [":\\", ":/", home.as_str(), "Users"] {
        assert!(
            !text.contains(private) && !errors.contains(private),
            "{private}"
        );
    }
    Some(Run {
        code,
        report: serde_json::from_str(&text).unwrap(),
        lines: text.lines().count(),
    })
}

/// The sessions of `report` that failed, with what they were doing.
fn failed(report: &Value) -> Vec<(&str, &Value)> {
    let names = report["result"]["failed"].as_array().unwrap().iter();
    let names = names.map(|name| name.as_str().unwrap());
    names.map(|name| (name, &report[name]["at"])).collect()
}

/// The clip in `out`, of which the report's word isn't enough.
fn is_a_whole_clip(report: &Value, out: &Path) {
    let said = &report["clip"];
    assert_eq!(
        (&said["ok"], &said["from"]),
        (&json!(true), &json!("mf_memory"))
    );
    // Windows' encoder in software names no colours in its stream, writes CAVLC, and is a touch
    // coarser in the bars than the checker's `test` profile wants. M3's gate asks for none of it.
    for missed in said["missed"].as_array().unwrap() {
        let id = missed.as_str().unwrap().split(':').next().unwrap();
        assert!(
            ["video.params", "content.bars_lines"].contains(&id),
            "{missed}"
        );
    }
    let clip = Clip::read(&mut File::open(out.join("engine-probe.mp4")).unwrap()).unwrap();
    assert!(clip.problems.is_empty(), "{:?}", clip.problems);
    let tracks = clip.movie.unwrap().tracks.len();
    assert_eq!((clip.video_samples.len(), tracks), (600, 4));
}

/// Windows' own encoder in software stands in for AMD's, so everything but the card is real:
/// converter, encoder, sound, file and the clip checker.
#[test]
fn the_whole_program_in_software_makes_a_clip_that_passes_m3_s_gate() {
    let folder = Folder::new("probe-software");
    // The PC's folder isn't there either, the first time.
    let out = folder.0.join("not").join("there");
    let Some(run) = probe(&folder, &out, &["--encoder", "mf", "--frames", "memory"]) else {
        return;
    };
    let report = &run.report;
    assert_eq!((run.code, &report["result"]["exit"]), (Some(0), &json!(0)));
    assert_eq!(report["kairo_probe"], json!(1));
    // `pc run` shows a job's last 200 lines.
    assert!(run.lines < 40, "{}", run.lines);
    assert!(report["ffmpeg"]["libs"]["avcodec"].is_string());
    assert_eq!(report["nv12"]["works"], json!(true));
    // This machine's software graphics can't give FFmpeg a device that encodes.
    assert_eq!(failed(report), [("mf_textures", &json!("opening"))]);

    let session = &report["mf_memory"];
    let each_second: Vec<i64> = (0..600).step_by(60).collect();
    assert_eq!(session["keyframes"], json!(each_second));
    assert_eq!(session["options"]["g"], json!("60"));
    let through = ["pictures", "packets", "left_out"].map(|count| session[count].clone());
    assert_eq!(through, [json!(600), json!(600), json!(0)]);
    assert!((1..=16).contains(&session["most_inside"].as_i64().unwrap()));
    for times in ["convert_ms", "encode_ms", "delay_ms"] {
        let middle_and_worst: Vec<f64> = serde_json::from_value(session[times].clone()).unwrap();
        assert!(middle_and_worst[0] > 0.0 && middle_and_worst[0] <= middle_and_worst[1]);
    }
    assert!(session["first_packet_ms"].as_f64().unwrap() > 0.0);
    assert!(report["mf_memory_again"]["picture_ms"].as_f64().unwrap() > 0.0);
    is_a_whole_clip(report, &out);
}

/// GitHub's machine has no AMD card. The report says so in FFmpeg's words, every other session gets
/// its turn, and the clip comes from the first one that works.
#[test]
fn without_an_amd_card_windows_encoder_makes_the_clip_and_the_exit_code_is_4() {
    let folder = Folder::new("probe-amd");
    let Some(run) = probe(&folder, &folder.0, &["--encoder", "amf"]) else {
        return;
    };
    let report = &run.report;
    assert_eq!((run.code, &report["result"]["exit"]), (Some(4), &json!(4)));
    let sessions = [
        "amf_textures",
        "amf_textures_again",
        "amf_memory",
        "mf_textures",
    ];
    let opening = json!("opening");
    assert_eq!(failed(report), sessions.map(|name| (name, &opening)));
    for name in sessions {
        let error = report[name]["error"].as_str().unwrap();
        assert!(
            error.starts_with("a graphics device that can encode video: "),
            "{error}"
        );
    }
    is_a_whole_clip(report, &folder.0);
}
