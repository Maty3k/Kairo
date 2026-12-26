// SPDX-License-Identifier: GPL-3.0-or-later
//! `kairo-engine.exe --probe`: what this PC's graphics card and encoder do in Kairo's own code
//! (docs/PLAN.md §2.2, "Probe"; docs/milestones/M3.md). It records nothing: no window, no monitor
//! and no sound. It encodes ten seconds of the test pattern, writes them as a clip, and has
//! `kairo-verify` judge it.
//!
//! What it finds is one JSON object on standard output ([`report`]). That has the numbers of the
//! card's maker and chip, and names no person, monitor or folder.
//!
//! **Encoder sessions** come one at a time, each closed at least a second before the next one
//! opens: RX 9000 cards have hung without that (docs/research/15-implementation-cookbook.md §9.3).
//! If a driver hangs or crashes all the same, the next step gets a device of its own, since the old
//! one may be locked. FFmpeg starts AMD's encoder under a lock that the whole program shares. So
//! once a start doesn't come back, AMD's encoder isn't tried again, and Windows' encoders come
//! next.

#![cfg(windows)]

mod platform;
mod report;

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Write};
use std::iter;
use std::panic;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kairo_core::ring::{AAC_FRAME, Ring, keep_ticks};
use kairo_core::testsig::{Load, Options, Patches, Pattern, Scene, Size};
use kairo_core::timeline::FrameRate;
use kairo_display::AdapterInfo;
use kairo_encode::aac::{AacEncoder, silent_packet};
use kairo_encode::mux::{self, Track, write_clip};
use kairo_encode::packet::{Params, Pkt};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_encode::video::open_video;
use kairo_gpu::convert::Converter;
use kairo_gpu::lock::GpuLock;
use kairo_gpu::selftest::nv12_works;
use kairo_gpu::{Gpu, Shape};
use kairo_verify::check_with;
use kairo_verify::checks::Status;
use kairo_verify::decode::linked::Linked;
use kairo_verify::decode::linked_ffmpeg;
use kairo_verify::profile::{GATE_M3_CHECKS, Plan, Profile};
use kairo_verify::synth::{AudioTrack, Codec, Format, Synth};
use serde_json::{Map, Value, json};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use self::report::{Report, Said};
use crate::cli::{Device, Setup, exit};

/// The preset "Recommended" (docs/PLAN.md §2.2).
const SIZE: (u32, u32) = (1920, 1080);
const RATE: FrameRate = FrameRate::Fps60;
const BIT_RATE: u32 = 25_000_000;
const PEAK: u32 = 40_000_000;

/// The clip's length.
const SECONDS: u32 = 10;
/// Its name.
const CLIP: &str = "engine-probe.mp4";
/// Its sound tracks.
const SOUND: [AudioTrack; 3] = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Mic];

/// The pictures that show how fast it goes: as big as on a 1440p monitor, so they are scaled too.
const BIG: (u32, u32) = (2560, 1440);
/// How many of them there are, drawn before the session.
const HELD: i64 = 15;
/// How many of the clip's pictures are drawn at once.
const TOGETHER: usize = 8;

/// Before each session.
const PAUSE: Duration = Duration::from_secs(1);
/// For how long a step may show no sign of life, and how long all of them may take together. That
/// is less than the job may (engine-probe.json), even if every step hangs.
const LIMITS: (Duration, Duration) = (Duration::from_secs(20), Duration::from_secs(240));

/// Held while AMD's encoder starts, like FFmpeg's own lock (`avcodec_open2`): a start that never
/// comes back keeps both.
static AMD_STARTS: Mutex<()> = Mutex::new(());

/// Runs `--probe`, and ends the program with its exit code.
pub fn run(setup: &Setup) -> u8 {
    // FFmpeg's messages can name the clip's folder.
    mux::quiet();
    panic::set_hook(Box::new(|info| {
        // Without the folders, since the source of a library is in the owner's.
        let at = info.location().map(|at| (at.file(), at.line()));
        let (file, line) = at.unwrap_or_default();
        let file = file.rsplit(['/', '\\']).next().unwrap_or_default();
        let _ = writeln!(io::stderr(), "kairo-engine: a panic in {file}, line {line}");
    }));
    // Or Windows may put it on the slow cores, and time it there.
    kairo_window::platform::opt_out_of_power_throttling();
    platform::survive_crashes();
    // This thread could get stuck too, say on a lock that one left behind still holds.
    let _ = thread::Builder::new().spawn(|| {
        thread::sleep(LIMITS.1 + LIMITS.0);
        platform::end(exit::DEVICE);
    });

    let mut report = Report::new(Box::new(io::stdout()), LIMITS);
    report.line("asked", &asked(setup));
    report.line("ffmpeg", &json!(linked_ffmpeg()));
    let code = steps(setup, &mut report);
    report.end(code);
    platform::end(code)
}

