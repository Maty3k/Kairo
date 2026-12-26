// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows.Graphics.Capture on a monitor or a window (docs/research/08-capture-rust.md §3–4;
//! docs/research/15-implementation-cookbook.md §2.1–2.4).
//!
//! WGC calls `FrameArrived` on a thread of its own, which stamps the frame, swaps it into the
//! mailbox and sets an event. The thread that owns the [`Source`] waits for that event or for a
//! time, such as the next output tick, and copies the frame into a texture of its own; the frame
//! goes back to WGC at once, since a frame that is held starves WGC. A target that is gone, a lost
//! device and a monitor that turns HDR on or off are looked for inside [`Source::next`], so a
//! caller can't forget them.
//!
//! WGC's pool is as large as the monitor, and only the part with content is copied, so a window
//! can change its size without a lost frame. Its `Recreate` isn't used: it sends nothing until the
//! picture changes again, so a window that stands still after it would never be seen. A new
//! session always sends the picture as it is. Both were measured on CI's runner
//! (docs/research/15-implementation-cookbook.md §2.4).

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use kairo_core::timeline::HNS_PER_SECOND;
use kairo_display::DisplayTarget;
use kairo_window::gpu::HdrWatch;
use kairo_window::platform::now_hns;
use serde::Serialize;
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus;
use windows::Win32::Foundation::{E_INVALIDARG, HANDLE, HWND, WAIT_FAILED};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent,
    SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::{HRESULT, HSTRING, IInspectable, Interface, PCWSTR, h};

use crate::gpu::{Gpu, format_of, step};
use crate::mailbox::{Mailbox, Stamp, Taken};
use crate::report::{CallbackTime, Counts, Ended};
use crate::slots::{Shape, Slots};

/// WGC's buffers: with one, it couldn't draw a frame while the last one is being copied.
const BUFFERS: i32 = 2;
/// How often the device and the monitor's HDR state are looked at.
const CHECK_EVERY_HNS: i64 = HNS_PER_SECOND;

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The whole monitor.
    Monitor,
    /// The window with this handle.
    Window(isize),
}

/// How to capture it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// The monitor or a window on it.
    pub target: Target,
    /// `MinUpdateInterval` in 100 ns; `None` leaves Windows' own default.
    pub interval_hns: Option<i64>,
    /// Whether the cursor is drawn into the picture.
    pub cursor: bool,
}

/// One frame WGC delivered, and those it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// Frames this one replaced before they were taken, oldest first.
    pub replaced: Vec<Stamp>,
    /// This frame's times.
    pub stamp: Stamp,
    /// The slot it was copied into ([`Source::texture`]); `None` if it had no picture to use.
    pub slot: Option<u32>,
}

/// A capture. Dropping it stops the callbacks, closes the session and gives every frame back.
pub struct Source {
    session: Session,
    gpu: Gpu,
    device: IDirect3DDevice,
    item: GraphicsCaptureItem,
    hmonitor: isize,
    settings: Settings,
    hdr_watch: HdrWatch,
    slots: Slots<ID3D11Texture2D>,
    /// The last picture's shape; the session's pool may be larger.
    shape: Shape,
    counts: Counts,
    /// Frames an earlier session left behind.
    left: Vec<Stamp>,
    next_check_hns: i64,
    ended: Option<Ended>,
}

impl Source {
    /// Makes a capture that hasn't started, of the monitor `display` or a window on it.
    pub fn open(gpu: &Gpu, display: &DisplayTarget, settings: &Settings) -> Result<Source, Ended> {
        Source::make(gpu, display, settings).map_err(|why| gpu.ended(why))
    }

