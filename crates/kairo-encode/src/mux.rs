// SPDX-License-Identifier: GPL-3.0-or-later
//! The MP4 file: the picture and its sound tracks, with the index first and no edit list.
//!
//! **Times.** A clip's sound starts 1,024 to 2,047 samples (21 to 43 ms) before its first picture,
//! since a decoder needs the packet before the one it plays (`kairo_core::cut`). An MP4 can say so
//! with an edit list, but Instagram's rules forbid those (research 06), and a player that ignores
//! the list would play the sound that much too late. Without one, every track starts at 0. So the
//! sound starts at 0, and the first picture stays up until the second one is due. From there on
//! each picture is shown at its sample.
//!
//! FFmpeg does this by itself once it is told to write no edit list. It moves all times by the same
//! amount, so that the first packet it gets is at 0 (`handle_avoid_negative_ts`,
//! `libavformat/mux.c`), and makes each track's first packet last until its second one
//! (`ff_mov_write_packet`, `libavformat/movenc.c`). So the packets have to come in the order of
//! their times, all tracks together. Every time in the file counts samples, so nothing is rounded.
//!
//! **Players.** Picture and sound are together in FFmpeg, in what reads files with it (Chromium, by
//! its source; so Discord too \[Unverified\]), and in Windows' own player (Media Foundation,
//! measured on CI's runner). In Apple's they are not: without an edit list it takes the first 2,112
//! samples of AAC for the encoder's run-in and skips them, so the sound is 44 ms early
//! (AVFoundation, measured on macOS 27.3; phones \[Unverified\]). An edit list that moves nothing
//! cures that and changes nothing for the others, but PLAN has no edit lists; SP8 tries players and
//! phones.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::iter;
use std::path::Path;

use ffmpeg::format::context::Output;
use ffmpeg::packet::{Mut, Ref};
use ffmpeg::{Dictionary, Rational, codec, format};
use ffmpeg_next as ffmpeg;
use ffmpeg_sys_next::av_packet_ref;
use kairo_core::cut::Snapshot;
use kairo_core::timeline::SAMPLE_RATE;

use crate::error::text;
use crate::packet::{Packet, Params};

/// One track of a clip.
#[derive(Clone, Copy)]
pub struct Track<'a> {
    /// Its name, as players show it: `Mix`, `Game`, `Mic`.
    pub title: &'a str,
    /// How it is encoded.
    pub params: &'a Params,
}

/// Keeps FFmpeg's log off standard error for good, since its messages can name a file's path
/// (CLAUDE.md, Privacy). A program calls it once, at its start. The errors that FFmpeg logs still
/// become part of ours ([`crate::video`]).
pub fn quiet() {
    ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Quiet);
}

