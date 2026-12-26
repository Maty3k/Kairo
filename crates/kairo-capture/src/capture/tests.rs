// SPDX-License-Identifier: GPL-3.0-or-later
//! Real captures on CI's desktop (`KAIRO_CI_DESKTOP`, set by Windows CI's test step), of windows
//! whose pixels say which frame they show: pattern v1, read back out of the captured textures.
//! A hosted runner is slow and jittery, so nothing here asks for a frame rate, and every wait has
//! a limit: a hang fails in seconds. Without the variable they are skipped, so that a plain
//! `cargo test` never puts a window on the owner's screens.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use kairo_core::testbed_log::{TestbedLog, TestbedRecord};
use kairo_core::testsig::{
    self, BARS_U, CELL_U, CODE_COLS, CODE_ROWS, CodeCopy, Load, Options, Patches, Pattern, Scene,
    Size, px_centred, px_y, read_barcode,
};
use kairo_core::timeline::FrameRate;
use kairo_core::trace::{Replay, Trace, replay};
use kairo_window::platform::{self, Window};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Direct3D11on12::D3D11On12CreateDevice;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_QUEUE_DESC, D3D12CreateDevice, ID3D12CommandQueue, ID3D12Device5,
};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GdiFlush, GetDC, ReleaseDC, SetDIBitsToDevice,
};
use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

use super::*;
use crate::cli::{Device, Pick, TraceConfig, exit};
use crate::interval::{Interval, rule_hns};
use crate::probe::{self, Stop};
use crate::report::End;

/// How long one wait may take.
const LIMIT: Duration = Duration::from_secs(10);
/// How long one test may take.
const TEST_LIMIT: Duration = Duration::from_secs(60);
/// The run's tag in the barcodes.
const TAG: u8 = 42;

const OPTIONS: Options = Options {
    pattern: Pattern::Full,
    nominal_fps: 60,
    run_tag: TAG,
    load: Load::None,
    patches: Patches::Sdr,
};

/// The desktop, for one test at a time.
struct Desktop {
    display: DisplayTarget,
    _running: mpsc::Sender<()>,
    _alone: MutexGuard<'static, ()>,
}

fn desktop() -> Option<Desktop> {
    static ALONE: Mutex<()> = Mutex::new(());
    if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
        eprintln!("skipped: KAIRO_CI_DESKTOP isn't set");
        return None;
    }
    let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (running, done) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if done.recv_timeout(TEST_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a capture test hangs");
            std::process::exit(101);
        }
    });
    kairo_display::make_dpi_aware();
    let targets = kairo_display::targets().unwrap();
    let display = targets.into_iter().find(|t| t.primary).unwrap();
    Some(Desktop {
        display,
        _running: running,
        _alone: alone,
    })
}

/// A picture's pixels, as BGRA rows.
#[derive(Clone, PartialEq)]
struct Picture {
    size: Size,
    bgra: Vec<u8>,
}

impl Picture {
    /// Frame `frame` of pattern v1.
    fn of(size: Size, frame: u64) -> Picture {
        let pixels = Scene::new(size, frame, &OPTIONS).unwrap().raster_srgb();
        let bgra = |[r, g, b]: [u8; 3]| [b, g, r, 255];
        Picture {
            size,
            bgra: pixels.unwrap().into_iter().flat_map(bgra).collect(),
        }
    }

    /// The pixels of a captured texture; FP16 ones as the sRGB codes they stand for.
    fn read(gpu: &Gpu, texture: &ID3D11Texture2D) -> Picture {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes the texture's description into a local.
        unsafe { texture.GetDesc(&mut desc) };
        let copy = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging = None;
        // SAFETY: the description and the out-pointer are locals.
        unsafe {
            gpu.device()
                .CreateTexture2D(&copy, None, Some(&mut staging))
        }
        .unwrap();
        let staging = staging.unwrap();
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: two textures on one device, of the same size and format.
        unsafe { gpu.context().CopyResource(&staging, texture) };
        // SAFETY: a staging texture we may read; unmapped below.
        unsafe {
            gpu.context()
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
        }
        .unwrap();
        let hdr = desc.Format == format_of(true);
        let row = desc.Width as usize * if hdr { 8 } else { 4 };
        let mut bytes = Vec::with_capacity(row * desc.Height as usize);
        for y in 0..desc.Height as usize {
            // SAFETY: the mapped texture has `Height` rows, `RowPitch` apart, each at least `row`
            // bytes long.
            bytes.extend_from_slice(unsafe {
                let start = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                std::slice::from_raw_parts(start, row)
            });
        }
        // SAFETY: mapped above; `map` isn't used after this.
        unsafe { gpu.context().Unmap(&staging, 0) };
        Picture {
            size: Size::new(desc.Width, desc.Height).unwrap(),
            bgra: if hdr { srgb_from_fp16(&bytes) } else { bytes },
        }
    }