/// What the report says it was asked for.
fn asked(setup: &Setup) -> Value {
    let (encoder, frames) = (setup.encoder, setup.frames);
    json!({
        "session": name((encoder, frames)),
        "device": match setup.device {
            Device::Monitor => "monitor",
            Device::Software => "software",
        },
        "size": [SIZE.0, SIZE.1], "fps": RATE.hz(), "mbps": BIT_RATE / 1_000_000,
        "peak_mbps": PEAK / 1_000_000, "seconds": SECONDS, "profile": Profile::Test.name(),
    })
}

/// An encoder session's name in the report.
fn name((encoder, frames): (Encoder, Frames)) -> &'static str {
    match (encoder, frames) {
        (Encoder::Amf, Frames::Textures) => "amf_textures",
        (Encoder::Amf, Frames::Memory) => "amf_memory",
        (Encoder::MediaFoundation, Frames::Textures) => "mf_textures",
        (Encoder::MediaFoundation, Frames::Memory) => "mf_memory",
    }
}

/// Every step in turn, each whatever happened to the ones before it, and the exit code. The encoder
/// that was asked for decides it. The others show which way is left if that one fails, and the clip
/// comes from the first one that works.
fn steps(setup: &Setup, report: &mut Report) -> u8 {
    let (device, out) = (setup.device, setup.out.clone());
    report.step("folder", move |_| {
        fs::create_dir_all(out).map_err(|e| format!("can't make it: {}", e.kind()))
    });
    let card = report.step("device", move |said| Card::open(device)?.described(said));
    let Some(card) = card else {
        return exit::DEVICE;
    };
    let (one, left) = (card.clone(), report.left);
    report.step("nv12", move |said| {
        let card = one.ready(left)?;
        said.set("works", nv12_works(&card.gpu, &card.lock)?);
        Ok(())
    });

    let asked = (setup.encoder, setup.frames);
    let other = match asked.1 {
        Frames::Textures => Frames::Memory,
        Frames::Memory => Frames::Textures,
    };
    let mut sessions = vec![asked, (asked.0, other)];
    if asked.0 == Encoder::Amf {
        // What docs/PLAN.md §2.2 has next if AMD's own encoder can't be used. With frames in
        // memory, Windows' runs on the processor, which is the last way to a clip.
        let windows = [Frames::Textures, Frames::Memory];
        sessions.extend(windows.map(|frames| (Encoder::MediaFoundation, frames)));
    }
    let (mut works, mut clip) = (false, None);
    for how in sessions {
        thread::sleep(PAUSE);
        let (one, left) = (card.clone(), report.left);
        if clip.is_some() {
            report.step(name(how), move |said| one.ready(left)?.race(how, 1, said));
            continue;
        }
        let session = report.step(name(how), move |said| one.ready(left)?.record(how, said));
        let encodes = session.is_some();
        if let Some(session) = session {
            let out = setup.out.clone();
            clip = Some(report.step("clip", move |said| save(session, &out, how, said)));
        }
        if how == asked {
            thread::sleep(PAUSE);
            let (one, left) = (card.clone(), report.left);
            let race = move |said: &Said| one.ready(left)?.race(asked, SECONDS, said);
            // After a failure too: does it get over that?
            let again = report.step(&format!("{}_again", name(asked)), race);
            works = encodes && again.is_some();
        }
    }
    // The last of the device, which is the driver's work too.
    report.step("close", move |_| {
        drop(card);
        Ok(())
    });

    match clip.flatten() {
        _ if !works => exit::DEVICE,
        None => exit::FAILED,
        Some(()) => exit::OK,
    }
}

/// The graphics card, and the lock around its context.
#[derive(Clone)]
struct Card {
    device: Device,
    gpu: Gpu,
    lock: Arc<GpuLock>,
}

/// How a stream is encoded, and its packets.
type Encoded = (Params, Vec<Pkt>);