    fn make(gpu: &Gpu, display: &DisplayTarget, settings: &Settings) -> Result<Source, String> {
        keep_mta()?;
        // Made before the HDR state is read: a switch after that makes it stale.
        let hdr_watch =
            HdrWatch::new(display.adapter_luid, display.hmonitor).ok_or("no DXGI factory")?;
        let dxgi: IDXGIDevice = step("the DXGI device", gpu.device().cast())?;
        // SAFETY: wraps our own device, which the wrapper keeps alive.
        let device = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) };
        let device: IDirect3DDevice = step("the WinRT device", device.and_then(|d| d.cast()))?;
        let item = step("the capture item", item(display.hmonitor, settings.target))?;
        let size = step("the item's size", item.Size())?;
        let shape = Shape {
            width: size.Width.max(1) as u32,
            height: size.Height.max(1) as u32,
            hdr: hdr_watch.hdr(),
        };
        let pool = Shape {
            width: shape.width.max(display.rect.width()),
            height: shape.height.max(display.rect.height()),
            ..shape
        };
        let session = Session::open(&device, &item, pool, settings, CallbackTime::default())?;
        Ok(Source {
            session,
            gpu: gpu.clone(),
            device,
            item,
            hmonitor: display.hmonitor,
            settings: *settings,
            hdr_watch,
            slots: Slots::default(),
            shape,
            counts: Counts::default(),
            left: Vec::new(),
            next_check_hns: 0,
            ended: None,
        })
    }

    /// Starts the capture.
    pub fn start(&mut self) -> Result<(), Ended> {
        self.session.start().map_err(|why| self.gpu.ended(why))
    }

    /// Waits for the next frame until QPC time `until_hns`; `None` if none came. The frame is
    /// copied into a slot `held` doesn't name. An error is the capture's end, told after the last
    /// frame and by every call from then on.
    pub fn next(
        &mut self,
        until_hns: i64,
        held: impl Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        if let Some(ended) = &self.ended {
            return Err(ended.clone());
        }
        let next = self.wait(until_hns, held);
        self.ended = next.as_ref().err().cloned();
        next
    }

    fn wait(
        &mut self,
        until_hns: i64,
        held: impl Fn(u32) -> bool,
    ) -> Result<Option<Received>, Ended> {
        loop {
            let now = now_hns();
            if now >= self.next_check_hns {
                self.next_check_hns = now + CHECK_EVERY_HNS;
                self.check()?;
            }
            // Asked before the mailbox is looked in, so that no frame from before is left there.
            let gone = gone(self.hmonitor, self.settings.target);
            let shared = &self.session.shared;
            if let Some(taken) = shared.mailbox.take() {
                return self.receive(taken, held).map(Some);
            }
            let error = HRESULT(shared.error.load(Ordering::Acquire));
            if error.is_err() {
                let why = format!("the next frame: {}", error.message());
                return Err(self.gpu.ended(why));
            }
            if gone {
                return Err(Ended::Closed);
            }
            if now >= until_hns {
                return Ok(None);
            }
            let woke = shared.wake.wait(until_hns.min(self.next_check_hns));
            step("the wait for a frame", woke).map_err(|why| self.gpu.ended(why))?;
        }
    }

    /// Takes no more frames from WGC. [`Source::next`] still gives the one that came last.
    pub fn stop(&mut self) {
        self.session.shared.mailbox.close();
    }

    /// The device its textures are on.
    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// The texture of a slot [`Source::next`] gave, for as long as every later call is told that
    /// the slot is held.
    pub fn texture(&self, slot: u32) -> Option<&ID3D11Texture2D> {
        self.slots.get(slot)
    }

    /// The last picture's size and format.
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// What came so far.
    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// How long the callback took so far.
    pub fn callback_time(&self) -> CallbackTime {
        self.session.shared.callback_time()
    }

    /// `MinUpdateInterval` before it was set and as read back after; `None` where Windows
    /// doesn't have it (before 24H2).
    pub fn intervals_hns(&self) -> (Option<i64>, Option<i64>) {
        self.session.intervals_hns
    }

    /// What WGC itself doesn't tell: a lost device, which can just stop the frames, and HDR
    /// switched on or off, which leaves the pool in the old format.
    fn check(&mut self) -> Result<(), Ended> {
        if let Some(reason) = self.gpu.lost() {
            return Err(Ended::DeviceLost(reason));
        }
        match self.hdr_watch.changed() {
            Some(hdr) if hdr != self.session.pool_shape.hdr => self.set_hdr(hdr),
            _ => Ok(()),
        }
    }

    fn set_hdr(&mut self, hdr: bool) -> Result<(), Ended> {
        self.counts.hdr_changes += 1;
        let pool = self.session.pool_shape;
        self.restart(Shape { hdr, ..pool })
            .map_err(|why| self.gpu.ended(why))
    }

    /// Goes on in a new session, with a pool of another shape, unless the capture was stopped.
    fn restart(&mut self, pool: Shape) -> Result<(), String> {
        let mailbox = &self.session.shared.mailbox;
        if !mailbox.close() {
            return Ok(());
        }
        if let Some(taken) = mailbox.take() {
            self.left.extend(taken.replaced);
            self.left.push(taken.stamp);
        }
        let so_far = self.callback_time();
        self.session = Session::open(&self.device, &self.item, pool, &self.settings, so_far)?;
        self.session.start()
    }

    fn receive(
        &mut self,
        taken: Taken<Frame>,
        held: impl Fn(u32) -> bool,
    ) -> Result<Received, Ended> {
        let mut replaced = std::mem::take(&mut self.left);
        replaced.extend(taken.replaced);
        let copied = self.copy(taken.frame, held);
        let slot = copied.map_err(|why| self.gpu.ended(why))?;
        // A copy on a lost device does nothing and doesn't say so.
        if let Some(reason) = self.gpu.lost() {
            return Err(Ended::DeviceLost(reason));
        }
        self.counts.replaced += replaced.len() as u64;
        match slot {
            Some(_) => self.counts.copied += 1,
            None => self.counts.unusable += 1,
        }
        Ok(Received {
            replaced,
            stamp: taken.stamp,
            slot,
        })
    }

    /// Copies the frame's picture and gives the frame back to WGC.
    fn copy(&mut self, frame: Frame, held: impl Fn(u32) -> bool) -> Result<Option<u32>, String> {
        let content = step("the frame's size", frame.0.ContentSize())?;
        let (width, height) = (content.Width.max(0) as u32, content.Height.max(0) as u32);
        let pool = self.session.pool_shape;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        if width > pool.width || height > pool.height {
            // The picture is cut off at the pool's size.
            drop(frame);
            self.restart(Shape {
                width: width.max(pool.width),
                height: height.max(pool.height),
                ..pool
            })?;
            return Ok(None);
        }
        let surface = frame.0.Surface().and_then(|s| s.cast());
        let surface: IDirect3DDxgiInterfaceAccess = step("the frame's surface", surface)?;
        // SAFETY: asks the frame's surface for the texture it is.
        let texture = unsafe { surface.GetInterface::<ID3D11Texture2D>() };
        let texture = step("the frame's texture", texture)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes the texture's description into a local.
        unsafe { texture.GetDesc(&mut desc) };
        let (size, format) = ((pool.width, pool.height), format_of(pool.hdr));
        if ((desc.Width, desc.Height), desc.Format) != (size, format) {
            return Ok(None);
        }
        if (width, height) != (self.shape.width, self.shape.height) {
            self.counts.resizes += 1;
        }
        self.shape = Shape {
            width,
            height,
            hdr: pool.hdr,
        };
        let gpu = &self.gpu;
        let (slot, ours) = self
            .slots
            .free(self.shape, held, |shape| gpu.texture(shape))?;
        let picture = D3D11_BOX {
            right: width,
            bottom: height,
            back: 1,
            ..Default::default()
        };
        // SAFETY: two textures on this device, of the same format; `ours` has the size of the box,
        // which lies inside `texture`.
        unsafe {
            gpu.context()
                .CopySubresourceRegion(ours, 0, 0, 0, 0, &texture, 0, Some(&picture))
        };
        Ok(Some(slot))
    }
}

