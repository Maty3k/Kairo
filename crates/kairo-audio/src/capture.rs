// SPDX-License-Identifier: GPL-3.0-or-later
//! The recording itself, with WASAPI: the game's sound through Windows' *process loopback*, and
//! Windows' default microphone (docs/research/15-implementation-cookbook.md §6.1, §6.2 and §6.5;
//! docs/research/10-audio-rust.md §2 and §7). The threads and the tries are `keeper`'s.
//!
//! **The game isn't touched.** Kairo gives Windows the game's process ID, and Windows gives Kairo
//! a copy of what that process and those it started play (`ActivateAudioInterfaceAsync` with
//! `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`). No handle to the game is opened, no list of
//! its modules is read, and nothing of Kairo's runs in it (CLAUDE.md, rules 1 and 3). `wasapi`
//! 0.26.0 was read for this: it hands the ID to Windows and does nothing else with it.
//!
//! **What ends a recording, and how Windows says so:**
//!
//! - *There is no microphone:* asking for the default one fails (`E_NOTFOUND`).
//! - *Another microphone becomes the default:* Windows calls back (`IMMNotificationClient`). The
//!   open one would go on, so it is closed, and the next try opens the new one.
//! - *The microphone is gone, or another program takes it for itself alone:* the next call fails
//!   (`AUDCLNT_E_DEVICE_INVALIDATED`), then opening it does (`AUDCLNT_E_DEVICE_IN_USE`).
//! - *Windows' privacy settings refuse it:* opening it fails (`E_ACCESSDENIED`).
//! - *It just stops sending:* `keeper` notices after 3 s. A microphone that works always sends.
//! - *The audio service stops:* opening anything fails (`AUDCLNT_E_SERVICE_NOT_RUNNING`). An open
//!   process loopback isn't told and goes on with silence, also once the service is back. But
//!   Windows calls back to say that there is no output device, and only that ends it. The call may
//!   come late and end the next recording too, which is why there is another try at once then.
//! - *The game ends:* Windows says nothing, and the loopback goes on with silence, as it does for
//!   an ID that no process has. Whoever holds the [`Running`] has to drop it.
//!
//! **A Bluetooth headset's microphone isn't opened.** Windows would switch the headset to call
//! quality, for the game's sound too and for as long as Kairo records (docs/PLAN.md §2.3, research
//! 10 §3.2).
//!
//! No microphone, the service and the end of a process were tried on CI's runner, which has no
//! sound device (Windows Server 2025, build 26100, 2026-12-26). The rest is what Microsoft's pages
//! say, and what a PC with devices does is [Unverified].

#![cfg(windows)]
#![allow(unsafe_code)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::Duration;

use kairo_window::platform::now_hns;
use wasapi::{
    AudioCaptureClient, AudioClient, BufferInfo, Device, DeviceEnumerator, DeviceEventCallbacks,
    DeviceEventRegistration, Direction, Handle, Role, SampleType, StreamMode, WasapiError,
    WaveFormat,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND, HANDLE, WAIT_FAILED};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_E_SERVICE_NOT_RUNNING, AUDIO_DUCKING_OPTIONS_DO_NOT_DUCK_OTHER_STREAMS,
    IAudioClientDuckingControl, IDeviceTopology,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, WaitForSingleObject,
};
use windows::core::{Error, HRESULT, w};

pub use crate::keeper::Running;
use crate::keeper::{self, End, LOOK};
use crate::outbox::{Line, Packet, channels, mono, samples};
use crate::{Event, Source};

