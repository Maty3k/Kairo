// SPDX-License-Identifier: GPL-3.0-or-later
//! The testbed on Windows, for `run`, `probe` and `sweep` (docs/research/16-verify-testbed/README.md §8.3,
//! phases 0, 1, 2 and 4): the monitor it can run on, its start in the run folder, its ready file
//! and log checked, its warm-up, its stop, and what its end was. It is killed and reaped if it is
//! dropped while it runs.

use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use std::os::windows::process::CommandExt;

use kairo_core::testbed_log::{TestbedLog, TestbedRecord};
use kairo_display::{AdapterInfo, DisplayTarget};

use crate::outcome::{self, Outcome};
use crate::phases::{Phase, exit};
use crate::platform::CREATE_NO_WINDOW;
use crate::ready::{Expected, Ready};
use crate::report::{AdapterFacts, ChildFacts, DisplayFacts, WarmupFacts, last_line};
use crate::run::{Guarded, LOG_MAX, POLL, code, output_file, read_capped};
use crate::testbed::{self, Start};
use crate::warmup::{self, Judgement, Next, WarmUp};

/// A monitor the testbed can run on, and the adapter that drives it.
pub(crate) struct Monitor {
    pub(crate) target: DisplayTarget,
    pub(crate) adapter: AdapterInfo,
    pub(crate) refresh_mhz: u64,
    /// The testbed's rate.
    pub(crate) fps: u32,
    /// The testbed's vblanks per frame.
    pub(crate) k: u32,
}

impl Monitor {
    /// The active display at `path`, if it shows a picture of its own at a known refresh rate and
    /// the testbed can run there with vsync at `fps` (`None`: its own rounded rate). One in HDR
    /// only if `hdr_ok`.
    pub(crate) fn find(path: &str, fps: Option<u32>, hdr_ok: bool) -> Result<Monitor, Outcome> {
        let refuse = |reason| Outcome::new(exit::REFUSED, reason);
        let targets = kairo_display::targets()
            .map_err(|_| Outcome::new(exit::FAILED, "the displays can't be listed"))?;
        let target = kairo_display::find_by_path(&targets, path)
            .ok_or_else(|| refuse("the monitor isn't connected or active"))?;
        if target.cloned {
            return Err(refuse("the monitor mirrors another"));
        }
        let refresh_mhz = target
            .refresh
            .millihertz()
            .ok_or_else(|| refuse("the monitor's refresh rate is unknown"))?;
        let hdr = target.hdr.active || target.hdr.mode == Some(kairo_display::ColorMode::Hdr);
        if hdr && !hdr_ok {
            return Err(refuse("the monitor is in HDR"));
        }
        let fps = fps.unwrap_or(((refresh_mhz + 500) / 1_000) as u32);
        let k = target
            .refresh
            .fits_vsync(fps)
            .ok_or_else(|| refuse("the monitor can't show the testbed's rate with vsync"))?;
        let adapter = kairo_display::adapter_for_luid(target.adapter_luid)
            .map_err(|_| refuse("the monitor's adapter can't be found"))?;
        Ok(Monitor {
            target: target.clone(),
            adapter,
            refresh_mhz,
            fps,
            k,
        })
    }

    /// Its adapter's LUID.
    pub(crate) fn luid(&self) -> String {
        self.target.adapter_luid.to_string()
    }

    /// The display, for the report.
    pub(crate) fn display_facts(&self) -> DisplayFacts {
        DisplayFacts {
            refresh_mhz: self.refresh_mhz,
            source_hz: (self.refresh_mhz + 500) / 1_000,
            vsync_k: self.k,
            color_mode: self
                .target
                .hdr
                .mode
                .map(|m| format!("{m:?}").to_ascii_lowercase()),
        }
    }

    /// The adapter, for the report.
    pub(crate) fn adapter_facts(&self) -> AdapterFacts {
        AdapterFacts {
            luid: self.luid(),
            dxgi_index: self.adapter.dxgi_index,
            device: format!(
                "{:04x}:{:04x}",
                self.adapter.vendor_id, self.adapter.device_id
            ),
            log_device: None,
            matches: None,
        }
    }
}

/// How a warm-up ended while the testbed still ran.
pub(crate) enum WarmedUp {
    /// With a steady second.
    Steady(WarmupFacts),
    /// At its limit, without one: why.
    Unsteady(Outcome),
}

/// A testbed the harness started.
pub(crate) struct Testbed {
    /// The run folder.
    folder: PathBuf,
    /// Taken once its end is noted.
    child: Option<Guarded>,
    stdin: Option<ChildStdin>,
    pid: u32,
    fps: u32,
    run_tag: u8,
    /// What it did, for the report.
    pub(crate) facts: ChildFacts,
}

