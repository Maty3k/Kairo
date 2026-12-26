// SPDX-License-Identifier: GPL-3.0-or-later
//! Saves of real pictures and sound, which are decoded again. FFmpeg is only there on Windows.

#![cfg(windows)]

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::ops::{ControlFlow, RangeInclusive};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::AtomicU32;

use kairo_core::timeline::{FrameRate, HNS_PER_SECOND, SAMPLE_RATE, deadline_hns};
use kairo_encode::aac::{AacEncoder, silent_packet};
use kairo_encode::mux;
use kairo_encode::packet::{Packet, Params, picture};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_rpc::{MissingSound, ShortenedReason, Track};
use kairo_verify::decode::linked::Linked;
use kairo_verify::decode::{Decoder, Picture};
use kairo_verify::ipcm::Ipcm;
use kairo_verify::mutate::{Op, mutate};
use kairo_verify::profile::{Plan, Profile};
use kairo_verify::synth::{AudioTrack, Codec, Format, Synth};
use kairo_verify::{Verdict, check_with};
use kairo_window::platform::now_hns;

use super::real::Real;
use super::tests::{Folder, left_by_another};
use super::*;
use crate::parts::Store;
use crate::sound::{SoundTrack, TRACKS};
use crate::store::Replay;

const SIZE: (u32, u32) = (64, 48);
const BLOCK: i64 = 1_024;

fn settings(size: (u32, u32)) -> VideoSettings {
    VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size,
        rate: FrameRate::Fps60,
        bit_rate: 20_000_000,
        peak: 40_000_000,
    }
}

/// A recording of small lossless pictures that show their tick, with three tracks of sound.
struct Show {
    replay: Arc<Replay>,
    start_hns: i64,
    epoch: u32,
    stream: Ipcm,
    /// The next picture's place in its encoder's stream.
    index: u64,
    /// The next picture's tick.
    tick: i64,
    sound: Vec<AacEncoder>,
    /// The next block of sound.
    block: i64,
}

impl Show {
    /// It began `seconds` ago.
    fn new(seconds: i64) -> Show {
        Show::since(now_hns() - seconds * HNS_PER_SECOND)
    }

    fn since(start_hns: i64) -> Show {
        let mut show = Show {
            replay: Arc::new(Replay::new(start_hns, &settings(SIZE), 60).unwrap()),
            start_hns,
            epoch: 0,
            stream: Ipcm::new(64, 48, 60, 60).unwrap(),
            index: 0,
            tick: 0,
            sound: TRACKS
                .iter()
                .map(|t| AacEncoder::new(t.channels, t.bit_rate).unwrap())
                .collect(),
            block: 0,
        };
        show.new_encoder(60);
        show
    }

    /// An encoder that says it makes `fps` pictures a second, so that its headers are its own.
    fn new_encoder(&mut self, fps: u32) -> &mut Show {
        self.stream = Ipcm::new(64, 48, fps, 60).unwrap();
        (self.epoch, self.index) = (self.epoch + 1, 0);
        let params = Params::h264(&self.stream.headers(), SIZE.0, SIZE.1).unwrap();
        self.replay.begin(self.epoch, params);
        self
    }

    fn record(&mut self, ticks: i64) -> &mut Show {
        for _ in 0..ticks {
            let bytes = self.stream.picture(self.index, &shows(self.tick)).unwrap();
            let key = self.stream.is_idr(self.index);
            let packet = picture(&bytes, self.tick, key).unwrap();
            self.replay.picture(self.epoch, packet);
            (self.index, self.tick) = (self.index + 1, self.tick + 1);
        }
        // The sound's encoder holds back two blocks.
        while self.block * BLOCK < self.tick * 800 + 3 * BLOCK {
            let mut out = Vec::new();
            for (track, encoder) in self.sound.iter_mut().enumerate() {
                let tone = (0..BLOCK).flat_map(|n| {
                    let at = (self.block * BLOCK + n) as f32 / SAMPLE_RATE as f32;
                    let level = (at * 440.0 * std::f32::consts::TAU).sin() * 0.03;
                    std::iter::repeat_n(level, TRACKS[track].channels)
                });
                let tone: Vec<f32> = tone.collect();
                encoder.encode(&tone, self.block * BLOCK, &mut out).unwrap();
                out.drain(..).for_each(|p| self.replay.sound(track, p));
            }
            self.block += 1;
        }
        self
    }