/// What asking for a default device gives when there is none.
const E_NOTFOUND: HRESULT = HRESULT::from_win32(ERROR_NOT_FOUND.0);
/// How long a worker waits for sound before it asks whether it is still wanted.
const WAIT_MS: u32 = 100;
/// How long a game's sound is recorded before the recording is opened anew, in 100 ns: 10 minutes.
/// On some PCs it goes bad with time: a buzz after 50 minutes to 4 hours on Windows 11 25H2, until
/// it is made anew (OBS issue 13175), and earlier on Windows 10 (research 10 §6.3).
const REFRESH_HNS: i64 = 600 * 10_000_000;
/// How long it waits for a quiet moment then: a minute.
const QUIET_WITHIN_HNS: i64 = REFRESH_HNS / 10;
/// How long nothing has to be louder than `QUIET` for that: half a second (research 10 §6.1).
const QUIET_FOR_HNS: i64 = 5_000_000;
/// −50 dBFS (the same section).
const QUIET: f32 = 0.003_16;
/// Why a Bluetooth headset's microphone isn't opened.
const BLUETOOTH: &str =
    "a Bluetooth headset's microphone would bring the game's sound down to call quality";

/// Records `source` from now on, and tries again by itself whenever it is lost. What comes of it
/// goes to `to`, until the [`Running`] is dropped or the receiver is.
///
/// It never waits for the receiver, so `to` needs room: about 100 events come in a second.
///
/// Windows doesn't say when a game ends, and may give its process ID to another program later. So
/// drop the [`Running`] when the game is gone, or that program is recorded.
pub fn start(source: Source, to: SyncSender<Event>) -> Result<Running, String> {
    keeper::start(to, LOOK, move |line| {
        record(source, line, &Arc::default(), REFRESH_HNS)
    })
}

/// One try: opens `source` and sends what it records until it is lost, or not wanted any more.
/// Everything from Windows stays on this thread and goes in the opposite order, COM last.
///
/// `news` is set when Windows' default devices change in a way that matters. Each try has its own,
/// so one that comes back late takes none from the next.
fn record(
    source: Source,
    line: &Line,
    news: &Arc<AtomicBool>,
    refresh_hns: i64,
) -> Result<Infallible, End> {
    let _com = Com::open(source)?;
    let _priority = Priority::raise();
    let _registration = listen(source, news)?;
    let mut stream = Stream::open(source, line)?;
    match stream {
        Some(_) => line.open(source)?,
        None => line.refused(BLUETOOTH)?,
    }
    let mut age = Age::default();
    loop {
        go_on(source, line, news)?;
        let Some(open) = &mut stream else {
            thread::sleep(Duration::from_millis(WAIT_MS.into()));
            continue;
        };
        open.wait()?;
        let mut due = false;
        while let Some(mut packet) = open.read()? {
            // Something is missing between the recording before this one and its first packet.
            packet.discontinuity |= age.since_hns.is_none();
            due |= age.is_due(&packet, refresh_hns);
            line.packet(packet)?;
        }
        // Only process loopback goes bad.
        if due && source != Source::Microphone {
            // The old one goes first: that is known to help, and Windows 10 is said to need it. 1 to
            // 3 ms are lost, up to 0.1 s if every core is busy (measured on CI's runner with the
            // time slices of Windows 11). The next packet says so.
            drop(stream.take());
            (stream, age) = (Stream::open(source, line)?, Age::default());
        }
    }
}

/// How old a recording is and since when it is quiet. By our own clock: with wrong times from
/// Windows it would be opened anew all the time.
#[derive(Default)]
struct Age {
    /// When its first packet was read.
    since_hns: Option<i64>,
    /// When the last one that wasn't quiet was read.
    loud_hns: i64,
}

impl Age {
    /// Takes the newest packet. Whether to open the recording anew now: once it is `refresh_hns`
    /// old, at the next quiet moment or a minute later.
    fn is_due(&mut self, packet: &Packet, refresh_hns: i64) -> bool {
        let now = packet.read_hns;
        if packet.data.iter().any(|sample| sample.abs() > QUIET) {
            self.loud_hns = now;
        }
        let over = now - *self.since_hns.get_or_insert(now) - refresh_hns;
        over >= 0 && (now - self.loud_hns >= QUIET_FOR_HNS || over >= QUIET_WITHIN_HNS)
    }
}