impl Card {
    fn open(device: Device) -> Result<Card, String> {
        let gpu = match device {
            Device::Monitor => {
                let targets = kairo_display::targets();
                let targets = targets.map_err(|e| format!("the monitors: {e}"))?;
                let main = targets.iter().find(|t| t.primary).or(targets.first());
                Gpu::on_adapter(main.ok_or("no monitor")?.adapter_luid)?
            }
            Device::Software => Gpu::software()?,
        };
        let lock = GpuLock::new();
        Ok(Card { device, gpu, lock })
    }

    /// This one, or one with a device of its own if a step has lost this one's, or if one `left`
    /// its thread behind, which may hold this one's locks for good.
    fn ready(self, left: bool) -> Result<Card, String> {
        if left || self.gpu.lost().is_some() {
            Card::open(self.device)
        } else {
            Ok(self)
        }
    }

    /// Itself, once it has said which card it is.
    fn described(self, said: &Said) -> Result<Card, String> {
        let pci = |card: &AdapterInfo| {
            json!([card.vendor_id, card.device_id].map(|id| format!("{id:#06x}")))
        };
        let cards = kairo_display::adapters().map_err(|e| e.to_string())?;
        said.set("cards", cards.iter().map(pci).collect::<Vec<_>>());
        let this = cards.iter().find(|card| card.luid == self.gpu.luid());
        said.set("this", this.map(pci));
        Ok(self)
    }

    /// Encodes the clip's pictures as the recorder will: each comes when it is due.
    fn record(&self, how: (Encoder, Frames), said: &Said) -> Result<Encoded, String> {
        let picture = platform::picture(&self.gpu, SIZE)?;
        let count = i64::from(SECONDS) * RATE.hz();
        let mut drawn = VecDeque::new();
        let next = |tick| {
            if drawn.is_empty() {
                drawn = pictures((tick..count).take(TOGETHER), SIZE)?;
            }
            let pixels = drawn.pop_front().ok_or("no picture")?;
            platform::fill(&self.gpu, &picture, &pixels)?;
            Ok(picture.clone())
        };
        self.session(how, (count, SIZE), true, next, said)
    }

    /// Encodes `seconds` of pictures that are ready, as fast as they go through. In software that
    /// says nothing about a card, so one second has to do.
    fn race(&self, how: (Encoder, Frames), seconds: u32, said: &Said) -> Result<(), String> {
        let held = pictures(0..HELD, BIG)?.into_iter().map(|pixels| {
            let picture = platform::picture(&self.gpu, BIG)?;
            platform::fill(&self.gpu, &picture, &pixels)?;
            Ok(picture)
        });
        let held: Vec<ID3D11Texture2D> = held.collect::<Result<_, String>>()?;
        let next = |tick: i64| Ok(held[tick as usize % held.len()].clone());
        let seconds = match self.device {
            Device::Monitor => seconds,
            Device::Software => 1,
        };
        let count = i64::from(seconds) * RATE.hz();
        self.session(how, (count, BIG), false, next, said).map(drop)
    }