    /// Recording is on hold for `ticks`. The encoders stay.
    fn pause(&mut self, ticks: i64) -> &mut Show {
        self.tick += ticks;
        self.block = self.block.max(self.tick * 800 / BLOCK);
        self
    }

    /// When tick `tick` was due.
    fn at(&self, tick: i64) -> i64 {
        deadline_hns(tick, self.start_hns, FrameRate::Fps60)
    }

    fn saver(&self, folder: &Folder) -> (Saver, Receiver<News>) {
        let (tell, news) = mpsc::channel();
        let tell = move |news| _ = tell.send(news);
        let replay = Arc::clone(&self.replay);
        let saver = Saver::start(replay, folder.0.clone(), "Kairo", tell).unwrap();
        (saver, news)
    }
}

/// The picture of tick `tick`: its brightness and its blue say which.
fn shows(tick: i64) -> Picture {
    let (fine, coarse) = (16 + (tick % 200) as u8, 16 + (tick / 200) as u8);
    let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
    Picture {
        width,
        height,
        y: vec![fine; width * height],
        cb: vec![coarse; width * height / 4],
        cr: vec![128; width * height / 4],
    }
}

/// The ticks that the pictures in a file show.
fn ticks(file: &Path) -> Vec<i64> {
    let mut ticks = Vec::new();
    let stats = Linked::new(file)
        .video(&mut |_, planes| {
            let (fine, coarse) = (planes.y_row(20)[30], planes.cb_row(10)[15]);
            ticks.push(i64::from(coarse - 16) * 200 + i64::from(fine - 16));
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!((stats.errors, stats.frames), (0, ticks.len()));
    ticks
}

fn saved(news: &Receiver<News>) -> ClipSaved {
    match news.recv_timeout(Duration::from_secs(30)).unwrap() {
        News::Saved(clip) => clip,
        other => panic!("{other:?}"),
    }
}

/// The pictures of the clip checker's test signal, and three tracks with its beeps, go through the
/// real recorder's store and come out of the file unharmed, each beep on its picture.
#[test]
fn a_saved_clip_passes_the_clip_checker() {
    let folder = Folder::new("checker");
    let format = Format {
        width: 480,
        height: 270,
        fps: 60,
    };
    let synth = Synth {
        format,
        source_hz: 180,
        seconds: 5,
        defect: None,
        hdr: None,
        codec: Codec::Ipcm { gop: 60 },
    };
    let start_hns = now_hns() - 10 * HNS_PER_SECOND;
    let replay = Arc::new(Replay::new(start_hns, &settings((480, 270)), 30).unwrap());
    let store: Arc<dyn Store> = Arc::clone(&replay) as _;
    let stream = Ipcm::new(480, 270, 60, 60).unwrap();
    let params = Params::h264(&stream.headers(), 480, 270).unwrap();
    store.begin(1, params);
    let source = synth.source().unwrap();
    for i in 0..synth.frames() {
        let bytes = stream
            .picture(i, &source.frame(i as usize).unwrap())
            .unwrap();
        store.picture(1, picture(&bytes, i as i64, stream.is_idr(i)).unwrap());
    }
    let tracks = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Mic];
    for (n, track) in tracks.into_iter().enumerate() {
        assert_eq!(track.title(), TRACKS[n].title);
        let mut encoder = AacEncoder::new(TRACKS[n].channels, TRACKS[n].bit_rate).unwrap();
        let mut mono = synth.track_audio(track).render();
        mono.resize(mono.len().next_multiple_of(1_024) + 3 * 1_024, 0.0);
        let mut packets = Vec::new();
        for (block, mono) in mono.chunks(1_024).enumerate() {
            let samples = mono
                .iter()
                .flat_map(|&s| std::iter::repeat_n(s, TRACKS[n].channels));
            let samples: Vec<f32> = samples.collect();
            encoder
                .encode(&samples, block as i64 * BLOCK, &mut packets)
                .unwrap();
        }
        packets.into_iter().for_each(|p| store.sound(n, p));
    }
    assert_eq!(replay.counts().refusal, None);

    let (tell, news) = mpsc::channel();
    let tell = move |news| _ = tell.send(news);
    let saver = Saver::start(replay, folder.0.clone(), "Kairo", tell).unwrap();
    // The last picture's tick, and three seconds: the clip starts on the keyframe at 1 s.
    let pressed = deadline_hns(299, start_hns, FrameRate::Fps60);
    saver.save("job".to_owned(), 3, pressed);
    let clip = saved(&news);
    saver.stop();
    assert_eq!((clip.duration_ms, clip.shortened), (4_000, None));
    assert_eq!(clip.missing_sound, []);

    let file = folder.0.join(&clip.file_name);
    let mut expect = Synth {
        seconds: 4,
        ..synth
    }
    .expect(true);
    expect
        .tracks
        .retain(|t| TRACKS.iter().any(|of| of.title == t.title));
    let plan = Plan::new(Profile::Test, false, Some(expect)).unwrap();
    let mut decoder = Linked::new(&file);
    let source = &mut File::open(&file).unwrap();
    let report = check_with(source, "clip.mp4", &plan, Some(&mut decoder));
    assert_eq!(report.verdict, Verdict::Pass, "{}", report.to_text());
    // The file says which Kairo wrote it, near its start.
    let mut start = [0; 65_536];
    source.seek(SeekFrom::Start(0)).unwrap();
    source.read_exact(&mut start).unwrap();
    let tag = concat!("Kairo ", env!("CARGO_PKG_VERSION")).as_bytes();
    assert!(start.windows(tag.len()).any(|bytes| bytes == tag));
}

/// Presses before, in and after a pause, and around an encoder that starts again: each file has
/// the pictures that it should have, in order, and its own encoder's headers.
#[test]
fn a_clip_has_the_pictures_of_its_press() {
    use ShortenedReason::{JustStarted, Paused, Restarted};
    let folder = Folder::new("presses");
    let mut show = Show::new(60);
    // 0 to 899, a pause of 10 s in the middle of a GOP, 1530 to 1989, a new encoder until 2289.
    show.record(930).pause(600).record(460);
    let old = show.stream.headers();
    show.new_encoder(30).record(300);
    let new = show.stream.headers();
    assert_ne!(old, new);
    assert_eq!(show.replay.counts().refusal, None);
    let (saver, news) = show.saver(&folder);

    let cases: [(&str, i64, u32, RangeInclusive<i64>, _); 7] = [
        ("before the pause", 700, 5, 360..=700, None),
        ("in the pause", 1_300, 5, 600..=929, None),
        // The encoder goes on after the pause, so the clip starts at its next keyframe.
        ("after the pause", 1_800, 10, 1_560..=1_800, Some(Paused)),
        ("in the first seconds", 200, 10, 0..=200, Some(JustStarted)),
        (
            "at the old encoder's last picture",
            1_989,
            3,
            1_800..=1_989,
            None,
        ),
        (
            "after the new encoder began",
            2_100,
            5,
            1_990..=2_100,
            Some(Restarted),
        ),
        ("later", 2_289, 2, 2_110..=2_289, None),
    ];
    for (n, (what, tick, seconds, pictures, why)) in cases.into_iter().enumerate() {
        saver.save(n.to_string(), seconds, show.at(tick));
        let clip = saved(&news);
        assert_eq!(clip.job_id, n.to_string());
        let file = folder.0.join(&clip.file_name);
        let from_new = *pictures.start() >= 1_990;
        assert_eq!(ticks(&file), pictures.collect::<Vec<_>>(), "{what}");
        assert_eq!(clip.shortened.map(|s| s.reason), why, "{what}");
        assert_eq!(clip.missing_sound, [], "{what}");
        let read = kairo_verify::Clip::read(&mut File::open(&file).unwrap()).unwrap();
        let sps = &read.avcc.unwrap().sps[0];
        let has = |headers: &[u8]| headers.windows(sps.len()).any(|bytes| bytes == sps);
        assert_eq!((has(&old), has(&new)), (!from_new, from_new), "{what}");
        assert_eq!(read.movie.unwrap().tracks.len(), 4);
    }
    saver.stop();
}

/// Another part's test moves the whole recorder's time.
#[test]
fn the_saver_goes_by_the_clock_that_it_is_given() {
    fn tomorrow() -> i64 {
        now_hns() + 24 * 3_600 * HNS_PER_SECOND
    }
    let folder = Folder::new("clock");
    let mut show = Show::since(tomorrow() - 10 * HNS_PER_SECOND);
    show.record(600);
    let (tell, news) = mpsc::channel();
    let tell = move |news| _ = tell.send(news);
    let replay = Arc::clone(&show.replay);
    let saver = Saver::start_with(tomorrow, replay, folder.0.clone(), "Kairo", tell).unwrap();
    saver.save("job-1".to_owned(), 5, show.at(599));
    // From the keyframe at 4 s on.
    assert_eq!(saved(&news).duration_ms, 6_000);
    saver.stop();
}

/// The microphone comes 2 seconds late, and nothing else is heard: the file is whole, and the answer
/// says what is missing.
#[test]
fn silence_stands_in_for_lost_sound() {
    let folder = Folder::new("silence");
    let mut show = Show::new(30);
    show.record(300);
    let (other, tick) = (Show::new(30), show.tick);
    let replay = Arc::clone(&other.replay);
    for n in 0..tick {
        let bytes = show.stream.picture(n as u64, &shows(n)).unwrap();
        replay.picture(1, picture(&bytes, n, n % 60 == 0).unwrap());
    }
    // Only the microphone, from 2 s on, on the grid that starts at sample 0.
    let mut mic = AacEncoder::new(1, 128_000).unwrap();
    let mut packets = Vec::new();
    let tone: Vec<f32> = (0..BLOCK)
        .map(|n| if n % 64 < 32 { 0.2 } else { -0.2 })
        .collect();
    for block in 94..300 * 800 / BLOCK + 3 {
        mic.encode(&tone, block * BLOCK, &mut packets).unwrap();
    }
    packets.into_iter().for_each(|p| replay.sound(2, p));
    let (saver, news) = other.saver(&folder);
    saver.save("job".to_owned(), 5, other.at(299));
    let clip = saved(&news);
    saver.stop();
    let missing = |track, missing_ms| MissingSound { track, missing_ms };
    // 234.4 packets for the two tracks that never came. The encoder puts one packet in front of the
    // microphone's first block, number 94.
    let due = [
        missing(Track::Mix, 5_013),
        missing(Track::Game, 5_013),
        missing(Track::Mic, 1_984),
    ];
    assert_eq!(clip.missing_sound, due);
    let file = folder.0.join(&clip.file_name);
    assert_eq!(ticks(&file), (0..300).collect::<Vec<_>>());
    for (n, track) in TRACKS.iter().enumerate() {
        let mut sound: Vec<f32> = Vec::new();
        let stats = Linked::new(&file).audio(n, track.channels, &mut |samples| {
            sound.extend(samples);
            ControlFlow::Continue(())
        });
        assert_eq!(stats.unwrap().errors, 0);
        let loudest = |from_ms: usize, to_ms: usize| {
            let part = &sound[from_ms * 48 * track.channels..to_ms * 48 * track.channels];
            part.iter()
                .fold(0.0, |max: f32, sample| max.max(sample.abs()))
        };
        let (before, after) = (loudest(0, 1_900), loudest(2_100, 5_000));
        assert!(before < 0.001, "{} {before}", track.title);
        let heard = track.track == Track::Mic;
        assert_eq!(after > 0.1, heard, "{} {after}", track.title);
        assert!(heard || after < 0.001, "{} {after}", track.title);
    }
}

/// What the check says of these bytes.
fn check(mut bytes: &[u8], pictures: Option<usize>) -> Result<(), Unfinished> {
    check::check(&mut bytes, pictures)
}

/// Why the file is bad.
fn wrong(bytes: &[u8], pictures: Option<usize>) -> String {
    match check(bytes, pictures) {
        Err(Unfinished::Bad(why)) => why,
        other => panic!("{other:?}"),
    }
}

/// The bytes of a clip with `pictures` pictures.
fn clip(folder: &Folder, pictures: i64) -> Vec<u8> {
    let mut show = Show::new(20);
    show.record(600);
    let (saver, news) = show.saver(folder);
    saver.save("job".to_owned(), (pictures / 60 - 1) as u32, show.at(599));
    let file = folder.0.join(saved(&news).file_name);
    saver.stop();
    let bytes = fs::read(&file).unwrap();
    fs::remove_file(file).unwrap();
    bytes
}

/// What `kairo-verify` says of a file that FFmpeg wrote, and of what can go wrong with it.
#[test]
fn a_good_file_passes_its_check_and_broken_ones_do_not() {
    let good = clip(&Folder::new("broken"), 600);
    assert_eq!(check(&good, Some(600)), Ok(()));
    assert_eq!(check(&good, None), Ok(()));
    let said = wrong(&good, Some(601));
    assert!(said.starts_with("duration: "), "{said}");

    let broken = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        let said = wrong(&bytes, None);
        assert_eq!(wrong(&bytes, Some(600)), said);
        said
    };
    // The index was moved to the front, but from the middle on the packets weren't moved with it.
    let said = broken(&|bytes| shift(bytes));
    assert!(said.starts_with("video.params: sample "), "{said}");
    // The start of the last picture is zeros.
    let said = broken(&|bytes| {
        let end = bytes.len();
        bytes[end - 60_000..end - 10_000].fill(0);
    });
    assert!(said.starts_with("video.params: sample "), "{said}");
    // The index is still at the end.
    let said = broken(&|bytes| {
        let mut out = Vec::new();
        mutate(&mut &bytes[..], &Op::UndoFaststart, &mut out).unwrap();
        *bytes = out;
    });
    assert!(said.starts_with("container.faststart: "), "{said}");
}

