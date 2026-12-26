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

/// The real program from start to end. GitHub's machine loses frames, so whether a second of the
/// testbed's was steady, and with it the trace, is left open: `probe_run`'s own test goes on without.
#[test]
fn probe_leaves_its_reports_and_prints_nothing_of_the_pc() {
    let Some((monitor, logs)) = desktop() else {
        return;
    };
    let id = "probe-20261226-201501";
    let folder = logs.join(id);
    let _ = fs::remove_dir_all(&folder);
    let more = ["--seconds", "3", "--oled", "--", "--device", "software"];
    let ended = harness("probe", id, &monitor, &more);
    let said = String::from_utf8(ended.stdout).unwrap() + &String::from_utf8(ended.stderr).unwrap();
    let read = |name: &str| -> Value {
        serde_json::from_str(&fs::read_to_string(folder.join(name)).unwrap()).unwrap()
    };
    let report = read("harness.json");
    eprintln!("{said}\n{report:#}");
    let code = ended.status.code().unwrap();
    assert!([0, 3].contains(&code), "exit {code}");
    assert_eq!(
        (&report["exit_code"], &report["verb"]),
        (&code.into(), &"probe".into())
    );
    if code == 0 {
        assert_eq!(report["check"]["replays"], true);
        // Only after a second that was steady.
        assert!(report["warmup"]["misses"].is_u64());
    } else {
        let warm_up = &report["phases"][2];
        assert_eq!(
            (&warm_up["name"], &warm_up["outcome"]),
            (&"warmup".into(), &"refused".into())
        );
    }
    // The capability report comes either way.
    assert_eq!(read("caps.json")["kairo_wgc_caps"], 1);
    assert!(said.starts_with(&format!("{id}: exit {code} (")), "{said}");
    let luid = report["adapter"]["luid"].as_str().unwrap();
    let device = report["adapter"]["device"].as_str().unwrap();
    for detail in [&monitor, luid, device, "DISPLAY#", "C:\\"] {
        assert!(!said.contains(detail), "{detail}: {said}");
    }
    // The id is taken now.
    let again = harness("probe", id, &monitor, &more);
    assert_eq!(again.status.code(), Some(2));
    fs::remove_dir_all(&folder).unwrap();
}

/// The OLED takes no other verb, and neither starts anything there.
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
