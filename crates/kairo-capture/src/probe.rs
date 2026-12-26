// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-wgc-probe.exe`'s two commands. `trace` runs kairo-core's pacer live on what WGC
//! delivers and writes each frame's times in kairo-core's trace format; `caps` prints what this
//! PC's Windows, adapters and monitors can do. Messages name no monitor and no file (CLAUDE.md).

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kairo_core::timeline::HNS_PER_SECOND;
use kairo_core::trace::TRACE_HEADER;
use kairo_display::{DISPLAYS_VERSION, DisplayTarget, Displays};
use kairo_window::platform::{now_hns, opt_out_of_power_throttling};
use serde::Serialize;
use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::System::Profile::AnalyticsInfo;

use crate::capture::{self, Properties, Received, Settings, Source, Target};
use crate::cli::{Command, Device, Pick, TraceConfig, exit};
use crate::gpu::Gpu;
use crate::interval::{Interval, rule_hns};
use crate::live::Live;
use crate::report::{End, Ended, Setup, Summary, ms};

/// How long Windows' answer about the border may take.
const CONSENT_LIMIT: Duration = Duration::from_secs(30);
/// How long the program may take beyond the seconds asked for, the consent included.
const GRACE: Duration = Duration::from_secs(60);
/// How often a run looks whether it was asked to stop.
const LOOK_EVERY_HNS: i64 = HNS_PER_SECOND / 10;
/// The version of the `caps` format.
const CAPS_VERSION: u32 = 1;

/// Why a command didn't run: an exit code and a message without paths.
#[derive(Debug)]
pub struct Stop(pub u8, pub String);

/// Runs `trace` or `caps`; returns the exit code.
pub fn run(command: &Command) -> u8 {
    let done = match command {
        Command::Trace(config) => limit(config.seconds).and_then(|()| trace(config)),
        Command::Caps => limit(0).and_then(|()| caps()),
        Command::Version | Command::Help => Ok(exit::OK),
    };
    done.unwrap_or_else(|Stop(code, message)| {
        eprintln!("kairo-wgc-probe: {message}");
        code
    })
}

/// Ends the program if it hangs. A trace it was writing has no end line then, so it can't pass.
fn limit(seconds: u32) -> Result<(), Stop> {
    let limit = Duration::from_secs(seconds.into()) + GRACE;
    let watch = std::thread::Builder::new().name("limit".to_owned());
    let watching = watch.spawn(move || {
        std::thread::sleep(limit);
        let _ = writeln!(std::io::stderr(), "kairo-wgc-probe: the time limit");
        std::process::exit(exit::DEVICE.into());
    });
    watching
        .map(|_| ())
        .map_err(|e| Stop(exit::DEVICE, format!("no time limit: {}", e.kind())))
}

fn trace(config: &TraceConfig) -> Result<u8, Stop> {
    let stop = Arc::new(AtomicBool::new(false));
    if config.stop_on_stdin_eof {
        kairo_window::stdin::watch_eof(Arc::clone(&stop));
    }
    let run = record(config, &stop, |_, _, _| ())?;
    print(&run.summary)?;
    if let End::Capture(Ended::DeviceLost(why) | Ended::Failed(why)) | End::Trace(why) = &run.end {
        eprintln!("kairo-wgc-probe: {why}");
    }
    Ok(run.end.exit(run.summary.possibly_frozen()))
}

fn print(json: &impl Serialize) -> Result<(), Stop> {
    let text = serde_json::to_string_pretty(json);
    println!("{}", text.map_err(|e| Stop(exit::DEVICE, e.to_string()))?);
    Ok(())
}

/// The trace file, if there is one.
struct TraceFile(Option<File>);

impl TraceFile {
    fn create(path: Option<&Path>) -> Result<TraceFile, Stop> {
        let make = |path| OpenOptions::new().write(true).create_new(true).open(path);
        let file = path.map(make).transpose();
        let file = file.map_err(|e| format!("can't make the trace: {}", e.kind()));
        let mut trace = TraceFile(file.map_err(|why| Stop(exit::USAGE, why))?);
        let header = trace.line(TRACE_HEADER);
        header.map_err(|why| Stop(exit::USAGE, why))?;
        Ok(trace)
    }