/// Between two steps: whether the source is still wanted, and still the right one.
fn go_on(source: Source, line: &Line, news: &AtomicBool) -> Result<(), End> {
    line.go_on()?;
    if !news.swap(false, Ordering::Relaxed) {
        return Ok(());
    }
    let why = match source {
        Source::Game { .. } => "Windows has no sound output any more",
        Source::Microphone if microphone().is_ok_and(|m| is_refused(&m)) => BLUETOOTH,
        Source::Microphone => "Windows' default microphone changed",
    };
    Err(End::Changed(why.to_owned()))
}

/// COM on this thread, for as long as this lives.
struct Com;

impl Com {
    fn open(source: Source) -> Result<Com, End> {
        let opened = wasapi::initialize_mta().ok();
        opened.map_err(|e| lost(source, "starting COM", &e.into()))?;
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        wasapi::deinitialize();
    }
}

/// This thread's place in Windows' "Audio" class, ahead of ordinary threads: sound that isn't
/// taken within 30 ms is lost. Not "Pro Audio", which would compete with the game (cookbook §6.2).
struct Priority(HANDLE);

impl Priority {
    /// `None` if Windows refuses: the recording is only easier to disturb then.
    fn raise() -> Option<Priority> {
        // SAFETY: the name is a constant, and Windows writes one number into ours.
        let task = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut 0) };
        task.ok().map(Priority)
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        // SAFETY: this thread got the handle from the call above and gives it back once.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

/// Listens to Windows' news about the default devices, for as long as what it returns lives. To be
/// called before the default device is asked for, so that no change is missed.
fn listen(source: Source, news: &Arc<AtomicBool>) -> Result<DeviceEventRegistration, End> {
    let flag = Arc::clone(news);
    let mut calls = DeviceEventCallbacks::new();
    // Windows calls on a thread of its own and wants it back at once, so this only sets a flag.
    calls.set_default_device_callback(move |direction, role, device| {
        if ends(source, direction, role, device.is_some()) {
            flag.store(true, Ordering::Relaxed);
        }
    });
    DeviceEnumerator::new()
        .and_then(|devices| devices.register_notification_callback(calls))
        .map_err(|e| lost(source, "listening for changed devices", &e))
}

/// Whether the news that `direction` has another default device, or none, ends a recording.
/// Windows sends it once for each role, and the console's is the one that is used.
fn ends(source: Source, direction: Direction, role: Role, device: bool) -> bool {
    let matters = match source {
        Source::Microphone => direction == Direction::Capture,
        // The device a game plays on doesn't matter. That there is none any more is also what
        // Windows says when its audio service stops, and only a new loopback hears it after that.
        Source::Game { .. } => direction == Direction::Render && !device,
    };
    matters && role == Role::Console
}

/// An open recording. Its parts go in this order: Windows sets the event for as long as the client
/// is there.
struct Stream {
    reader: AudioCaptureClient,
    client: AudioClient,
    event: Handle,
    source: Source,
    /// The channels that come from Windows. A microphone's become one here.
    channels: usize,
    /// The last packet as bytes. Only its samples are allocated anew, about 100 times a second and
    /// 4 kB each, which costs nothing next to the picture.
    bytes: Vec<u8>,
}