/// WGC's own objects, for a pool of one shape. Dropping them, at any point after the pool was
/// made, stops the callbacks, closes the session and gives every frame back.
struct Session {
    pool: Direct3D11CaptureFramePool,
    pool_shape: Shape,
    session: Option<GraphicsCaptureSession>,
    on_frame: Option<i64>,
    shared: Arc<Shared>,
    /// [`Source::intervals_hns`].
    intervals_hns: (Option<i64>, Option<i64>),
}

impl Session {
    fn open(
        device: &IDirect3DDevice,
        item: &GraphicsCaptureItem,
        pool_shape: Shape,
        settings: &Settings,
        so_far: CallbackTime,
    ) -> Result<Session, String> {
        let shared = Arc::new(Shared {
            mailbox: Mailbox::default(),
            wake: step("the event and the timer", Wake::new())?,
            error: AtomicI32::new(0),
            calls: AtomicU64::new(so_far.calls),
            total_hns: AtomicI64::new(so_far.total_hns),
            max_hns: AtomicI64::new(so_far.max_hns),
        });
        // The two format enumerations share their numbers.
        let format = DirectXPixelFormat(format_of(pool_shape.hdr).0);
        let size = SizeInt32 {
            Width: pool_shape.width as i32,
            Height: pool_shape.height as i32,
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(device, format, BUFFERS, size);
        let mut made = Session {
            pool: step("the frame pool", pool)?,
            pool_shape,
            session: None,
            on_frame: None,
            shared,
            intervals_hns: (None, None),
        };
        // From here on, an error drops `made`, which closes what there is.
        let session = step("the session", made.pool.CreateCaptureSession(item))?;
        made.intervals_hns = set(made.session.insert(session), settings)?;
        let shared = Arc::clone(&made.shared);
        let on_frame =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                if let Some(pool) = pool.as_ref() {
                    shared.arrived(pool);
                }
                Ok(())
            });
        made.on_frame = Some(step("FrameArrived", made.pool.FrameArrived(&on_frame))?);
        Ok(made)
    }

    fn start(&self) -> Result<(), String> {
        let started = self
            .session
            .as_ref()
            .map(GraphicsCaptureSession::StartCapture);
        step("the start", started.unwrap_or(Ok(())))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // First, so that a callback still running gives its frame straight back.
        self.shared.mailbox.close();
        if let Some(token) = self.on_frame {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.pool.Close();
        if let Some(session) = &self.session {
            let _ = session.Close();
        }
        drop(self.shared.mailbox.take());
    }
}