    fn pixel(&self, x: i64, y: i64) -> [u8; 3] {
        let at = 4 * (y as usize * self.size.width() as usize + x as usize);
        [self.bgra[at + 2], self.bgra[at + 1], self.bgra[at]]
    }

    /// The frame number one of the two barcodes names.
    fn number(&self) -> Option<u64> {
        [CodeCopy::A, CodeCopy::B].into_iter().find_map(|copy| {
            let mut cells = [[0.0; CODE_COLS]; CODE_ROWS];
            for (y, row) in (0..).zip(&mut cells) {
                for (x, cell) in (0..).zip(row) {
                    let x_u = (x - CODE_COLS as i64 / 2) * CELL_U + CELL_U / 2;
                    let y_u = copy.top_u() + y * CELL_U + CELL_U / 2;
                    let y = px_y(y_u, self.size.height());
                    *cell = self.pixel(px_centred(x_u, self.size), y)[1].into();
                }
            }
            let code = read_barcode(&cells).ok().filter(|code| code.tag == TAG)?;
            Some(code.frame24.into())
        })
    }

    /// What is wrong with it, if it isn't `want`.
    fn differs_from(&self, want: &Picture) -> String {
        let [got, wanted] = [&self.bgra, &want.bgra].map(|bgra| bgra.as_chunks::<4>().0);
        let differ = got
            .iter()
            .zip(wanted)
            .enumerate()
            .filter(|(_, (g, w))| g != w);
        let first: Vec<_> = differ.clone().take(3).collect();
        format!(
            "{}x{} (wanted {}x{}), frame {:?} (wanted {:?}), {} pixels differ, first {first:?}",
            self.size.width(),
            self.size.height(),
            want.size.width(),
            want.size.height(),
            self.number(),
            want.number(),
            differ.count()
        )
    }
}