impl Stream {
    /// Opens `source` as it is now, or gives `None` for a microphone that isn't to be opened.
    fn open(source: Source, line: &Line) -> Result<Option<Stream>, End> {
        let stream = match source {
            Source::Game { pid } => {
                // `true`: with the processes it started.
                let client = || AudioClient::new_application_loopback_client(pid, true);
                // The smallest buffer. The sound waits for 30 ms at most, whatever is asked for
                // (measured).
                Stream::set_up(source, line, client, 0)
            }
            Source::Microphone => {
                let device = microphone().map_err(|e| lost(source, "looking for it", &e))?;
                if is_refused(&device) {
                    return Ok(None);
                }
                let client = || device.get_iaudioclient();
                // 100 ms, as in Chromium: with the smallest buffer some microphones lose sound.
                // Together with an event only 0 is allowed (Microsoft's page on
                // `IAudioClient::Initialize`), so a Windows that refuses gets that, from a new
                // client (the same page).
                Stream::set_up(source, line, client, 1_000_000)
                    .or_else(|_| Stream::set_up(source, line, client, 0))
            }
        };
        stream.map(Some)
    }

    fn set_up(
        source: Source,
        line: &Line,
        client: impl Fn() -> Result<AudioClient, WasapiError>,
        buffer_hns: i64,
    ) -> Result<Stream, End> {
        let failed = |step| move |e: WasapiError| lost(source, step, &e);
        line.go_on()?;
        let mut client = client().map_err(failed("opening it"))?;
        line.go_on()?;
        // What a game plays has no format of its own: Windows brings it to this one. A microphone
        // has one. Where Windows mixes its channels it can be silent (`outbox::mono`), and
        // converting the rate is only asked for if it is needed, because that has silenced some
        // too (github.com/RustAudio/cpal/issues/1200).
        let own = (source == Source::Microphone).then(|| client.get_mixformat());
        let own = own.transpose().map_err(failed("asking for its format"))?;
        let own = own.as_ref();
        let channels = own.map_or(channels(source), |own| own.get_nchannels().into());
        let places = own.map(WaveFormat::get_dwchannelmask);
        let format = WaveFormat::new(32, 32, &SampleType::Float, 48_000, channels, places);
        let mode = StreamMode::EventsShared {
            autoconvert: own.is_none_or(|own| own.get_samplespersec() != 48_000),
            buffer_duration_hns: buffer_hns,
        };
        let ready = client.initialize_client(&format, &Direction::Capture, &mode);
        ready.map_err(failed("setting it up"))?;
        // Before anything can end this try: dropping a client that never got its event may take
        // seconds (the same page).
        let event = client.set_get_eventhandle();
        let event = event.map_err(failed("setting its event"))?;
        let reader = client.get_audiocaptureclient();
        let stream = Stream {
            reader: reader.map_err(failed("getting its reader"))?,
            client,
            event,
            source,
            channels,
            bytes: Vec::new(),
        };
        if source == Source::Microphone {
            stream.leave_others_loud();
        }
        line.go_on()?;
        let started = stream.client.start_stream();
        started.map_err(failed("starting it"))?;
        Ok(stream)
    }

    /// Asks Windows not to turn other programs down while this records. Older versions can't, and
    /// a recording isn't expected to do that anyway (research 10 §3.1).
    fn leave_others_loud(&self) {
        let client = self.client.as_iaudioclient();
        // SAFETY: the client is initialised and used on the thread that made it.
        unsafe {
            if let Ok(ducking) = client.GetService::<IAudioClientDuckingControl>() {
                let others = AUDIO_DUCKING_OPTIONS_DO_NOT_DUCK_OTHER_STREAMS;
                let _ = ducking.SetDuckingOptionsForCurrentStream(others);
            }
        }
    }

    /// Waits for sound, or until it is time to ask whether it is still wanted.
    fn wait(&self) -> Result<(), End> {
        // SAFETY: the event is open for as long as `self` has it.
        if unsafe { WaitForSingleObject(self.event.as_handle(), WAIT_MS) } == WAIT_FAILED {
            let e = WasapiError::Windows(Error::from_thread());
            return Err(lost(self.source, "waiting for it", &e));
        }
        Ok(())
    }