    /// One encoder session, from opening it to closing it: `count` pictures of `size`, one a tick,
    /// that `picture` gives, and all their packets. `said` gets what it finds as it goes, so
    /// whatever stops it keeps what came before.
    ///
    /// `paced`, the pictures come no faster than a game's, and each waits until the card has
    /// converted it, so the times are the card's. Otherwise it says how fast they go through.
    fn session(
        &self,
        (encoder, frames): (Encoder, Frames),
        (count, (width, height)): (i64, (u32, u32)),
        paced: bool,
        mut picture: impl FnMut(i64) -> Result<ID3D11Texture2D, String>,
        said: &Said,
    ) -> Result<Encoded, String> {
        // Said at once, since closing an encoder that has failed can hang.
        let failed = |why: String| {
            let why = self.lost(why);
            said.set("error", why.as_str());
            why
        };
        let settings = VideoSettings {
            encoder,
            frames,
            size: SIZE,
            rate: RATE,
            bit_rate: BIT_RATE,
            peak: PEAK,
        };
        said.at("opening");
        let not_again =
            "not tried: an earlier start of AMD's encoder never came back, and FFmpeg waits for it";
        let start = match encoder {
            Encoder::Amf => Some(AMD_STARTS.try_lock().map_err(|_| not_again)?),
            Encoder::MediaFoundation => None,
        };
        let began = Instant::now();
        let opened = open_video(&self.gpu, &self.lock, &settings);
        drop(start);
        let (pool, mut encoder) = opened.map_err(failed)?;
        said.set("open_ms", ms(began.elapsed()));
        let options = encoder.options().into_iter();
        let options: Map<_, _> = options.map(|(name, value)| (name, value.into())).collect();
        said.set("options", options);
        let mut converter = Converter::new(&self.gpu, &self.lock, SIZE).map_err(failed)?;
        let shape = Shape {
            width,
            height,
            hdr: false,
        };

        // Only that shows that it is open. On a PC with two cards, FFmpeg can have taken the other
        // one's encoder, and it notices with the first picture.
        said.at("first packet");
        let (mut packets, mut most, mut given) = (Vec::new(), 0, Vec::<Instant>::new());
        let (mut converting, mut encoding, mut delays) = (Vec::new(), Vec::new(), Vec::new());
        let began = Instant::now();
        let mut next = |tick: i64| -> Result<(), String> {
            let from = picture(tick)?;
            if paced && let Some(last) = given.last() {
                let due = *last + Duration::from_secs(1) / RATE.hz() as u32;
                thread::sleep(due.saturating_duration_since(Instant::now()));
            }
            let mut frame = pool.take()?;
            let at = Instant::now();
            converter.convert(&from, shape, frame.nv12()?)?;
            if paced {
                platform::wait_for_card(&self.gpu)?;
            }
            converting.push(at.elapsed());
            let at = Instant::now();
            given.push(at);
            let before = packets.len();
            let taken = encoder.encode(frame, tick, &mut packets);
            encoding.push(at.elapsed());
            said.set("packets", packets.len());
            said.set("left_out", encoder.left_out());
            taken?;
            let new = packets[before..].iter();
            delays.extend(new.filter_map(|p| Some(given.get(p.pts as usize)?.elapsed())));
            if before == 0
                && let Some(first) = delays.first()
            {
                said.set("first_packet_ms", ms(*first));
                said.at("encoding");
            }
            most = most.max(tick + 1 - packets.len() as i64);
            Ok(())
        };
        for tick in 0..count {
            said.set("pictures", tick + 1);
            next(tick).map_err(failed)?;
        }
        said.at("finishing");
        let finished = encoder.finish(&mut packets);
        let took = ms(began.elapsed());
        said.set("packets", packets.len());
        said.set("left_out", encoder.left_out());
        finished.map_err(failed)?;

        said.set("most_inside", most);
        said.set("encode_ms", spread(encoding));
        if paced {
            said.set("convert_ms", spread(converting));
            said.set("delay_ms", spread(delays));
        } else {
            said.set("picture_ms", round(took / count as f64));
            let real = 1e3 * count as f64 / RATE.hz() as f64;
            said.set("times_real_time", round(real / took));
        }
        let keys: Vec<i64> = packets.iter().filter(|p| p.key).map(|p| p.pts).collect();
        said.set("keyframes", keys.clone());
        said.set("mbps", mbps(&packets));
        let params = encoder.params();
        said.at("closing");
        let began = Instant::now();
        drop((encoder, pool));
        said.set("close_ms", ms(began.elapsed()));

        said.at("the packets");
        if !packets.iter().map(|p| p.pts).eq(0..count) {
            return Err("not one for each picture, in order".to_owned());
        }
        if !keys.into_iter().eq((0..count).step_by(RATE.hz() as usize)) {
            return Err("the keyframes aren't one a second".to_owned());
        }
        Ok((params.ok_or("the encoder gave no headers")?, packets))
    }

    /// `why`, with the device's loss, if that is what is behind it.
    fn lost(&self, why: String) -> String {
        match self.gpu.lost() {
            Some(loss) => format!("{why} (the graphics device is lost: {loss})"),
            None => why,
        }
    }
}