/// Sets the properties this Windows has; setting one it doesn't have fails. Returns
/// [`Source::intervals_hns`].
fn set(
    session: &GraphicsCaptureSession,
    settings: &Settings,
) -> Result<(Option<i64>, Option<i64>), String> {
    let has = step("WGC's properties", Properties::read())?;
    if has.cursor {
        step(
            "the cursor",
            session.SetIsCursorCaptureEnabled(settings.cursor),
        )?;
    }
    if has.border {
        // Without consent the border just stays; FFmpeg found it can fail and still work.
        let _ = session.SetIsBorderRequired(false);
    }
    if has.secondary_windows {
        step(
            "secondary windows",
            session.SetIncludeSecondaryWindows(false),
        )?;
    }
    if !has.min_update_interval {
        return Ok((None, None));
    }
    let read = || step("the interval", session.MinUpdateInterval()).map(|t| t.Duration);
    let default = read()?;
    if let Some(hns) = settings.interval_hns {
        let interval = TimeSpan { Duration: hns };
        step("the interval", session.SetMinUpdateInterval(interval))?;
    }
    Ok((Some(default), Some(read()?)))
}

/// A frame, given back to WGC when it is dropped.
struct Frame(Direct3D11CaptureFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

/// What the callback shares with the consumer.
struct Shared {
    mailbox: Mailbox<Frame>,
    wake: Wake,
    /// The last error in the callback, as an HRESULT; 0 is none.
    error: AtomicI32,
    calls: AtomicU64,
    total_hns: AtomicI64,
    max_hns: AtomicI64,
}

impl Shared {
    /// `FrameArrived`: nothing here waits for the consumer.
    fn arrived(&self, pool: &Direct3D11CaptureFramePool) {
        let began = now_hns();
        if let Err(e) = self.put(pool) {
            self.error.store(e.code().0, Ordering::Release);
            self.wake.set();
        }
        let took = now_hns() - began;
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.total_hns.fetch_add(took, Ordering::Relaxed);
        self.max_hns.fetch_max(took, Ordering::Relaxed);
    }

    fn put(&self, pool: &Direct3D11CaptureFramePool) -> windows::core::Result<()> {
        // All there are: one left behind would make every later frame one too old.
        for _ in 0..BUFFERS {
            let frame = match pool.TryGetNextFrame() {
                Ok(frame) => Frame(frame),
                // No frame is an error whose code is a success (research 08 §4).
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e),
            };
            let ts_hns = frame.0.SystemRelativeTime()?.Duration;
            let replaced = self.mailbox.put(frame, ts_hns, now_hns);
            self.wake.set();
            drop(replaced);
        }
        Ok(())
    }

    fn callback_time(&self) -> CallbackTime {
        CallbackTime {
            calls: self.calls.load(Ordering::Relaxed),
            total_hns: self.total_hns.load(Ordering::Relaxed),
            max_hns: self.max_hns.load(Ordering::Relaxed),
        }
    }
}