/// scRGB half floats as BGRA8 sRGB codes.
fn srgb_from_fp16(bytes: &[u8]) -> Vec<u8> {
    let half = |lo: u8, hi: u8| {
        let bits = u16::from_le_bytes([lo, hi]);
        let (exponent, fraction) = (i32::from(bits >> 10 & 31), f64::from(bits & 1023) / 1024.0);
        let size = match exponent {
            0 => fraction * 2_f64.powi(-14),
            _ => (1.0 + fraction) * 2_f64.powi(exponent - 15),
        };
        if bits >> 15 == 1 { -size } else { size }
    };
    let code = |v: f64| (testsig::srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    let mut bgra = Vec::with_capacity(bytes.len() / 2);
    for p in bytes.as_chunks::<8>().0 {
        let [r, g, b] = [0, 2, 4].map(|at| code(half(p[at], p[at + 1])));
        bgra.extend_from_slice(&[b, g, r, 255]);
    }
    bgra
}

/// A window that shows the frames it is told to.
struct Painted {
    window: Window,
    size: Size,
    screen_width: u32,
}

impl Painted {
    fn new(desktop: &DisplayTarget, width: u32, height: u32) -> Painted {
        let (class, title) = ("KairoCaptureTest", "Kairo capture test");
        let (left, top) = (desktop.rect.left, desktop.rect.top);
        let frame = platform::Frame::Popup;
        let (w, h) = (width as i32, height as i32);
        let window = Window::create(class, title, frame, left, top, w, h).unwrap();
        window.show(false);
        assert!(window.keep_on_top());
        Painted {
            window,
            size: Size::new(width, height).unwrap(),
            screen_width: desktop.rect.width(),
        }
    }

    fn target(&self) -> Target {
        Target::Window(self.window.hwnd())
    }

    fn hwnd(&self) -> HWND {
        HWND(self.window.hwnd() as *mut _)
    }

    fn resize(&mut self, width: u32, height: u32) {
        let (left, top, _, _) = self.window.client_rect();
        let (w, h, flags) = (width as i32, height as i32, SWP_NOZORDER | SWP_NOACTIVATE);
        // SAFETY: resizes this test's own window.
        unsafe { SetWindowPos(self.hwnd(), None, left, top, w, h, flags) }.unwrap();
        self.size = Size::new(width, height).unwrap();
    }

    /// Shows frame `frame`, and returns the picture it should give. What lies beyond the screen's
    /// edge is empty, since GDI may not paint there.
    fn paint(&self, frame: u64) -> Picture {
        self.window.pump();
        let mut picture = Picture::of(self.size, frame);
        let (width, height) = (self.size.width(), self.size.height());
        for row in picture.bgra.chunks_exact_mut(4 * width as usize) {
            let beyond = row.iter_mut().skip(4 * self.screen_width as usize);
            beyond.for_each(|byte| *byte = 0);
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative: the first row is the top one.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: this test's own window, on the thread that made it; released below.
        let dc = unsafe { GetDC(Some(self.hwnd())) };
        let bits = picture.bgra.as_ptr().cast();
        // SAFETY: `bits` holds `height` rows of `width` 32-bit pixels, as `info` says.
        let rows = unsafe {
            SetDIBitsToDevice(
                dc,
                0,
                0,
                width,
                height,
                0,
                0,
                0,
                height,
                bits,
                &info,
                DIB_RGB_COLORS,
            )
        };
        assert_eq!(rows, height as i32);
        // SAFETY: gives back the device context from above, then sends what was drawn.
        let _ = unsafe { (ReleaseDC(Some(self.hwnd()), dc), GdiFlush()) };
        picture
    }
}

/// A capture whose pictures are read back. Their times and numbers must only go up.
struct Reader {
    gpu: Gpu,
    source: Source,
    held: Option<u32>,
    last_ts: i64,
    last_number: u64,
}

impl Reader {
    fn start(gpu: Gpu, display: &DisplayTarget, target: Target) -> Reader {
        let mut source = open(&gpu, display, target).unwrap();
        source.start().unwrap();
        Reader {
            gpu,
            source,
            held: None,
            last_ts: i64::MIN,
            last_number: 0,
        }
    }

    /// The next picture, if one comes in the next 100 ms.
    fn next(&mut self) -> Result<Option<Picture>, Ended> {
        let until = now_hns() + HNS_PER_SECOND / 10;
        let received = self.source.next(until, |slot| Some(slot) == self.held)?;
        let Some((stamp, slot)) = received.and_then(|r| Some((r.stamp, r.slot?))) else {
            return Ok(None);
        };
        assert_ne!(
            self.held.replace(slot),
            Some(slot),
            "a held slot was written"
        );
        assert!(
            stamp.ts_hns > self.last_ts,
            "a timestamp went back or stood still"
        );
        self.last_ts = stamp.ts_hns;
        let picture = Picture::read(&self.gpu, self.source.texture(slot).unwrap());
        if let Some(number) = picture.number() {
            assert!(
                number >= self.last_number,
                "{number} after {}",
                self.last_number
            );
            self.last_number = number;
        }
        Ok(Some(picture))
    }

    /// Waits for exactly `want`, not just for its number.
    fn wait_for(&mut self, want: &Picture) {
        let began = Instant::now();
        let mut last = "none came".to_owned();
        while began.elapsed() < LIMIT {
            match self.next().unwrap() {
                Some(got) if got == *want => return,
                Some(got) => last = got.differs_from(want),
                None => {}
            }
        }
        panic!("the picture painted last never came; the last to come: {last}");
    }

    /// Waits for the capture's end.
    fn wait_for_end(&mut self) -> Ended {
        let began = Instant::now();
        while began.elapsed() < LIMIT {
            if let Err(ended) = self.next() {
                return ended;
            }
        }
        panic!("the capture never ended");
    }
}

fn open(gpu: &Gpu, display: &DisplayTarget, target: Target) -> Result<Source, Ended> {
    let rule = rule_hns(display.refresh.millihertz(), FrameRate::Fps60);
    let settings = Settings {
        target,
        interval_hns: Some(rule),
        cursor: false,
    };
    Source::open(gpu, display, &settings)
}

/// Each picture is painted once the last one has come back exactly, so a frame that is late,
/// stale, cut off or in the wrong colours fails, and so does one that is never delivered.
#[test]
fn every_picture_comes_back_exactly_and_in_order() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let window = Painted::new(display, 640, 360);
    let mut reader = Reader::start(Gpu::software().unwrap(), display, window.target());
    for frame in 1..=60 {
        reader.wait_for(&window.paint(frame));
    }
    let counts = reader.source.counts();
    assert!(counts.copied >= 60 && counts.resizes == 0, "{counts:?}");
    let callback = reader.source.callback_time();
    assert!(
        callback.calls >= 60 && callback.max_hns < HNS_PER_SECOND,
        "{callback:?}"
    );
    eprintln!(
        "{counts:?} {callback:?} {:?}",
        reader.source.intervals_hns()
    );
}

/// Painted once at each size, as an app that draws only when something changes. No frame is lost
/// until the window is larger than the monitor, which WGC's pool is as large as.
#[test]
fn a_resized_window_comes_back_at_its_new_size() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let mut window = Painted::new(display, 640, 360);
    let mut reader = Reader::start(Gpu::software().unwrap(), display, window.target());
    reader.wait_for(&window.paint(1));
    let mut resize = |frame, width, height| {
        window.resize(width, height);
        reader.wait_for(&window.paint(frame));
        let shape = reader.source.shape();
        assert_eq!((shape.width, shape.height), (width, height));
        reader.source.counts()
    };
    for (frame, (width, height)) in (2..).zip([(800, 450), (480, 270), (640, 400)]) {
        let counts = resize(frame, width, height);
        assert_eq!((counts.resizes, counts.unusable), (frame - 1, 0));
    }
    resize(5, display.rect.width() + 76, 500);
    let counts = resize(6, 640, 360);
    assert!(counts.resizes >= 5 && counts.unusable >= 1, "{counts:?}");
    eprintln!("{counts:?}");
}

