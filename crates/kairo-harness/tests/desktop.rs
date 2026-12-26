// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-harness.exe` as `pc harness` starts it, in `C:\kairo\logs`, beside the testbed and
//! kairo-wgc-probe that cargo built. Only on Windows CI's desktop (`KAIRO_CI_DESKTOP`): the testbed
//! covers the whole screen.

#![cfg(windows)]
// clippy.toml allows these in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kairo_core::layout::{DEFAULT_ROOT, Layout};
use serde_json::Value;

/// CI's monitor, and the logs folder, made as the bootstrap makes it.
fn desktop() -> Option<(String, PathBuf)> {
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let logs = PathBuf::from(Layout::new(DEFAULT_ROOT).logs_dir());
    fs::create_dir_all(&logs).unwrap();
    let targets = kairo_display::targets().unwrap();
    let primary = targets.into_iter().find(|t| t.primary).unwrap();
    Some((primary.device_path, logs))
}

fn harness(verb: &str, run_id: &str, monitor: &str, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kairo-harness"))
        .args([verb, "--run-id", run_id, "--monitor", monitor])
        .args(more)
        .output()
        .unwrap()
}

/// A whole run of `verb` with traces of `seconds`, in its folder: what it printed, which names
/// nothing of the PC, and its report.
fn whole(verb: &str, folder: &Path, monitor: &str, seconds: &str) -> (String, Value) {
    let _ = fs::remove_dir_all(folder);
    let id = folder.file_name().unwrap().to_str().unwrap();
    let more = ["--seconds", seconds, "--oled", "--", "--device", "software"];
    let ended = harness(verb, id, monitor, &more);
    let said = String::from_utf8(ended.stdout).unwrap() + &String::from_utf8(ended.stderr).unwrap();
    let report = read(&folder.join("harness.json"));
    eprintln!("{said}\n{report:#}");
    assert_eq!(ended.status.code(), Some(0));
    assert_eq!(
        (&report["exit_code"], &report["verb"]),
        (&0.into(), &verb.into())
    );
    let steady = report["warmup"]["misses"].is_u64();
    assert_ne!(steady, report["unsteady"].is_string());
    let luid = report["adapter"]["luid"].as_str().unwrap();
    let device = report["adapter"]["device"].as_str().unwrap();
    for detail in [monitor, luid, device, "DISPLAY#", "C:\\"] {
        assert!(!said.contains(detail), "{detail}: {said}");
    }
    // The id is taken now.
    let again = harness(verb, id, monitor, &more);
    assert_eq!(again.status.code(), Some(2));
    (said, report)
}

fn read(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

/// The real program from start to end. GitHub's machine loses frames, so the report has either a
/// steady second or why there was none; the trace comes either way.
#[test]
fn probe_leaves_its_reports_and_prints_nothing_of_the_pc() {
    let Some((monitor, logs)) = desktop() else {
        return;
    };
    let id = "probe-20261226-201501";
    let folder = logs.join(id);
    let (said, report) = whole("probe", &folder, &monitor, "3");
    assert_eq!(report["check"]["replays"], true);
    let steady = report["unsteady"].is_null();
    assert_ne!(steady, said.contains("frames were not steady"), "{said}");
    assert_eq!(read(&folder.join("caps.json"))["kairo_wgc_caps"], 1);
    assert!(said.starts_with(&format!("{id}: exit 0 (")), "{said}");
    fs::remove_dir_all(&folder).unwrap();
}

/// SP2's list for GitHub's monitor beside one testbed. Whatever its verdicts are there, every
/// capture has its row and its trace, and the last line says what passed.
#[test]
fn sweep_prints_a_row_for_each_capture_and_a_last_line() {
    let Some((monitor, logs)) = desktop() else {
        return;
    };
    let id = "sweep-20261226-201504";
    let folder = logs.join(id);
    let (said, report) = whole("sweep", &folder, &monitor, "2");
    let captures = report["captures"].as_array().unwrap();
    assert_eq!(report["planned"], captures.len());
    let lines: Vec<&str> = said.lines().collect();
    let [title, head, rows @ .., last] = &lines[..] else {
        panic!("{said}");
    };
    let count = captures.len();
    assert!(title.starts_with(&format!("{id}: {count} captures")));
    assert!(head.starts_with("target") && rows.len() == count, "{said}");
    assert!(last.contains("interval"), "{said}");
    for (row, capture) in rows.iter().zip(captures) {
        let name = capture["name"].as_str().unwrap();
        let target = capture["target"].as_str().unwrap();
        assert!(row.starts_with(target), "{row}");
        assert_eq!(capture["check"]["replays"], true, "{name}");
        assert_eq!(capture["summary"]["setup"]["target"], target, "{name}");
        assert_ne!(capture["why"], "the testbed's log doesn't read", "{name}");
        assert!(folder.join(format!("{name}.trace")).is_file());
    }
    assert_eq!(captures[count - 1]["target"], "window");
    fs::remove_dir_all(&folder).unwrap();
}

/// The OLED takes only `probe` and `sweep`; these two start nothing there.
#[test]
fn the_oled_is_refused_by_run_and_corpus() {
    let Some((monitor, logs)) = desktop() else {
        return;
    };
    let run: &[&str] = &["--seconds", "5", "--profile", "capture", "--oled"];
    for (verb, id, more) in [
        ("run", "harness-20261226-201502", run),
        ("corpus", "corpus-20261226-201503", &["--oled"]),
    ] {
        let ended = harness(verb, id, &monitor, more);
        let said = String::from_utf8(ended.stderr).unwrap();
        assert_eq!(ended.status.code(), Some(3), "{verb}: {said}");
        assert!(said.contains("the OLED is refused"), "{verb}: {said}");
        assert!(!Path::new(&logs).join(id).exists(), "{verb}");
    }
}

/// The real program's first way out on a PC without the bootstrap's tools: it says so, and leaves its
/// report. The owner's game is in the report and nowhere else.
#[test]
fn compare_refuses_where_ffmpeg_is_missing() {
    let Some((_, logs)) = desktop() else {
        return;
    };
    let id = "compare-20261227-201504";
    let folder = logs.join(id);
    let _ = fs::remove_dir_all(&folder);
    let tools = PathBuf::from(Layout::new(DEFAULT_ROOT).tools_dir());
    assert!(!tools.join("ffmpeg").exists(), "this PC has them");
    let ended = Command::new(env!("CARGO_BIN_EXE_kairo-harness"))
        .args(["compare", "--run-id", id, "--game", "MyGame.exe"])
        .output()
        .unwrap();
    let said = String::from_utf8(ended.stdout).unwrap() + &String::from_utf8(ended.stderr).unwrap();
    assert_eq!(ended.status.code(), Some(3), "{said}");
    assert!(said.contains("FFmpeg isn't installed"), "{said}");
    assert!(!said.contains("MyGame"), "{said}");
    let report = fs::read_to_string(folder.join("harness.json")).unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    assert_eq!(
        (&report["verb"], &report["exit_code"]),
        (&"compare".into(), &3.into())
    );
    assert_eq!(report["request"]["game"], "MyGame.exe");
    fs::remove_dir_all(&folder).unwrap();
}