/// What the consumer waits on: an event the callback sets, and a high-resolution timer.
struct Wake {
    event: OwnedHandle,
    timer: OwnedHandle,
}

impl Wake {
    fn new() -> windows::core::Result<Wake> {
        // SAFETY: an unnamed event that resets itself, not set, with default security.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }?;
        // SAFETY: the handle CreateEventW just gave us, which nothing else closes.
        let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
        let (flags, access) = (CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0);
        // SAFETY: an unnamed timer that resets itself, with default security.
        let timer = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), flags, access) }?;
        // SAFETY: as for the event.
        let timer = unsafe { OwnedHandle::from_raw_handle(timer.0) };
        Ok(Wake { event, timer })
    }

    fn set(&self) {
        // SAFETY: our own event, open as long as `self`.
        let _ = unsafe { SetEvent(HANDLE(self.event.as_raw_handle())) };
    }

    /// Waits until the event is set or QPC time `until_hns`.
    fn wait(&self, until_hns: i64) -> windows::core::Result<()> {
        let left = until_hns.saturating_sub(now_hns());
        if left <= 0 {
            return Ok(());
        }
        let timer = HANDLE(self.timer.as_raw_handle());
        // Negative: from now, in 100 ns.
        // SAFETY: our own timer; the time is read during the call; no completion routine.
        unsafe { SetWaitableTimer(timer, &-left, 0, None, None, false) }?;
        let both = [HANDLE(self.event.as_raw_handle()), timer];
        // The timer ends the wait; the limit is there in case it doesn't.
        let limit = u32::try_from(left / 10_000 + 1_000).unwrap_or(u32::MAX - 1);
        // SAFETY: waits on our own two handles, which outlive the call.
        if unsafe { WaitForMultipleObjects(&both, false, limit) } == WAIT_FAILED {
            return Err(windows::core::Error::from_thread());
        }
        Ok(())
    }
}

/// Keeps the process's multithreaded apartment for good, which puts every thread that chose none
/// in it. WGC is free-threaded, so it needs no more. It is never given up: windows-rs keeps the
/// class factories it used, and the last thread to leave would unload their code.
fn keep_mta() -> Result<(), String> {
    static KEPT: OnceLock<()> = OnceLock::new();
    if KEPT.get().is_none() {
        // SAFETY: takes no arguments; the usage it counts is never given back, on purpose.
        step("COM", unsafe { CoIncrementMTAUsage() })?;
        KEPT.get_or_init(|| ());
    }
    Ok(())
}