/// What an HDR switch does to a running capture, as far as an SDR screen can show it: FP16
/// frames of the same picture, and back.
#[test]
fn hdr_switched_on_and_off_changes_the_frames_format() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let window = Painted::new(display, 640, 360);
    let mut reader = Reader::start(Gpu::software().unwrap(), display, window.target());
    reader.wait_for(&window.paint(1));
    for (frame, hdr) in [(2, true), (3, false)] {
        reader.source.set_hdr(hdr).unwrap();
        reader.wait_for(&window.paint(frame));
        let texture = reader.source.texture(reader.held.unwrap()).unwrap();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes the texture's description into a local.
        unsafe { texture.GetDesc(&mut desc) };
        assert_eq!(desc.Format, format_of(hdr));
    }
    assert_eq!(reader.source.counts().hdr_changes, 2);
    // Once stopped, a change doesn't start it again.
    reader.source.stop();
    reader.source.set_hdr(true).unwrap();
    while reader.next().unwrap().is_some() {}
    window.paint(4);
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn a_closed_window_ends_the_capture() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let window = Painted::new(display, 640, 360);
    let mut reader = Reader::start(Gpu::software().unwrap(), display, window.target());
    reader.wait_for(&window.paint(1));
    drop(window);
    assert_eq!(reader.wait_for_end(), Ended::Closed);
    assert_eq!(reader.wait_for_end(), Ended::Closed, "for good");
    // No runner can lose its monitor: only that a monitor is found to be there, or not.
    assert!(!gone(display.hmonitor, Target::Monitor) && gone(1, Target::Monitor));
}

/// D3D11 has no call that loses a device, but D3D12 has, and D3D11 can run on a D3D12 device.
#[test]
fn a_lost_device_ends_the_capture() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let factory = kairo_window::gpu::new_factory().unwrap();
    // SAFETY: the software adapter's description; it always exists.
    let warp: IDXGIAdapter = unsafe { factory.EnumWarpAdapter() }.unwrap();
    let mut device12: Option<ID3D12Device5> = None;
    // SAFETY: an out-pointer to a local.
    unsafe { D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device12) }.unwrap();
    let device12 = device12.unwrap();
    let desc = D3D12_COMMAND_QUEUE_DESC::default();
    // SAFETY: the description is a local.
    let queue: ID3D12CommandQueue = unsafe { device12.CreateCommandQueue(&desc) }.unwrap();
    let (mut device, mut context) = (None, None);
    // SAFETY: our own device and its queue; out-pointers to locals.
    unsafe {
        D3D11On12CreateDevice(
            &device12,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            Some(&[Some(queue.cast().unwrap())]),
            0,
            Some(&mut device),
            Some(&mut context),
            None,
        )
    }
    .unwrap();
    let gpu = Gpu::protected((device.unwrap(), context.unwrap().cast().unwrap())).unwrap();
    let window = Painted::new(display, 640, 360);
    let mut reader = Reader::start(gpu, display, window.target());
    reader.wait_for(&window.paint(1));
    // SAFETY: marks our own device as lost.
    unsafe { device12.RemoveDevice() };
    let ended = reader.wait_for_end();
    assert!(matches!(ended, Ended::DeviceLost(_)), "{ended:?}");
    eprintln!("{ended:?}");
}