impl Testbed {
    /// Starts `exe` in the run folder `folder`.
    pub(crate) fn start(exe: &Path, folder: &Path, start: &Start<'_>) -> Result<Testbed, Outcome> {
        let err = output_file(folder, "testbed.err")?;
        let mut child = Command::new(exe)
            .args(testbed::args(start))
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(err)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Guarded::new)
            .map_err(|_| Outcome::new(exit::FAILED, "the testbed didn't start"))?;
        Ok(Testbed {
            folder: folder.to_owned(),
            stdin: child.child.stdin.take(),
            pid: child.child.id(),
            child: Some(child),
            fps: start.fps,
            run_tag: start.run_tag,
            facts: ChildFacts::default(),
        })
    }

    /// Phase 1: waits for its ready file and checks it against `monitor`.
    pub(crate) fn wait_ready(
        &mut self,
        monitor_luid: &str,
        refresh_mhz: u64,
        hdr_ok: bool,
    ) -> Result<Ready, Outcome> {
        let ready_path = self.folder.join("ready.json");
        let deadline = Instant::now() + Duration::from_secs(Phase::Testbed.limit_s(0).into());
        let ready = loop {
            if let Some(text) = read_capped(&ready_path, 1 << 16) {
                break Ready::parse(&text).map_err(|r| Outcome::new(r.code, r.reason))?;
            }
            if let Some(status) = self.ended() {
                return Err(self
                    .reason_of_end()
                    .unwrap_or_else(|| outcome::testbed_before_ready(code(Some(status)))));
            }
            if Instant::now() >= deadline {
                return Err(Outcome::new(
                    exit::FAILED,
                    "the testbed wasn't ready within its limit",
                ));
            }
            std::thread::sleep(POLL);
        };
        ready
            .check(&Expected {
                pid: self.pid,
                luid: monitor_luid,
                refresh_mhz,
                mode: "borderless",
                fps: self.fps,
                hdr_ok,
            })
            .map_err(|r| Outcome::new(r.code, r.reason))?;
        Ok(ready)
    }

    /// Checks its log's header, which it writes before the ready file: it must be this run's.
    pub(crate) fn check_log(&self, ready: &Ready) -> Result<(), Outcome> {
        let log = self
            .log()
            .ok_or(Outcome::new(exit::FAILED, "the testbed's log doesn't read"))?;
        let h = &log.header;
        let size_ok = i64::from(h.width) == i64::from(ready.client.width)
            && i64::from(h.height) == i64::from(ready.client.height);
        if h.run_tag != self.run_tag || h.hdr != ready.hdr() || h.fps != self.fps || !size_ok {
            return Err(Outcome::new(
                exit::INTERNAL,
                "the testbed's log isn't the run the harness started",
            ));
        }
        Ok(())
    }

    /// Phase 2: it settles until a second of its frames, one every `k` vblanks, is steady.
    pub(crate) fn warm_up(&mut self, k: u32) -> Result<WarmedUp, Outcome> {
        let start = Instant::now();
        let mut warm_up = WarmUp::default();
        loop {
            if self.ended().is_some() {
                return Err(self.reason_of_end().unwrap_or_else(|| {
                    Outcome::new(exit::FAILED, "the testbed ended during the warm-up")
                }));
            }
            let elapsed = start.elapsed();
            let judgement = self.log().map(|l| warmup::judge(&l, k));
            match warm_up.next(elapsed, judgement) {
                Next::Wait => std::thread::sleep(Duration::from_millis(100)),
                Next::Stop(outcome) => return Err(outcome),
                Next::NeverSteady(why) => return Ok(WarmedUp::Unsteady(why)),
                Next::Capture(s) => {
                    return Ok(WarmedUp::Steady(WarmupFacts {
                        basis: s.basis.name(),
                        frames: s.frames,
                        display_share: s.display_share,
                        median_step_hns: s.median_step_hns,
                        step_hns: s.step_hns,
                        misses: s.misses,
                    }));
                }
            }
        }
    }

    /// Whether its frames, one every `k` vblanks, were steady over the last `seconds`; `None` if
    /// its log doesn't read.
    pub(crate) fn judge_capture(&self, k: u32, seconds: u32) -> Option<Judgement> {
        self.log().map(|l| warmup::judge_capture(&l, k, seconds))
    }

    /// Whether it still runs.
    pub(crate) fn alive(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| child.ended().is_none())
    }

    /// Its log, if it reads.
    pub(crate) fn log(&self) -> Option<TestbedLog> {
        read_capped(&self.folder.join("testbed.log"), LOG_MAX)
            .and_then(|t| TestbedLog::parse(&t).ok())
    }

    /// The outcome its `e end` reason has of its own, if any (an HDR toggle): it decides
    /// whichever phase sees the testbed gone.
    pub(crate) fn reason_of_end(&self) -> Option<Outcome> {
        self.log()
            .and_then(|l| end_reason(&l))
            .and_then(|r| outcome::testbed_reason(&r))
    }

    /// Phase 4: closes its standard input, so that it ends its log, and waits until `deadline`; it
    /// is killed then. Does nothing once its end is noted.
    pub(crate) fn end_by(&mut self, deadline: Instant) {
        drop(self.stdin.take());
        let Some(mut child) = self.child.take() else {
            return;
        };
        let status = child.wait_until(deadline).or_else(|| child.kill());
        self.facts.killed |= child.killed;
        drop(child);
        self.note(status);
    }

    /// Its exit status if it has ended by itself; its end is noted then.
    fn ended(&mut self) -> Option<ExitStatus> {
        let status = self.child.as_mut()?.ended()?;
        self.note(Some(status));
        Some(status)
    }

    /// What its end was.
    fn note(&mut self, status: Option<ExitStatus>) {
        self.facts.exit_code = code(status);
        self.facts.end = self.log().and_then(|l| end_reason(&l));
        self.facts.message =
            read_capped(&self.folder.join("testbed.err"), 1 << 20).and_then(|e| last_line(&e));
    }
}

/// The log's `e end` reason, if it has one.
pub(crate) fn end_reason(log: &TestbedLog) -> Option<String> {
    log.records.iter().rev().find_map(|r| match r {
        TestbedRecord::Event(e) if e.name() == "end" => e
            .fields()
            .iter()
            .find(|(k, _)| k == "reason")
            .map(|(_, v)| v.clone()),
        _ => None,
    })
}

/// A run tag, 0 to 127, that differs from run to run.
pub(crate) fn run_tag() -> u8 {
    use std::hash::BuildHasher;
    let hash = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
    (hash & 0x7F) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_tag_fits_the_barcodes() {
        assert!(run_tag() < 128);
    }
}