/// Moves the second half of a file back, as if it had never been moved forward.
fn shift(bytes: &mut [u8]) {
    let half = bytes.len() / 2;
    bytes.copy_within(half.., half - 30_000);
}

/// Kairo may have been updated since the file was left behind, and more sound tracks are planned.
#[test]
fn a_file_with_the_tracks_of_another_version_is_whole() {
    let folder = Folder::new("tracks");
    let voice = SoundTrack {
        title: "Voice chat",
        ..TRACKS[1]
    };
    let tracks = [&TRACKS[..], &[voice]].concat();
    let silent = tracks
        .iter()
        .map(|t| silent_packet(t.channels, t.bit_rate).unwrap());
    let buffer = Buffer::with(silent.collect(), 0, &settings(SIZE), 30).unwrap();
    let stream = Ipcm::new(64, 48, 60, 60).unwrap();
    let params = Params::h264(&stream.headers(), SIZE.0, SIZE.1).unwrap();
    buffer.begin(1, params);
    for n in 0..120 {
        let bytes = stream.picture(n, &shows(n as i64)).unwrap();
        buffer.picture(1, picture(&bytes, n as i64, stream.is_idr(n)).unwrap());
    }
    let last = deadline_hns(119, 0, FrameRate::Fps60);
    let clip = Arc::new(buffer).plan(1, last).unwrap().take().unwrap();
    let encoder = |t: &SoundTrack| AacEncoder::new(t.channels, t.bit_rate).unwrap();
    let sound: Vec<Params> = tracks.iter().map(|t| encoder(t).params()).collect();
    let titles = ["Video"].into_iter().chain(tracks.iter().map(|t| t.title));
    let params = [&clip.params].into_iter().chain(&sound);
    let tracks = titles.zip(params);
    let tracks: Vec<_> = tracks
        .map(|(title, params)| mux::Track { title, params })
        .collect();
    let file = folder.0.join("clip.mp4");
    mux::write_clip(&file, &tracks, &clip.packets, "Kairo").unwrap();
    let bytes = fs::read(file).unwrap();
    assert_eq!(check(&bytes, None), Ok(()));
    let said = wrong(&bytes, Some(clip.packets.video.len()));
    assert!(said.starts_with("tracks.layout: "), "{said}");
}

