// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder on a made-up game (docs/milestones/M3.md, "Proof on GitHub's machine", test A).
//! So far: that the game itself is right.

#![cfg(windows)]
// clippy.toml allows this in tests, but Clippy doesn't count the tests' helpers here as such.
#![allow(clippy::unwrap_used)]

#[expect(dead_code, reason = "test A, with the whole recorder, uses the rest")]
mod kit;

use kairo_audio::Event;
use kairo_core::pacer::{Frame, Pacer, SLOTS_NEEDED};
use kairo_core::testsig::{self, Tone};
use kairo_core::timeline::{FrameRate, HNS_PER_SECOND, SAMPLE_RATE};
use kairo_gpu::Gpu;
use kairo_window::platform::now_hns;
use kit::Show;

/// Two seconds of its pictures, taken as the recorder takes them: each tick gets the picture of
/// its time, and no texture that is still needed is painted over.
#[test]
fn each_tick_gets_the_picture_of_its_time() {
    let show = Show::start();
    let gpu = Gpu::software().unwrap();
    let mut pictures = show.pictures()(&gpu).unwrap();
    let start_hns = now_hns();
    let mut pacer = Pacer::new(FrameRate::Fps60, start_hns, 0);
    let (mut shown, mut slots) = (Vec::new(), 0);
    while shown.len() < 120 {
        let until_hns = pacer.next_deadline_hns();
        let held = |slot| pacer.held().any(|id| id == slot);
        if let Some(picture) = pictures.next(until_hns, &held).unwrap() {
            while pacer.is_due(picture.stamp.arr_hns) {
                shown.extend(pacer.tick().frame);
            }
            let id = picture.slot.unwrap();
            assert!(pictures.texture(id).is_some());
            slots = slots.max(id as usize + 1);
            pacer.push(Frame {
                ts_hns: picture.stamp.ts_hns,
                id,
            });
        }
        while pacer.is_due(now_hns()) {
            shown.extend(pacer.tick().frame);
        }
    }
    let stats = pacer.stats();
    eprintln!("{stats:?}, {slots} textures");
    assert!(slots <= SLOTS_NEEDED, "{slots}");
    let log = show.log(now_hns());
    let times: Vec<i64> = log.frames().map(|frame| frame.target_hns).collect();
    let numbers = shown
        .iter()
        .map(|frame| times.binary_search(&frame.ts_hns).unwrap());
    let numbers: Vec<usize> = numbers.collect();
    // A busy machine may lose a few, but none is ever early.
    let steps = numbers
        .windows(2)
        .filter(|two| two[1] == two[0] + 1)
        .count();
    assert!(steps >= 115, "{steps} of 119: {numbers:?}");
    assert!(numbers.is_sorted());
}

/// The sound of one source from its beginning: when it began and its first channel, joined.
fn joined(from: &std::sync::mpsc::Receiver<Event>, channels: usize) -> (i64, Vec<f32>) {
    assert_eq!(from.recv().unwrap(), Event::Open { channels });
    let (mut began, mut heard) = (None, Vec::new());
    while heard.len() < 2 * SAMPLE_RATE as usize {
        let Event::Packet { ts_hns, data, .. } = from.recv().unwrap() else {
            panic!("only packets");
        };
        let began = *began.get_or_insert(ts_hns);
        let due = began + heard.len() as i64 * HNS_PER_SECOND / SAMPLE_RATE;
        assert_eq!(ts_hns, due, "no gap and no overlap");
        assert!(
            now_hns() >= ts_hns + HNS_PER_SECOND / 100,
            "not before it was played"
        );
        heard.extend(data.chunks(channels).map(|frame| frame[0]));
        assert!(
            data.chunks(channels)
                .all(|frame| frame.iter().all(|v| *v == frame[0]))
        );
    }
    (began.unwrap(), heard)
}

/// Both sounds begin where the log and the design say: the game's with the flash, the
/// microphone's a quarter of a second later.
#[test]
fn the_beeps_are_where_the_log_says() {
    let show = Show::start();
    let (game, microphone) = (show.game(), show.microphone());
    let (game_began, game) = joined(&game, 2);
    let (mic_began, mic) = joined(&microphone, 1);
    let log = show.log(now_hns());
    let second = log.beeps().nth(1).unwrap().played_hns.unwrap();
    for (tone, began, heard) in [(Tone::Game, game_began, game), (Tone::Mic, mic_began, mic)] {
        let onset = second - began + i64::from(tone.offset_ms()) * HNS_PER_SECOND / 1_000;
        let onset = onset as f64 / HNS_PER_SECOND as f64;
        let hz = f64::from(tone.hz());
        let away = heard.iter().enumerate().map(|(n, &value)| {
            let t = n as f64 / SAMPLE_RATE as f64 - onset;
            let near = t.abs() < 0.2;
            let want = testsig::tone_burst_at(hz, testsig::BEEP_MS, t);
            if near {
                (f64::from(value) - want).abs()
            } else {
                0.0
            }
        });
        // The noise goes up to −61 dBFS, the beep to −30.
        let away = away.fold(0.0, f64::max);
        assert!(away < 0.001, "{tone:?}: {away}");
        assert!(heard.iter().any(|v| *v > 0.03), "{tone:?} is heard");
    }
}