/// These pictures of the test pattern, as `kairo_verify::synth` draws them, in blue, green, red
/// and alpha. They are drawn side by side, since drawing one takes longer than encoding it.
fn pictures(
    numbers: impl Iterator<Item = i64>,
    (width, height): (u32, u32),
) -> Result<VecDeque<Vec<[u8; 4]>>, String> {
    let options = Options {
        pattern: Pattern::Full,
        nominal_fps: RATE.hz() as u32,
        run_tag: 0,
        load: Load::Scroll,
        patches: Patches::Sdr,
    };
    let draw = move |number: i64| {
        let size = Size::new(width, height).map_err(|e| e.to_string())?;
        let scene = Scene::new(size, number as u64, &options).map_err(|e| e.to_string())?;
        let pixels = scene.raster_srgb().map_err(|e| e.to_string())?;
        Ok(pixels.iter().map(|&[r, g, b]| [b, g, r, 255]).collect())
    };
    thread::scope(|threads| {
        let drawing: Vec<_> = numbers
            .map(|number| threads.spawn(move || draw(number)))
            .collect();
        let drawn = drawing.into_iter().map(|thread| thread.join());
        drawn
            .map(|picture| picture.unwrap_or_else(|_| Err("a picture can't be drawn".to_owned())))
            .collect()
    })
}

/// The middle and the longest of these times, in milliseconds.
fn spread(mut times: Vec<Duration>) -> Vec<Option<f64>> {
    times.sort();
    let middle = times.get(times.len() / 2);
    [middle, times.last()].map(|t| t.map(|t| ms(*t))).into()
}

/// The mean and the busiest second's rate, in Mbps.
fn mbps(packets: &[Pkt]) -> Vec<f64> {
    let rate = |packets: &[Pkt]| {
        let bytes: usize = packets.iter().map(|p| p.bytes).sum();
        let ticks = packets.len().max(1) as f64;
        bytes as f64 * 8.0 * RATE.hz() as f64 / ticks / 1e6
    };
    let seconds = packets.chunks(RATE.hz() as usize).map(rate);
    vec![round(rate(packets)), round(seconds.fold(0.0, f64::max))]
}

fn ms(time: Duration) -> f64 {
    round(time.as_secs_f64() * 1e3)
}

fn round(number: f64) -> f64 {
    (number * 100.0).round() / 100.0
}

/// Writes the pictures with their beeps as a clip into the folder `out`, and has `kairo-verify`
/// judge it.
fn save(
    (video, pictures): Encoded,
    out: &Path,
    how: (Encoder, Frames),
    said: &Said,
) -> Result<(), String> {
    let synth = Synth {
        format: Format {
            width: SIZE.0,
            height: SIZE.1,
            fps: RATE.hz() as u32,
        },
        source_hz: RATE.hz() as u32,
        seconds: SECONDS,
        defect: None,
        hdr: None,
        codec: Codec::Nv12,
    };
    said.at("the sound");
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let silent = SOUND.map(|t| silent_packet(t.channels().into(), t.kbps() * 1_000));
    let silent = silent.into_iter().collect::<Result<Vec<_>, _>>()?;
    let keep = keep_ticks(SECONDS, 0, RATE);
    let mut ring = Ring::new(RATE, silent, keep, usize::MAX).map_err(|e| text(&e))?;
    for picture in pictures {
        ring.push_video(1, picture).map_err(|e| text(&e))?;
    }
    let mut params = vec![video];
    for (n, track) in SOUND.into_iter().enumerate() {
        let (of, packets) = sound(&synth.track_audio(track).render(), track)?;
        params.push(of);
        for packet in packets {
            ring.push_audio(n, packet).map_err(|e| text(&e))?;
        }
    }
    let last = i64::from(SECONDS) * RATE.hz() - 1;
    let plan = ring.plan_cut(last, last, 0).map_err(|e| text(&e))?;
    let clip = ring.snapshot(&plan).map_err(|e| text(&e))?;

    let titles = iter::once("Video").chain(SOUND.map(AudioTrack::title));
    let tracks: Vec<Track<'_>> = titles
        .zip(&params)
        .map(|(title, params)| Track { title, params })
        .collect();
    said.at("writing");
    let file = out.join(CLIP);
    write_clip(
        &file,
        &tracks,
        &clip,
        concat!("Kairo ", env!("CARGO_PKG_VERSION")),
    )?;
    said.set("file", CLIP);
    said.set("from", name(how));
    said.set("bytes", fs::metadata(&file).map_or(0, |about| about.len()));
    said.at("judging");
    judge(&file, &synth, said)
}