/// Every stage of a start, each on a new thread, as an engine that restarts its capture does.
#[test]
fn stopping_at_any_point_leaves_nothing_behind() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let window = Painted::new(display, 640, 360);
    let target = window.target();
    let mut frame = 0;
    for round in 0..40 {
        std::thread::scope(|scope| {
            let stopping = scope.spawn(|| {
                let gpu = Gpu::software().unwrap();
                let mut source = open(&gpu, display, target).unwrap();
                if round % 4 == 0 {
                    return;
                }
                source.start().unwrap();
                if round % 4 > 1 {
                    let until = now_hns() + HNS_PER_SECOND / 50;
                    while source.next(until, |_| false).unwrap().is_some() {}
                }
                if round % 4 > 2 {
                    source.stop();
                    while source.next(0, |_| false).unwrap().is_some() {}
                    assert_eq!(source.next(until_soon(), |_| false), Ok(None));
                }
            });
            while !stopping.is_finished() {
                frame += 1;
                window.paint(frame);
            }
            stopping.join().unwrap();
        });
    }
    let mut reader = Reader::start(Gpu::software().unwrap(), display, target);
    reader.wait_for(&window.paint(frame + 1));
}

fn until_soon() -> i64 {
    now_hns() + HNS_PER_SECOND / 20
}

/// Failures before, in the middle of and after the session's making.
#[test]
fn a_start_that_fails_says_why_and_stops_cleanly() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let gpu = Gpu::software().unwrap();
    let window = Painted::new(display, 640, 360);
    let gone = {
        let gone = Painted::new(display, 64, 64);
        gone.target()
    };
    let ended = open(&gpu, display, gone).err();
    eprintln!("{ended:?}");
    assert!(matches!(ended, Some(Ended::Failed(why)) if why.starts_with("the capture item: ")));
    let settings = Settings {
        target: window.target(),
        interval_hns: Some(-1),
        cursor: false,
    };
    let below = Source::open(&gpu, display, &settings).map(|source| source.intervals_hns());
    eprintln!("an interval below 0: {below:?}");
    let mut reader = Reader::start(gpu, display, window.target());
    reader.wait_for(&window.paint(1));
}

/// A folder that goes away with the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let folder = format!("kairo-capture-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        std::fs::create_dir(&folder).unwrap();
        Folder(folder)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(pick: Pick, seconds: u32, trace: PathBuf) -> TraceConfig {
    TraceConfig {
        pick,
        seconds,
        rate: FrameRate::Fps60,
        interval: Interval::Rule,
        device: Device::Software,
        trace: Some(trace),
        stop_on_stdin_eof: false,
    }
}

/// The trace's text parses, and its replay gives the live pacer's numbers.
fn whole_trace(run: &probe::Run, path: &PathBuf) -> Trace {
    let text = std::fs::read_to_string(path).unwrap();
    let trace = Trace::parse(&text).unwrap();
    assert_eq!(trace.to_text(), text);
    let replayed = replay(&trace, FrameRate::Fps60, run.live.phase_hns());
    assert_eq!(replayed, Replay::Whole(run.live.numbers().clone()));
    trace
}

/// A runner's adapters have no video support, so what there is to see is that asking for the
/// monitor's device never gives another one.
#[test]
fn the_monitors_device_is_on_its_adapter_or_there_is_none() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    match Gpu::on_adapter(display.adapter_luid) {
        Ok(gpu) => assert_eq!(gpu.luid(), display.adapter_luid),
        Err(why) => eprintln!("{why}"),
    }
}