/// An engine can end at any moment of a save. What it leaves must not pass for a whole clip, and
/// nobody knows then how many pictures it should have.
///
/// FFmpeg writes `ftyp`, 8 bytes of `free`, and an `mdat` whose length is 0 until all packets are
/// in it. Then it moves everything behind `ftyp` back by the length of the index, from the front to
/// the end, and at last it writes the index over what was there. The length of the index comes last
/// of all, and is 0 until then.
#[test]
fn a_file_that_was_cut_off_is_never_taken_for_a_whole_one() {
    let good = clip(&Folder::new("cut off"), 300);
    let size = |at: usize| u32::from_be_bytes(good[at..at + 4].try_into().unwrap()) as usize;
    let kind = |at: usize| &good[at + 4..at + 8];
    let front = size(0);
    let index = size(front);
    let (moved, mdat) = (front + index, front + index + 8);
    assert_eq!((kind(0), kind(front)), (&b"ftyp"[..], &b"moov"[..]));
    assert_eq!((kind(moved), kind(mdat)), (&b"free"[..], &b"mdat"[..]));
    assert_eq!(mdat + size(mdat), good.len());

    let step = |length: usize| (0..length).step_by(length / 300);
    let bad = |bytes: &[u8], when: &str| {
        let found = check(bytes, None);
        assert!(
            matches!(found, Err(Unfinished::Bad(_))),
            "{when}: {found:?}"
        );
    };
    // Before the move.
    let mut before = [&good[..front], &good[moved..]].concat();
    before[front + 8..front + 12].fill(0);
    for cut in step(before.len()) {
        bad(&before[..cut], "while the packets were written");
    }
    bad(&before, "with all the packets");
    // In the move, up to its end.
    let mut moving = [&good[..front], &good[moved..]].concat();
    bad(&moving, "before the move");
    let length = moving.len();
    moving.resize(good.len(), 0);
    for done in step(good.len() - moved).chain([good.len() - moved]) {
        moving[moved..moved + done].copy_from_slice(&good[moved..moved + done]);
        let written = length.max(moved + done);
        bad(&moving[..written], "in the move");
    }
    // While the index is written.
    for done in step(index).chain([index]) {
        moving[front..front + done].copy_from_slice(&good[front..front + done]);
        moving[front..front + done.min(4)].fill(0);
        bad(&moving, "while the index was written");
    }
    moving[front..front + 4].copy_from_slice(&good[front..front + 4]);
    assert_eq!(moving, good);
    // A finished file that lost its end, or whose end never got to the disk.
    for cut in step(good.len()).chain([good.len() - 1]) {
        bad(&good[..cut], "cut");
    }
    let last_picture = good.len() - 20_000;
    for cut in step(last_picture) {
        let mut bytes = good.clone();
        bytes[cut..].fill(0);
        bad(&bytes, "zeros from here on");
    }
    assert_eq!(check(&good, None), Ok(()));
}