    /// One write per line, so a run stopped midway leaves whole lines.
    fn line(&mut self, line: impl Display) -> Result<(), String> {
        let written = match &mut self.0 {
            Some(file) => file.write_all(format!("{line}\n").as_bytes()),
            None => Ok(()),
        };
        written.map_err(|e| format!("can't write the trace: {}", e.kind()))
    }
}

/// A finished run.
pub struct Run {
    /// What ended it.
    pub end: End,
    /// What to print.
    pub summary: Summary,
    /// The live pacer, with its numbers.
    pub live: Live,
}

/// Captures as `config` says until its seconds are up, `stop` is set or the capture ends, and
/// calls `each` with every copied frame's slot and trace time.
pub fn record(
    config: &TraceConfig,
    stop: &AtomicBool,
    mut each: impl FnMut(&Source, u32, i64),
) -> Result<Run, Stop> {
    prepare();
    let (display, target) = find(&config.pick)?;
    let borderless = capture::request_borderless(CONSENT_LIMIT);
    let refresh_mhz = display.refresh.millihertz();
    let settings = Settings {
        target,
        interval_hns: match config.interval {
            Interval::Rule => Some(rule_hns(refresh_mhz, config.rate)),
            Interval::Hns(hns) => Some(hns),
            Interval::OsDefault => None,
        },
        // A game draws its own (docs/PLAN.md §2.2).
        cursor: target == Target::Monitor,
    };
    let (gpu, mut source) = open(config.device, &display, &settings)?;
    let mut trace = TraceFile::create(config.trace.as_deref())?;
    let start_hns = now_hns();
    let until_hns = start_hns + i64::from(config.seconds) * HNS_PER_SECOND;
    let mut live = Live::new(config.rate, start_hns);
    let mut take = |source: &Source, live: &mut Live, received: Received| {
        for stamp in received.replaced {
            trace.line(live.unused(stamp))?;
        }
        let Some(slot) = received.slot else {
            return trace.line(live.unused(received.stamp));
        };
        let line = live.ready(received.stamp, slot, now_hns());
        each(source, slot, line.ts_hns);
        trace.line(line)
    };
    source.start().map_err(ended)?;
    let mut end = loop {
        let now = now_hns();
        live.run_until(now);
        if stop.load(Ordering::Relaxed) {
            break End::StdinEof;
        }
        if now >= until_hns {
            break End::Seconds;
        }
        let look = until_hns.min(now + LOOK_EVERY_HNS);
        let next = live.next_due_hns().map_or(look, |due| due.min(look));
        match source.next(next, |slot| live.holds(slot)) {
            Ok(None) => {}
            Ok(Some(received)) => {
                if let Err(why) = take(&source, &mut live, received) {
                    break End::Trace(why);
                }
            }
            Err(why) => break End::Capture(why),
        }
    };
    source.stop();
    // The frame that came last is still a delivered one.
    if let Ok(Some(received)) = source.next(0, |slot| live.holds(slot))
        && let Err(why) = take(&source, &mut live, received)
    {
        end = End::Trace(why);
    }
    let last_line = live.finish(now_hns());
    if end.is_whole()
        && let Err(why) = trace.line(last_line)
    {
        end = End::Trace(why);
    }
    let shape = source.shape();
    let (default_hns, interval_hns) = source.intervals_hns();
    let setup = Setup {
        target: match target {
            Target::Monitor => "monitor",
            Target::Window(_) => "window",
        },
        device: match config.device {
            Device::Monitor => "monitor",
            Device::Software => "software",
        },
        adapter_luid: gpu.luid().to_string(),
        size: (shape.width, shape.height),
        hdr: shape.hdr,
        refresh_mhz,
        default_interval_ms: default_hns.map(ms),
        interval_ms: interval_hns.map(ms),
        borderless,
    };
    let (counts, callback) = (source.counts(), source.callback_time());
    let summary = Summary::new(&end, config.rate, &live, counts, callback, setup);
    Ok(Run { end, summary, live })
}

/// What both commands need first.
fn prepare() {
    kairo_display::make_dpi_aware();
    opt_out_of_power_throttling();
}