/// The program's own run, against this repo's testbed.
#[test]
fn a_trace_of_the_testbed_names_its_frames_and_replays_to_the_live_numbers() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let folder = Folder::new("testbed");
    let (log, ready) = (folder.file("testbed.txt"), folder.file("ready.json"));
    let args = [
        "--monitor",
        &display.device_path,
        "--topmost",
        "--pace",
        "timer",
        "--fps",
        "60",
        "--seconds",
        "7",
        "--load",
        "none",
        "--beep",
        "off",
        "--run-tag",
        "42",
        "--log",
        log.to_str().unwrap(),
        "--ready",
        ready.to_str().unwrap(),
    ];
    let args = args.map(str::to_owned);
    let Ok(kairo_testbed::cli::Command::Run(testbed)) = kairo_testbed::cli::parse(&args) else {
        panic!("the testbed's command line changed");
    };
    // Asked once for the process, before the testbed's 7 s begin.
    request_borderless(LIMIT);
    let testbed = std::thread::spawn(move || kairo_testbed::run::run(&testbed));
    let began = Instant::now();
    while !ready.exists() {
        assert!(
            began.elapsed() < LIMIT && !testbed.is_finished(),
            "no testbed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = folder.file("t.trace");
    let monitor = Pick::Monitor(display.device_path.clone());
    let config = config(monitor, 3, path.clone());
    let mut seen = Vec::new();
    let mut samples = Vec::new();
    let run = probe::record(&config, &AtomicBool::new(false), |source, slot, ts_hns| {
        let picture = Picture::read(source.gpu(), source.texture(slot).unwrap());
        let number = picture.number();
        seen.push((ts_hns, number));
        if seen.len() % 16 == 1 {
            samples.push(picture);
        }
    });
    let run = run.unwrap();
    assert_eq!(testbed.join().unwrap(), 0);
    eprintln!("{}", serde_json::to_string(&run.summary).unwrap());
    assert_eq!(
        (&run.end, run.end.exit(run.summary.possibly_frozen())),
        (&End::Seconds, 0)
    );

    // Every picture names a frame, and the frames and their times only go up.
    assert!(seen.len() >= 10, "{} frames in 3 s", seen.len());
    let numbers: Vec<u64> = seen
        .iter()
        .map(|(ts, n)| n.unwrap_or_else(|| panic!("{ts}")))
        .collect();
    assert!(numbers.is_sorted(), "{numbers:?}");
    assert!(numbers.last() > numbers.first());
    assert!(seen.is_sorted_by(|a, b| a.0 < b.0), "{seen:?}");

    // The colours are the pattern's.
    for picture in &samples {
        let want = Picture::of(picture.size, picture.number().unwrap());
        let row = 4 * picture.size.width() as usize;
        let [top, bottom] = [BARS_U.0, BARS_U.1].map(|u| px_y(u, picture.size.height()) as usize);
        let bars = top * row..bottom * row;
        assert!(
            picture.bgra[bars.clone()] == want.bgra[bars],
            "{}",
            picture.differs_from(&want)
        );
    }

    // The trace is whole and replays to the live numbers.
    let trace = whole_trace(&run, &path);
    let ready = trace.frames().iter().filter(|f| f.ready_hns.is_some());
    assert!(ready.map(|f| f.ts_hns).eq(seen.iter().map(|(ts, _)| *ts)));

    // No picture is older than the time the testbed drew it for.
    let log = TestbedLog::parse(&std::fs::read_to_string(&log).unwrap()).unwrap();
    let start_hns = run.live.start_hns() - run.live.phase_hns();
    let drawn = |number: u64| {
        log.records.iter().find_map(|record| match record {
            TestbedRecord::Frame(f) if f.frame == number => Some(f.target_hns),
            _ => None,
        })
    };
    for (&(ts_hns, _), &number) in seen.iter().zip(&numbers) {
        let (shown, drawn) = (start_hns + ts_hns, drawn(number).unwrap());
        assert!(
            shown >= drawn,
            "frame {number} shown {} hns early",
            drawn - shown
        );
    }
}

/// A window on a thread of its own, painted again and again until the sender is dropped, and then
/// closed.
fn animated(display: &DisplayTarget) -> (Pick, mpsc::Sender<()>, JoinHandle<()>) {
    let (sender, hwnd) = mpsc::channel();
    let (open, closed) = mpsc::channel();
    let display = display.clone();
    let thread = std::thread::spawn(move || {
        let window = Painted::new(&display, 320, 180);
        sender.send(window.window.hwnd()).unwrap();
        let mut frame = 0;
        while closed.recv_timeout(Duration::from_millis(30)) == Err(RecvTimeoutError::Timeout) {
            frame += 1;
            window.paint(frame);
        }
    });
    let window = Pick::Window(hwnd.recv_timeout(LIMIT).unwrap());
    (window, open, thread)
}

#[test]
fn a_window_closed_during_a_trace_ends_it_with_a_whole_trace() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let folder = Folder::new("closed");
    let path = folder.file("t.trace");
    let (window, open, thread) = animated(display);
    let (mut open, mut frames) = (Some(open), 0);
    let run = probe::record(
        &config(window, 30, path.clone()),
        &AtomicBool::new(false),
        |_, _, _| {
            frames += 1;
            open = open.take().filter(|_| frames < 5);
        },
    );
    let run = run.unwrap();
    thread.join().unwrap();
    assert_eq!(run.end, End::Capture(Ended::Closed));
    assert_eq!(run.end.exit(false), exit::TARGET);
    whole_trace(&run, &path);
}