/// The real steps, and then something happens to the new file.
struct Then<F> {
    real: Real,
    then: F,
}

impl<F: Fn(&Path) + Send + 'static> Steps<Packet, Params> for Then<F> {
    fn begin(&self) {
        self.real.begin();
    }

    fn write(&self, file: &Path, clip: &Clip<Packet, Params>) -> Result<(), String> {
        self.real.write(file, clip)?;
        (self.then)(file);
        Ok(())
    }
}

/// Saves the last 5 of the show's 10 seconds, with `patience` and with `then` after each writing.
fn save_and(
    show: &Show,
    folder: &Folder,
    patience: Duration,
    then: impl Fn(&Path) + Send + 'static,
) -> News {
    let (tell, news) = mpsc::channel();
    let setup = Setup {
        folder: folder.0.clone(),
        name: "Kairo".to_owned(),
        steps: Then {
            real: Real::new().unwrap(),
            then,
        },
        clock: now_hns,
        stamp: platform::stamp,
        hangs: HANGS,
        patience,
    };
    let tell = move |news| _ = tell.send(news);
    let saver = Saver::with(Arc::clone(&show.replay), setup, tell).unwrap();
    saver.save("job".to_owned(), 5, show.at(599));
    let end = news.recv_timeout(Duration::from_secs(30)).unwrap();
    saver.stop();
    end
}