fn ended(why: Ended) -> Stop {
    match why {
        Ended::Closed => Stop(exit::TARGET, "the monitor or window went away".to_owned()),
        Ended::DeviceLost(why) | Ended::Failed(why) => Stop(exit::DEVICE, why),
    }
}

fn displays() -> Result<Vec<DisplayTarget>, Stop> {
    let targets = kairo_display::targets();
    targets.map_err(|_| Stop(exit::TARGET, "can't list the displays".to_owned()))
}

/// The monitor to capture, or the one the window is on.
fn find(pick: &Pick) -> Result<(DisplayTarget, Target), Stop> {
    let targets = displays()?;
    let missing = |what: &str| Stop(exit::TARGET, what.to_owned());
    match pick {
        Pick::Monitor(path) => kairo_display::find_by_path(&targets, path)
            .map(|display| (display.clone(), Target::Monitor))
            .ok_or_else(|| missing("the monitor given isn't an active display")),
        Pick::Window(hwnd) => {
            let monitor = capture::monitor_of(*hwnd);
            let mut targets = targets.into_iter();
            let display = targets.find(|t| Some(t.hmonitor) == monitor);
            display
                .map(|display| (display, Target::Window(*hwnd)))
                .ok_or_else(|| missing("the window given isn't on an active display"))
        }
    }
}

fn open(
    device: Device,
    display: &DisplayTarget,
    settings: &Settings,
) -> Result<(Gpu, Source), Stop> {
    let gpu = match device {
        Device::Monitor => Gpu::on_adapter(display.adapter_luid),
        Device::Software => Gpu::software(),
    }
    .map_err(|why| Stop(exit::DEVICE, why))?;
    let source = Source::open(&gpu, display, settings).map_err(ended)?;
    Ok((gpu, source))
}

#[derive(Serialize)]
pub(crate) struct Caps {
    kairo_wgc_caps: u32,
    os_build: String,
    wgc_supported: bool,
    wgc_properties: Properties,
    /// `MinUpdateInterval` before anything sets it.
    default_interval_ms: Option<f64>,
    borderless: &'static str,
    #[serde(flatten)]
    displays: Displays,
}

fn caps() -> Result<u8, Stop> {
    print(&read_caps()?)?;
    Ok(exit::OK)
}

pub(crate) fn read_caps() -> Result<Caps, Stop> {
    let failed = |e: windows::core::Error| Stop(exit::DEVICE, format!("Windows' answer: {e}"));
    prepare();
    let targets = displays()?;
    let first = targets.iter().find(|t| t.primary).or(targets.first());
    let first = first.ok_or_else(|| Stop(exit::TARGET, "no active display".to_owned()))?;
    let settings = Settings {
        target: Target::Monitor,
        interval_hns: None,
        cursor: true,
    };
    // The interval is Windows' own, whatever the device, and this one is always there.
    let (_, source) = open(Device::Software, first, &settings)?;
    let version = AnalyticsInfo::VersionInfo().and_then(|v| v.DeviceFamilyVersion());
    let adapters = kairo_display::adapters();
    Ok(Caps {
        kairo_wgc_caps: CAPS_VERSION,
        os_build: os_build(&version.map_err(failed)?.to_string_lossy()),
        wgc_supported: GraphicsCaptureSession::IsSupported().map_err(failed)?,
        wgc_properties: Properties::read().map_err(failed)?,
        default_interval_ms: source.intervals_hns().0.map(ms),
        borderless: capture::request_borderless(CONSENT_LIMIT),
        displays: Displays {
            kairo_displays: DISPLAYS_VERSION,
            targets,
            adapters: adapters
                .map_err(|_| Stop(exit::DEVICE, "can't list the adapters".to_owned()))?,
        },
    })
}

/// `DeviceFamilyVersion`, four 16-bit numbers in one, as `10.0.26100.1`.
fn os_build(version: &str) -> String {
    let packed: u64 = version.parse().unwrap_or(0);
    let [a, b, c, d] = [48, 32, 16, 0].map(|shift| (packed >> shift) & 0xFFFF);
    format!("{a}.{b}.{c}.{d}")
}