/// As `--stop-on-stdin-eof` ends it.
#[test]
fn a_trace_told_to_stop_is_whole() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let folder = Folder::new("stopped");
    let path = folder.file("t.trace");
    let (window, open, thread) = animated(display);
    let (stop, mut frames) = (AtomicBool::new(false), 0);
    let run = probe::record(&config(window, 30, path.clone()), &stop, |_, _, _| {
        frames += 1;
        stop.store(frames >= 5, Ordering::Relaxed);
    });
    let run = run.unwrap();
    drop(open);
    thread.join().unwrap();
    assert_eq!(run.end, End::StdinEof);
    assert_eq!(run.end.exit(run.summary.possibly_frozen()), exit::OK);
    whole_trace(&run, &path);
}

#[test]
fn a_window_that_stops_changing_is_never_called_healthy() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let folder = Folder::new("frozen");
    let path = folder.file("t.trace");
    let window = Painted::new(display, 320, 180);
    window.paint(1);
    let pick = Pick::Window(window.window.hwnd());
    let run = probe::record(
        &config(pick, 4, path.clone()),
        &AtomicBool::new(false),
        |_, _, _| (),
    );
    let run = run.unwrap();
    eprintln!("{}", serde_json::to_string(&run.summary).unwrap());
    assert_eq!(run.end, End::Seconds);
    assert!(run.summary.possibly_frozen());
    assert_eq!(run.end.exit(true), exit::FROZEN);
    whole_trace(&run, &path);
}

#[test]
fn what_a_trace_cant_start_with() {
    let Some(Desktop { display, .. }) = &desktop() else {
        return;
    };
    let folder = Folder::new("refused");
    let path = folder.file("t.trace");
    std::fs::write(&path, "mine").unwrap();
    let refused = |pick| {
        let run = probe::record(
            &config(pick, 1, path.clone()),
            &AtomicBool::new(false),
            |_, _, _| (),
        );
        let Stop(code, message) = run.err().unwrap();
        assert!(
            !message.contains("refused") && !message.contains("DISPLAY"),
            "{message}"
        );
        code
    };
    let monitor = Pick::Monitor(display.device_path.clone());
    assert_eq!(refused(monitor), exit::USAGE, "the file exists");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    assert_eq!(
        refused(Pick::Monitor(r"\\?\DISPLAY#NONE".to_owned())),
        exit::TARGET
    );
    assert_eq!(refused(Pick::Window(1)), exit::TARGET);
}

/// `caps` says what it should, and names neither the PC nor its user.
#[test]
fn caps_names_neither_the_pc_nor_the_user() {
    let Some(_desktop) = &desktop() else {
        return;
    };
    let caps = probe::read_caps().unwrap();
    let caps = serde_json::to_value(&caps).unwrap();
    eprintln!("{caps:#}");
    assert_eq!(caps["kairo_wgc_caps"], 1);
    assert!(caps["os_build"].as_str().unwrap().starts_with("10.0."));
    assert_eq!(caps["wgc_supported"], true);
    assert!(caps["targets"][0]["refresh"].is_object() && caps["adapters"][0].is_object());
    let has_interval = caps["wgc_properties"]["min_update_interval"]
        .as_bool()
        .unwrap();
    assert_eq!(caps["default_interval_ms"].is_number(), has_interval);
    let text = caps.to_string().to_lowercase();
    for name in ["COMPUTERNAME", "USERNAME"] {
        let name = std::env::var(name).unwrap().to_lowercase();
        assert!(!text.contains(&name));
    }
}
