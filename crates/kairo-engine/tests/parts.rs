// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder's parts one after the other, without its threads: a clip of the made-up game from
//! the converter, both encoders, the replay ring and the file writer passes the M3 gate
//! (docs/milestones/M3.md). What fails here is a part's fault; what fails only in `made_up.rs` is
//! the way they are joined.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

#[expect(dead_code, reason = "made_up.rs uses the live half")]
mod kit;

use std::time::Instant;

use kairo_core::ring::{self, AAC_FRAME, Ring};
use kairo_core::testsig::Tone;
use kairo_core::timeline::{self, FrameRate, HNS_PER_SECOND, SAMPLE_RATE};
use kairo_encode::aac::{AacEncoder, silent_packet};
use kairo_encode::mux::{Track, write_clip};
use kairo_encode::settings::{Encoder, Frames, VideoSettings};
use kairo_encode::video::open_video;
use kairo_engine::parts::Pictures;
use kairo_gpu::Gpu;
use kairo_gpu::convert::Converter;
use kairo_gpu::lock::GpuLock;
use kairo_verify::Verdict;
use kit::{Show, judged};

const RATE: FrameRate = FrameRate::Fps60;
/// What is recorded, in seconds: the gate's 30, the second the clip may start early, and one after
/// the press.
const SECONDS: i64 = 33;
/// The sound tracks: their names, channels and bits a second (docs/PLAN.md §2.3).
const SOUND: [(&str, usize, u32); 3] = [
    ("Mix", 2, 160_000),
    ("Game", 2, 160_000),
    ("Mic", 1, 128_000),
];

#[test]
fn a_clip_from_all_parts_passes_the_gate() {
    let show = Show::start();
    // The recorder starts a while after the game, and between two of its pictures.
    let start_hns = show.start_hns + 4_100_000;
    let pressed = (SECONDS - 1) * RATE.hz();
    let silent = SOUND.map(|(_, channels, bits)| silent_packet(channels, bits).unwrap());
    let keep = ring::keep_ticks(30, 0, RATE);
    let mut ring = Ring::new(RATE, silent.to_vec(), keep, usize::MAX).unwrap();
    let mut packets = Vec::new();

    let began = Instant::now();
    let gpu = Gpu::software().unwrap();
    let lock = GpuLock::new();
    let settings = VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size: (1_280, 720),
        rate: RATE,
        bit_rate: 25_000_000,
        peak: 50_000_000,
    };
    let (pool, mut encoder) = open_video(&gpu, &lock, &settings).unwrap();
    let mut converter = Converter::new(&gpu, &lock, settings.size).unwrap();
    let mut painter = show.painter(&gpu).unwrap();
    for tick in 0..SECONDS * RATE.hz() {
        let picture = show.frame_at(timeline::deadline_hns(tick, start_hns, RATE));
        painter.paint(picture, 0).unwrap();
        let mut frame = pool.take().unwrap();
        let texture = painter.texture(0).unwrap();
        let shape = painter.shape();
        converter
            .convert(texture, shape, frame.nv12().unwrap())
            .unwrap();
        encoder.encode(frame, tick, &mut packets).unwrap();
        packets
            .drain(..)
            .for_each(|packet| ring.push_video(0, packet).unwrap());
    }
    encoder.finish(&mut packets).unwrap();
    packets
        .drain(..)
        .for_each(|packet| ring.push_video(0, packet).unwrap());
    let picture_took = began.elapsed();

    let began = Instant::now();
    let mut params = vec![encoder.params().unwrap()];
    for (track, (title, channels, bits)) in SOUND.into_iter().enumerate() {
        let mut encoder = AacEncoder::new(channels, bits).unwrap();
        for pts in (0..SECONDS * SAMPLE_RATE).step_by(AAC_FRAME as usize) {
            let from_hns = start_hns + pts * HNS_PER_SECOND / SAMPLE_RATE;
            let heard = |tone| show.heard(tone, from_hns, AAC_FRAME);
            let samples = match title {
                "Game" => heard(Tone::Game),
                "Mic" => heard(Tone::Mic),
                _ => heard(Tone::Game)
                    .iter()
                    .zip(heard(Tone::Mic))
                    .map(|(a, b)| a + b)
                    .collect(),
            };
            let block: Vec<f32> = samples.iter().flat_map(|&s| vec![s; channels]).collect();
            encoder.encode(&block, pts, &mut packets).unwrap();
            packets
                .drain(..)
                .for_each(|packet| ring.push_audio(track, packet).unwrap());
        }
        params.push(encoder.params());
    }
    let sound_took = began.elapsed();

    let plan = ring.plan_cut(pressed, 30 * RATE.hz(), 0).unwrap();
    assert!(ring.ready(&plan, pressed));
    let clip = ring.snapshot(&plan).unwrap();
    let titles = ["Video"].into_iter().chain(SOUND.map(|(title, ..)| title));
    let tracks: Vec<Track<'_>> = titles
        .zip(&params)
        .map(|(title, params)| Track { title, params })
        .collect();
    let folder = std::env::temp_dir().join(format!("kairo-engine-parts-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("clip.mp4");
    let began = Instant::now();
    write_clip(&file, &tracks, &clip, "Kairo test").unwrap();
    let file_took = began.elapsed();

    let pressed_hns = timeline::deadline_hns(pressed, start_hns, RATE);
    let until_hns = start_hns + SECONDS * HNS_PER_SECOND;
    let report = judged(&show, &file, pressed_hns, until_hns);
    let _ = std::fs::remove_dir_all(&folder);
    eprintln!("{}", report.to_text());
    eprintln!(
        "{SECONDS} s of picture in {picture_took:.1?}, sound in {sound_took:.1?}, file in {file_took:.1?}"
    );
    assert_eq!(report.verdict, Verdict::Pass, "{:?}", report.error);
}