    /// The next packet that is there already, if any. `wasapi` gives Windows its buffer back on
    /// every path.
    fn read(&mut self) -> Result<Option<Packet>, End> {
        let failed = |e| lost(self.source, "reading it", &e);
        let waiting = self.reader.get_next_packet_size().map_err(failed)?;
        let frame = self.channels * size_of::<f32>();
        let size = waiting.unwrap_or(0) as usize * frame;
        if size == 0 {
            return Ok(None);
        }
        self.bytes.resize(size, 0);
        let read = self.reader.read_from_device(&mut self.bytes);
        let (frames, info) = read.map_err(failed)?;
        if frames == 0 {
            return Ok(None);
        }
        let mut packet = packet(&self.bytes[..frames as usize * frame], frames, &info);
        if self.source == Source::Microphone {
            packet.data = mono(&packet.data, self.channels);
        }
        Ok(Some(packet))
    }
}

/// What Windows gave for `frames`, as a packet in Windows' channels.
fn packet(bytes: &[u8], frames: u32, info: &BufferInfo) -> Packet {
    Packet {
        ts_hns: info.timestamp as i64,
        read_hns: now_hns(),
        frames,
        data: samples(bytes, info.flags.silent),
        discontinuity: info.flags.data_discontinuity,
        timestamp_error: info.flags.timestamp_error,
    }
}

/// Windows' default microphone. Not its default for calls: recording that one counts as a call, and
/// Windows then turns other programs down (research 10 §2.4).
///
/// `wasapi` writes the device's name to the `log` crate here, at debug level. Kairo has no logger
/// for that crate; one that comes must leave out everything of `wasapi` below a warning.
fn microphone() -> Result<Device, WasapiError> {
    DeviceEnumerator::new()?.get_default_device_for_role(&Direction::Capture, &Role::Console)
}

/// Whether `microphone` isn't to be opened, because it is a Bluetooth headset's. Asking doesn't open
/// it, and if Windows can't say, it is opened. The setting that allows it (M5) belongs here.
fn is_refused(microphone: &Device) -> bool {
    let device = microphone.as_immdevice();
    // SAFETY: all of it stays on the thread that made the device. The text is Windows' until it is
    // copied, and is given back once.
    let id = unsafe {
        let topology = device.Activate::<IDeviceTopology>(CLSCTX_ALL, None);
        let socket = topology.and_then(|t| t.GetConnector(0));
        let Ok(id) = socket.and_then(|s| s.GetDeviceIdConnectedTo()) else {
            return false;
        };
        let text = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        text
    };
    id.is_ok_and(|id| is_hands_free(&id))
}

/// Whether the device behind a microphone, as Windows names it, hangs on Windows' bus for Bluetooth
/// headsets, `BTHHFENUM`. Firefox (cubeb) and Chromium look for that too. [Unverified] with a
/// headset. Some laptops carry Bluetooth sound through their sound chip (Intel Smart Sound): the
/// name is another one there, and this doesn't find it.
fn is_hands_free(id: &str) -> bool {
    id.to_ascii_uppercase().contains("BTHHFENUM")
}

/// Why `step` failed, in words that name no device and no program.
fn lost(source: Source, step: &str, error: &WasapiError) -> End {
    let code = match error {
        WasapiError::Windows(e) | WasapiError::RegisterNotifications(e) => e.code(),
        _ => return End::Lost(format!("{step} failed")),
    };
    let microphone = source == Source::Microphone;
    let why = match code {
        E_NOTFOUND if microphone => "there is no microphone",
        E_ACCESSDENIED if microphone => {
            "Windows' privacy settings don't let Kairo use the microphone"
        }
        AUDCLNT_E_DEVICE_IN_USE => "another program uses the device for itself alone",
        AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => {
            "the device is gone, or its settings changed"
        }
        AUDCLNT_E_SERVICE_NOT_RUNNING => "Windows' audio service isn't running",
        _ => return End::Lost(format!("{step} failed: Windows' error 0x{:08X}", code.0)),
    };
    End::Lost(why.to_owned())
}

#[cfg(test)]
mod tests;