/// The whole way with FFmpeg and `kairo-verify`: one bad file is written again, and two are the end.
#[test]
fn a_damaged_file_is_found_and_written_again() {
    let folder = Folder::new("damaged");
    let mut show = Show::new(20);
    show.record(600);
    for (damaged, good) in [(1, true), (2, false)] {
        let (priority, priorities) = mpsc::channel();
        let left = AtomicU32::new(damaged);
        let damage = move |file: &Path| {
            let _ = priority.send(platform::tests::priority());
            if left.load(Ordering::SeqCst) > 0 {
                left.fetch_sub(1, Ordering::SeqCst);
                let mut bytes = fs::read(file).unwrap();
                shift(&mut bytes);
                fs::write(file, bytes).unwrap();
            }
        };
        match save_and(&show, &folder, PATIENCE, damage) {
            News::Saved(clip) if good => {
                let file = folder.0.join(clip.file_name);
                assert_eq!(ticks(&file), (240..600).collect::<Vec<_>>());
                fs::remove_file(file).unwrap();
            }
            News::Failed(e) if !good => {
                assert_eq!(e.reason, FailedReason::BadFile);
                assert!(e.message.contains("video.params: sample "), "{}", e.message);
                let files = folder.files();
                assert!(files[0].ends_with("_Kairo (damaged).mp4"), "{files:?}");
                fs::remove_file(folder.0.join(&files[0])).unwrap();
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(folder.files().len(), 0);
        // Both files are written below normal priority.
        assert_eq!(priorities.iter().collect::<Vec<_>>(), [-1, -1]);
    }
}

/// Another program opens the new file at once, and lets others only read it, or read and write it.
/// Kairo waits for that. If it takes too long, the clip gets its name from the next engine.
#[test]
fn a_file_that_another_program_holds_is_not_lost() {
    let folder = Folder::new("held");
    let mut show = Show::new(20);
    show.record(600);
    for share in [1, 3] {
        let hold = move |file: &Path| {
            let mut held = OpenOptions::new();
            held.read(true).share_mode(share).open(file).unwrap()
        };
        let briefly = move |file: &Path| {
            let held = hold(file);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(500));
                drop(held);
            });
        };
        let News::Saved(clip) = save_and(&show, &folder, PATIENCE, briefly) else {
            panic!("it was let go after half a second");
        };
        fs::remove_file(folder.0.join(clip.file_name)).unwrap();

        let (keep, kept) = mpsc::channel();
        let for_long = move |file: &Path| keep.send(hold(file)).unwrap();
        let end = save_and(&show, &folder, Duration::from_millis(300), for_long);
        let News::Failed(e) = end else {
            panic!("{end:?}");
        };
        assert!(e.message.contains("(os error 32)"), "{}", e.message);
        drop(kept);
        let files = folder.files();
        assert_eq!(files.len(), 1, "{files:?}");
        let left = folder.0.join(left_by_another(&files[0]));
        fs::rename(folder.0.join(&files[0]), &left).unwrap();

        // Next to a file that the engine didn't finish.
        let half = left.with_file_name(".kairo-1-1-half.mp4.tmp");
        let whole = fs::read(&left).unwrap();
        fs::write(&half, &whole[..whole.len() / 2]).unwrap();
        let (saver, news) = show.saver(&folder);
        let since = Instant::now();
        while left.exists() || half.exists() {
            assert!(since.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(1));
        }
        saver.stop();
        assert_eq!(news.iter().count(), 0);
        let files = folder.files();
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(files[0].ends_with("_Kairo.mp4"), "{files:?}");
        let file = folder.0.join(&files[0]);
        assert_eq!(ticks(&file), (240..600).collect::<Vec<_>>());
        fs::remove_file(file).unwrap();
    }
}