/// Writes `clip` to `file`, replacing what is there. `tracks` are the picture and then the sound
/// tracks, in the clip's order; players start with the first of these. `tag` names the program that
/// made the clip.
///
/// After an error the file is closed, and it is the caller's to delete.
pub fn write_clip(
    file: &Path,
    tracks: &[Track<'_>],
    clip: &Snapshot<Packet>,
    tag: &str,
) -> Result<(), String> {
    let failed = |e| format!("couldn't write the clip: {}", text(e));
    let mut mp4 = open(file, tracks, clip, tag)?;
    let per_tick = clip.rate.samples_per_tick();
    for (stream, pkt) in clip.interleaved() {
        let unit = if stream == 0 { per_tick } else { 1 };
        let mut packet = shared(&pkt.payload).map_err(failed)?;
        packet.set_stream(stream);
        packet.set_pts(Some(pkt.pts * unit));
        packet.set_dts(Some(pkt.dts * unit));
        packet.set_duration(pkt.dur * unit);
        packet.write(&mut mp4).map_err(failed)?;
    }
    // This also moves the index to the front, which writes the whole file once more.
    mp4.write_trailer().map_err(failed)
}

/// The file with everything but its packets.
fn open(
    file: &Path,
    tracks: &[Track<'_>],
    clip: &Snapshot<Packet>,
    tag: &str,
) -> Result<Output, String> {
    if tracks.len() != 1 + clip.audio.len() {
        return Err(format!(
            "{} tracks for a clip of {}",
            tracks.len(),
            1 + clip.audio.len()
        ));
    }
    // FFmpeg would leave an empty track out without a word, and `ffmpeg-next` panics on a zero.
    let mut packets = tracks
        .iter()
        .zip(iter::once(&clip.video).chain(&clip.audio));
    if let Some((track, _)) = packets.find(|(_, packets)| packets.is_empty()) {
        return Err(format!("the clip's track {} is empty", track.title));
    }
    let path = file.to_str().ok_or("the clip's path isn't Unicode")?;
    if tracks
        .iter()
        .map(|t| t.title)
        .chain([path, tag])
        .any(|text| text.contains('\0'))
    {
        return Err("a zero in the clip's path, tag or titles".to_owned());
    }

    let failed = |e| format!("couldn't start the clip's file: {}", text(e));
    // As `file:`, or FFmpeg could take a path for a web address.
    let mut mp4 = format::output_as(&format!("file:{path}"), "mp4").map_err(failed)?;
    let samples = Rational(1, SAMPLE_RATE as i32);
    for track in tracks {
        let mut stream = mp4.add_stream(codec::Id::None).map_err(failed)?;
        stream.set_parameters(track.params.0.clone());
        stream.set_time_base(samples);
        let mut names = Dictionary::new();
        names.set("title", track.title);
        names.set("handler_name", track.title);
        stream.set_metadata(names);
    }
    let mut about = Dictionary::new();
    about.set("encoding_tool", tag);
    mp4.set_metadata(about);

    let mut options = Dictionary::new();
    options.set("movflags", "+faststart");
    options.set("use_editlist", "0");
    let unknown = mp4.write_header_with(options).map_err(failed)?;
    if let Some((option, _)) = unknown.iter().next() {
        return Err(format!("FFmpeg's MP4 writer has no option {option}"));
    }
    drop(unknown);
    if mp4.streams().any(|stream| stream.time_base() != samples) {
        return Err("FFmpeg's MP4 writer doesn't count in samples".to_owned());
    }
    Ok(mp4)
}

/// A packet of its own on the same bytes, for the file's times.
fn shared(packet: &Packet) -> Result<ffmpeg::Packet, ffmpeg::Error> {
    let mut to = ffmpeg::Packet::empty();
    // SAFETY: both are packets that live through the call. FFmpeg only reads the first one, and
    // adds a reference to its bytes to the second, which is empty.
    match unsafe { av_packet_ref(to.as_mut_ptr(), packet.0.as_ptr()) } {
        0 => Ok(to),
        e => Err(ffmpeg::Error::from(e)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use ffmpeg::{encoder, media};
    use ffmpeg_sys_next::{
        AV_INPUT_BUFFER_PADDING_SIZE, AV_LOG_QUIET, AVColorPrimaries, AVColorRange, AVColorSpace,
        AVColorTransferCharacteristic, av_log_get_level, av_mallocz,
    };
    use kairo_core::ring::{AAC_FRAME, Ring};
    use kairo_core::timeline::FrameRate;
    use kairo_verify::decode::linked::Linked;
    use kairo_verify::ipcm::{BitWriter, Ipcm, nal};
    use kairo_verify::mp4::tracks::{Colr, SampleEntry};
    use kairo_verify::profile::{Plan, Profile};
    use kairo_verify::synth::{AudioTrack, Codec, Format, Synth};
    use kairo_verify::{Clip, Verdict, check_with};

    use super::*;
    use crate::aac::{AacEncoder, silent_packet};
    use crate::packet::{Pkt, kept};
    use crate::video::call;

    const TAG: &str = "Kairo 0.1.0";
    const SOUND: [AudioTrack; 3] = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Mic];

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

    /// An H.264 stream's parameters: its headers, and BT.709 in limited range.
    fn h264(headers: &[u8], width: i32, height: i32) -> Params {
        let mut params = codec::Parameters::new();
        params.set_medium(media::Type::Video);
        params.set_id(codec::Id::H264);
        // SAFETY: nobody else has these parameters, and the headers go into memory that FFmpeg made
        // for them, with the zeros it wants behind them. It frees them with the parameters.
        unsafe {
            let p = &mut *params.as_mut_ptr();
            (p.width, p.height) = (width, height);
            p.extradata = av_mallocz(headers.len() + AV_INPUT_BUFFER_PADDING_SIZE as usize).cast();
            assert!(!p.extradata.is_null());
            p.extradata
                .copy_from_nonoverlapping(headers.as_ptr(), headers.len());
            p.extradata_size = headers.len() as i32;
            p.color_primaries = AVColorPrimaries::AVCOL_PRI_BT709;
            p.color_trc = AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            p.color_space = AVColorSpace::AVCOL_SPC_BT709;
            p.color_range = AVColorRange::AVCOL_RANGE_MPEG;
        }
        Params(params)
    }

    fn picture(bytes: &[u8], tick: i64, key: bool) -> Pkt {
        let mut packet = ffmpeg::Packet::copy(bytes);
        packet.set_pts(Some(tick));
        if key {
            packet.set_flags(ffmpeg::packet::Flags::KEY);
        }
        kept(packet, 1).unwrap()
    }

    /// A ring for pictures and the three sound tracks.
    fn ring(keep_ticks: i64) -> Ring<Packet> {
        let silent = SOUND.map(|t| silent_packet(t.channels().into(), t.kbps() * 1_000).unwrap());
        Ring::new(FrameRate::Fps60, silent.to_vec(), keep_ticks, usize::MAX).unwrap()
    }

    /// `mono` as a track of the ring: encoded on each of its channels, and its parameters.
    fn sound(mono: &[f32], track: AudioTrack) -> (Params, Vec<Pkt>) {
        let channels = track.channels().into();
        let mut encoder = AacEncoder::new(channels, track.kbps() * 1_000).unwrap();
        let mut packets = Vec::new();
        // Three more blocks, since the last packets only come out with them.
        let blocks = mono.len().div_ceil(AAC_FRAME as usize) + 3;
        let mut samples = mono.iter().copied().chain(iter::repeat(0.0));
        for n in 0..blocks as i64 {
            let block = samples.by_ref().take(AAC_FRAME as usize);
            let block: Vec<f32> = block.flat_map(|s| iter::repeat_n(s, channels)).collect();
            encoder.encode(&block, n * AAC_FRAME, &mut packets).unwrap();
        }
        (encoder.params(), packets)
    }

    /// The test signal as the engine records it: a ring with its pictures, lossless, and the three
    /// sound tracks, and the parameters of all four.
    fn recorded(synth: &Synth) -> (Ring<Packet>, Vec<Params>) {
        let Format { width, height, fps } = synth.format;
        let stream = Ipcm::new(width as usize, height as usize, fps, fps).unwrap();
        let mut params = vec![h264(&stream.headers(), width as i32, height as i32)];
        let mut ring = ring(3_600);
        let source = synth.source().unwrap();
        for i in 0..synth.frames() {
            let bytes = stream
                .picture(i, &source.frame(i as usize).unwrap())
                .unwrap();
            ring.push_video(1, picture(&bytes, i as i64, stream.is_idr(i)))
                .unwrap();
        }
        for (n, track) in SOUND.into_iter().enumerate() {
            let (of, packets) = sound(&synth.track_audio(track).render(), track);
            params.push(of);
            packets
                .into_iter()
                .for_each(|p| ring.push_audio(n, p).unwrap());
        }
        (ring, params)
    }

    /// A clip with a picture at each of these ticks and no sound recorded, so that the ring fills
    /// all three tracks with silence, and its parameters. The pictures are noise in H.264's
    /// wrapping, whose headers don't name the colours.
    fn blank(ticks: impl Iterator<Item = i64> + Clone) -> (Snapshot<Packet>, Vec<Params>) {
        let mut sps = BitWriter::default();
        sps.u(8, 66).u(8, 0).u(8, 40); // Baseline, level 4
        sps.ue(0).ue(0).ue(2).ue(1).flag(false); // pictures in order, one of them for reference
        sps.ue(7).ue(5).flag(true).flag(true); // 8 by 6 macroblocks, whole frames
        sps.flag(false).flag(false); // not cropped, and nothing about how to show it
        let unit = |header, bytes: &[u8]| [&[0, 0, 0, 1][..], &nal(header, bytes)].concat();
        let pps = [0xce, 0x38, 0x80]; // every field 0
        let headers = [unit(0x67, &sps.finish()), unit(0x68, &pps)].concat();
        let noise: Vec<u8> = (0..2_000_u32).map(|n| (n * n / 7) as u8).collect();
        let (key, other) = (unit(0x65, &noise), unit(0x41, &noise[..500]));

        let last = ticks.clone().last().unwrap();
        let mut ring = ring(last + 1);
        for tick in ticks {
            let key_due = tick % 60 == 0;
            let pkt = picture(if key_due { &key } else { &other }, tick, key_due);
            ring.push_video(1, pkt).unwrap();
        }
        let clip = ring
            .snapshot(&ring.plan_cut(last, last + 1, 0).unwrap())
            .unwrap();
        let mut params = vec![h264(&headers, 128, 96)];
        params.extend(SOUND.map(|t| sound(&[], t).0));
        (clip, params)
    }

    fn tracks(params: &[Params]) -> Vec<Track<'_>> {
        let titles = iter::once("Video").chain(SOUND.map(AudioTrack::title));
        titles
            .zip(params)
            .map(|(title, params)| Track { title, params })
            .collect()
    }

    /// The file as the clip checker reads it, once its structure has passed.
    fn read(file: &Path) -> Clip {
        let clip = Clip::read(&mut File::open(file).unwrap()).unwrap();
        assert!(clip.problems.is_empty(), "{:?}", clip.problems);
        clip
    }

    /// Lossless pictures and three sound tracks, cut out of the ring as a save does it: the clip
    /// checker's `test` profile passes, and each beep is within 1 ms of its picture.
    #[test]
    fn a_clip_out_of_the_ring_passes_the_checker_with_its_beeps_in_time() {
        let folder = Folder::new("checker");
        let format = Format {
            width: 480,
            height: 270,
            fps: 60,
        };
        let codec = Codec::Ipcm { gop: 60 };
        let synth = Synth {
            format,
            source_hz: 180,
            seconds: 5,
            defect: None,
            hdr: None,
            codec,
        };
        let (ring, params) = recorded(&synth);
        for (first, lead) in [(0, 1_024), (60, 1_920)] {
            let clip = ring
                .snapshot(&ring.plan_cut(299, 299 - first, 0).unwrap())
                .unwrap();
            assert_eq!(
                (clip.audio[0][0].pts, &clip.filled[..]),
                (-lead, &[0; 3][..])
            );
            let file = folder.0.join("clip.mp4");
            write_clip(&file, &tracks(&params), &clip, TAG).unwrap();

            let mut expect = Synth {
                seconds: clip.video.len() as u32 / 60,
                ..synth
            }
            .expect(true);
            expect
                .tracks
                .retain(|t| t.title != AudioTrack::Voice.title());
            let plan = Plan::new(Profile::Test, false, Some(expect)).unwrap();
            let mut decoder = Linked::new(&file);
            let source = &mut File::open(&file).unwrap();
            let report = check_with(source, "clip.mp4", &plan, Some(&mut decoder));
            assert_eq!(report.verdict, Verdict::Pass, "{}", report.to_text());
            let offsets = report.checks.iter().find(|c| c.id == "av.offset").unwrap();
            let of_tracks = offsets.value["tracks"].as_array().unwrap();
            assert_eq!(of_tracks.len(), 3);
            for of in of_tracks {
                for end in ["min_ms", "max_ms"] {
                    assert!(of[end].as_f64().unwrap().abs() <= 1.0, "{of}");
                }
            }
        }
    }

    /// Without an AMD card, AMD's encoder says why in FFmpeg's log, which goes nowhere now, and
    /// still in our error.
    #[test]
    fn a_quiet_ffmpeg_still_says_in_our_errors_what_went_wrong() {
        if std::env::var_os("KAIRO_CI_DESKTOP").is_none() {
            eprintln!(
                "skipped: KAIRO_CI_DESKTOP isn't set, and an AMD card would open its encoder"
            );
            return;
        }
        quiet();
        // SAFETY: only reads FFmpeg's level.
        assert_eq!(unsafe { av_log_get_level() }, AV_LOG_QUIET);
        let amf = encoder::find_by_name("h264_amf").unwrap();
        let mut video = codec::Context::new_with_codec(amf)
            .encoder()
            .video()
            .unwrap();
        video.set_width(640);
        video.set_height(360);
        video.set_format(format::Pixel::NV12);
        video.set_time_base((1, 60));
        let error = call("AMD's encoder", || video.open_as(amf)).err().unwrap();
        assert!(error.contains("amfrt64.dll"), "{error}");
    }

    #[test]
    fn the_file_says_what_it_should_and_not_where_it_was() {
        let folder = Folder::new("about");
        let (clip, params) = blank(0..60);
        let file = folder.0.join("clip.mp4");
        write_clip(&file, &tracks(&params), &clip, TAG).unwrap();
        let movie = read(&file).movie.unwrap();
        // Players start with the tracks that are on, and name them by one of the two.
        let names = movie.tracks.iter().map(|t| {
            let (on, handler) = (t.tkhd.unwrap().flags & 1 == 1, t.hdlr.as_ref().unwrap());
            (on, handler.name.as_str(), t.udta_name.as_deref().unwrap())
        });
        let due = [
            (true, "Video"),
            (true, "Mix"),
            (false, "Game"),
            (false, "Mic"),
        ];
        assert_eq!(
            names.collect::<Vec<_>>(),
            due.map(|(on, name)| (on, name, name))
        );
        let SampleEntry::Visual { colr, .. } = &movie.tracks[0].entries[0] else {
            panic!("no picture");
        };
        let bt709 = Colr::Nclx {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
            reserved: 0,
        };
        assert_eq!(colr[..], [bt709]);
        let bytes = fs::read(&file).unwrap();
        let says = |word: &str| bytes.windows(word.len()).any(|w| w == word.as_bytes());
        assert!(says(TAG));
        for word in ["Lav", "kairo-", "clip.mp4"] {
            assert!(!says(word), "{word}");
        }
    }

    /// Each picture stays up until the next one is due, and the first one for the sound's lead too:
    /// 1,024 samples here, and none without sound.
    #[test]
    fn a_clip_with_a_hole_and_without_sound_is_whole() {
        let folder = Folder::new("hole");
        let (mut clip, params) = blank([0].into_iter().chain(90..150).chain(180..200));
        let silent = clip.audio[0].len();
        assert_eq!(clip.filled, [silent; 3]);
        let file = folder.0.join("clip.mp4");
        for lead in [1_024, 0] {
            write_clip(&file, &tracks(&params)[..=clip.audio.len()], &clip, TAG).unwrap();
            let read = read(&file);
            let times = read.video_samples.iter().map(|s| s.dts as i64);
            let due = clip.video[1..].iter().map(|p| p.pts * 800 + lead);
            assert!(times.eq(iter::once(0).chain(due)));
            for track in &read.movie.unwrap().tracks[1..] {
                assert_eq!(track.stts[..], [(silent as u32, 1_024)]);
            }
            clip.audio.clear();
        }
    }

    #[test]
    fn a_path_may_be_long_and_in_any_script() {
        let folder = Folder::new("path");
        let (clip, params) = blank(0..60);
        // Windows' own form of a path, `\\?\`, too.
        for base in [folder.0.clone(), fs::canonicalize(&folder.0).unwrap()] {
            let deep = base
                .join("Größe ".repeat(30).trim())
                .join("映像".repeat(30));
            fs::create_dir_all(&deep).unwrap();
            let file = deep.join("Überraschung 🎮.mp4");
            assert!(file.to_str().unwrap().encode_utf16().count() > 260);
            write_clip(&file, &tracks(&params), &clip, TAG).unwrap();
            assert_eq!(read(&file).video_samples.len(), 60);
            fs::remove_file(&file).unwrap();
        }
    }

    /// 18,000 pictures and three times 14,000 packets of sound.
    #[test]
    fn five_minutes_are_written_in_seconds_and_stay_as_they_were() {
        let folder = Folder::new("long");
        let (clip, params) = blank(0..18_000);
        let write = |name: &str| {
            let file = folder.0.join(name);
            let started = Instant::now();
            write_clip(&file, &tracks(&params), &clip, TAG).unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{:?}",
                started.elapsed()
            );
            file
        };
        let (once, again) = (write("once.mp4"), write("again.mp4"));
        let read = read(&once);
        assert_eq!(read.video_samples.last().unwrap().dts, 17_999 * 800 + 1_024);
        assert!(fs::read(&once).unwrap() == fs::read(&again).unwrap());
    }

    #[test]
    fn the_file_gets_the_rings_own_bytes() {
        let pkt = picture(&[1, 2, 3], 7, true);
        let packet = shared(&pkt.payload).unwrap();
        let bytes = |packet: &ffmpeg::Packet| packet.data().unwrap().as_ptr();
        assert_eq!(bytes(&packet), bytes(&pkt.payload.0));
        assert!(packet.is_key());
    }

    /// Every error says what is wrong but not where, and leaves no file open.
    #[test]
    fn what_cannot_be_written_is_an_error_without_the_path() {
        let folder = Folder::new("refused");
        let (clip, params) = blank(0..60);
        let (all, file) = (tracks(&params), folder.0.join("clip.mp4"));
        let refused = |file: &Path, tracks: &[Track<'_>], clip: &Snapshot<Packet>, tag: &str| {
            let said = write_clip(file, tracks, clip, tag).unwrap_err();
            assert!(!said.contains("kairo-"), "{said}");
            // Windows deletes no file that is still open.
            assert!(!file.is_file() || fs::remove_file(file).is_ok());
            said
        };
        let changed = |change: fn(&mut Snapshot<Packet>)| {
            let mut clip = clip.clone();
            change(&mut clip);
            refused(&file, &all, &clip, TAG)
        };
        assert_eq!(
            changed(|c| c.audio[1].clear()),
            "the clip's track Game is empty"
        );
        assert_eq!(
            changed(|c| c.video.clear()),
            "the clip's track Video is empty"
        );
        let said = refused(&file, &all[..3], &clip, TAG);
        assert_eq!(said, "3 tracks for a clip of 4");
        let said = refused(&file, &all, &clip, "Kai\0ro");
        assert_eq!(said, "a zero in the clip's path, tag or titles");
        let said = refused(&folder.0.join("gone").join("clip.mp4"), &all, &clip, TAG);
        assert_eq!(
            said,
            "couldn't start the clip's file: No such file or directory"
        );
        let said = refused(&folder.0, &all, &clip, TAG);
        assert!(
            said.starts_with("couldn't start the clip's file: "),
            "{said}"
        );
        // Half way: a packet that is due before it can be decoded, and an empty one.
        let said = changed(|c| c.audio[0][30].pts -= 1);
        assert_eq!(said, "couldn't write the clip: Invalid argument");
        let said = changed(|c| c.video[30].payload = Packet(ffmpeg::Packet::empty().into()));
        assert!(said.starts_with("couldn't write the clip: "), "{said}");
    }
}