fn item(hmonitor: isize, target: Target) -> windows::core::Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let Target::Window(hwnd) = target else {
        // SAFETY: only names a monitor to Windows; a stale handle is an error.
        return unsafe { interop.CreateForMonitor(HMONITOR(hmonitor as *mut _)) };
    };
    let mut tries = 0;
    loop {
        // SAFETY: only names a window to Windows, which opens nothing in its process; a stale
        // handle is an error.
        let item = unsafe { interop.CreateForWindow(HWND(hwnd as *mut _)) };
        match item {
            // It can fail for a moment on a good window (research 08 §3.4, QTBUG-116025).
            Err(e) if e.code() == E_INVALIDARG && tries < 10 => tries += 1,
            item => return item,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether the target is gone: its window closed, or its monitor unplugged. WGC's own event for
/// this, `Closed`, comes only to a thread that handles window messages (measured on CI's runner),
/// and a consumer waits for frames instead.
fn gone(hmonitor: isize, target: Target) -> bool {
    let there = match target {
        // SAFETY: reads whether the handle is a window.
        Target::Window(hwnd) => unsafe { IsWindow(Some(HWND(hwnd as *mut _))) },
        Target::Monitor => {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: writes the monitor's description into a sized local, if there is one.
            unsafe { GetMonitorInfoW(HMONITOR(hmonitor as *mut _), &mut info) }
        }
    };
    !there.as_bool()
}

/// The monitor a window is on, or `None` if there is no such window or it is on none.
pub fn monitor_of(hwnd: isize) -> Option<isize> {
    // SAFETY: reads where a window is; a stale handle gives none.
    let monitor = unsafe { MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONULL) };
    (!monitor.is_invalid()).then_some(monitor.0 as isize)
}

/// Which of WGC's later properties this Windows has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Properties {
    /// `IsCursorCaptureEnabled` (Windows 10 2004).
    pub cursor: bool,
    /// `IsBorderRequired` (Windows 11).
    pub border: bool,
    /// `MinUpdateInterval` (24H2).
    pub min_update_interval: bool,
    /// `IncludeSecondaryWindows` (24H2).
    pub secondary_windows: bool,
    /// `DirtyRegionMode` (24H2).
    pub dirty_region_mode: bool,
}

impl Properties {
    /// Asks Windows.
    pub fn read() -> windows::core::Result<Properties> {
        let session = h!("Windows.Graphics.Capture.GraphicsCaptureSession");
        let has = |property: &HSTRING| ApiInformation::IsPropertyPresent(session, property);
        Ok(Properties {
            cursor: has(h!("IsCursorCaptureEnabled"))?,
            border: has(h!("IsBorderRequired"))?,
            min_update_interval: has(h!("MinUpdateInterval"))?,
            secondary_windows: has(h!("IncludeSecondaryWindows"))?,
            dirty_region_mode: has(h!("DirtyRegionMode"))?,
        })
    }
}

/// Asks Windows, once for this process, to let it capture without a border, and gives the answer's
/// name. Windows may show a prompt, so the wait has a limit: `no_answer`. A denied session still
/// works, with a border.
pub fn request_borderless(limit: Duration) -> &'static str {
    static ANSWER: OnceLock<&'static str> = OnceLock::new();
    ANSWER.get_or_init(|| {
        let (sender, answer) = mpsc::channel();
        // On its own thread: the wait blocks, and isn't allowed on a window's thread.
        let asking = std::thread::Builder::new().name("borderless".to_owned());
        let asked = asking.spawn(move || {
            let _ = sender.send(ask_borderless());
        });
        match asked {
            Ok(_) => answer.recv_timeout(limit).unwrap_or("no_answer"),
            Err(_) => "failed",
        }
    })
}

fn ask_borderless() -> &'static str {
    let ask = || {
        keep_mta()?;
        if !step("WGC's properties", Properties::read())?.border {
            return Ok(None);
        }
        let asked =
            GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless);
        step("the consent", asked.and_then(|answer| answer.join())).map(Some)
    };
    let answer: Result<_, String> = ask();
    match answer {
        Ok(None) => "not_on_this_windows",
        Ok(Some(AppCapabilityAccessStatus::Allowed)) => "allowed",
        Ok(Some(AppCapabilityAccessStatus::DeniedByUser)) => "denied_by_user",
        Ok(Some(AppCapabilityAccessStatus::DeniedBySystem)) => "denied_by_system",
        Ok(Some(AppCapabilityAccessStatus::NotDeclaredByApp)) => "not_declared_by_app",
        Ok(Some(AppCapabilityAccessStatus::UserPromptRequired)) => "user_prompt_required",
        Ok(Some(_)) => "unknown",
        Err(_) => "failed",
    }
}

#[cfg(test)]
mod tests;