/// `mono` as a track of the ring, on each of its channels, and its parameters.
fn sound(mono: &[f32], track: AudioTrack) -> Result<(Params, Vec<Pkt>), String> {
    let channels = track.channels().into();
    let mut encoder = AacEncoder::new(channels, track.kbps() * 1_000)?;
    let mut packets = Vec::new();
    // Three more blocks, since the last packets only come out with them.
    let blocks = mono.len().div_ceil(AAC_FRAME as usize) + 3;
    let mut samples = mono.iter().copied().chain(iter::repeat(0.0));
    for n in 0..blocks as i64 {
        let block = samples.by_ref().take(AAC_FRAME as usize);
        let block: Vec<f32> = block.flat_map(|s| iter::repeat_n(s, channels)).collect();
        encoder.encode(&block, n * AAC_FRAME, &mut packets)?;
    }
    Ok((encoder.params(), packets))
}

/// Has `kairo-verify` judge the clip with its profile `test`, which knows every picture and beep.
/// Only what M3's gate asks for (docs/milestones/M3.md) makes the step fail. The profile asks for
/// more, and the report has its verdict too, with whatever the clip missed: Windows' own encoder
/// leaves the colours out of its stream, for example.
fn judge(file: &Path, synth: &Synth, said: &Said) -> Result<(), String> {
    let mut expect = synth.expect(true);
    expect
        .tracks
        .retain(|t| SOUND.iter().any(|sound| sound.title() == t.title));
    let plan = Plan::new(Profile::Test, false, Some(expect)).map_err(|e| e.0)?;
    let mut source = File::open(file).map_err(|e| format!("can't read the clip: {}", e.kind()))?;
    let report = check_with(&mut source, CLIP, &plan, Some(&mut Linked::new(file)));

    said.set("test_profile", report.verdict.to_string());
    let all = &report.summary;
    let lines = [&all.container, &all.video, &all.audio, &all.content];
    said.set("says", json!(lines));
    let check = |id| report.checks.iter().find(|c| c.id == id);
    said.set("headers", check("video.params").map(|c| c.value.clone()));
    said.set("av_offset", check("av.offset").map(|c| c.detail.clone()));
    let missed: Vec<_> = report
        .checks
        .iter()
        .filter(|c| !matches!(c.status, Status::Pass | Status::Skip))
        .collect();
    let line = |c: &&kairo_verify::checks::Finding| format!("{}: {}", c.id, c.detail);
    said.set("missed", missed.iter().map(line).collect::<Vec<_>>());
    let gate = missed
        .iter()
        .filter(|c| c.status != Status::Warn && GATE_M3_CHECKS.contains(&c.id))
        .map(line);
    let wrong: Vec<String> = report.error.into_iter().chain(gate).collect();
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!("kairo-verify: {}", wrong.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{self, Command};

    /// Behind a start that hangs, FFmpeg would have the next one wait for good.
    #[test]
    fn amd_s_encoder_isn_t_tried_again_after_a_start_that_never_came_back() {
        let card = Card::open(Device::Software).unwrap();
        let _start = AMD_STARTS.lock().unwrap();
        for frames in [Frames::Textures, Frames::Memory] {
            let picture = |_| Err("it opened".to_owned());
            let how = (Encoder::Amf, frames);
            let session = card.session(how, (1, SIZE), false, picture, &Said::new());
            let error = session.err().unwrap();
            assert!(error.starts_with("not tried: "), "{error}");
        }
    }

    /// `pc run engine-probe`, which nobody can test on the PC before the evening it runs there.
    #[test]
    fn the_job_asks_for_amd_s_encoder_and_ends_after_the_probe_s_own_limit() {
        let job = include_str!("../../../tools/mac/jobs/engine-probe.json");
        let job = kairo_core::job::parse_job(job.as_bytes()).unwrap();
        assert_eq!(job.id, "engine-probe");
        assert_eq!(job.cmd[0], r"C:\kairo\bin\current\kairo-engine.exe");
        let Command::Probe(setup) = cli::parse(&job.cmd[1..]).unwrap() else {
            panic!("no probe");
        };
        // The only place where a program of the owner's own account may write (bootstrap.ps1).
        let folder = r"C:\kairo\logs\engine-probe";
        let expected = Setup {
            out: folder.into(),
            encoder: Encoder::Amf,
            frames: Frames::Textures,
            device: Device::Monitor,
        };
        assert_eq!(setup, expected);
        // The owner's first touch stops it, and so does a game (docs/milestones/M1.md, "Limits").
        assert!(job.abort_on_input && !job.game_stops_off_owner_present);
        assert!(job.max_seconds >= (LIMITS.1 + LIMITS.0).as_secs() + 20);
    }
}
