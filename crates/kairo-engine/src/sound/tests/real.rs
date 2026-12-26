// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound with FFmpeg's encoders, the replay ring, a clip's file and the thread.

use std::ops::ControlFlow;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::{fs, thread};

use kairo_core::cut::Snapshot;
use kairo_core::ring::{Pkt, Ring};
use kairo_core::timeline::FrameRate;
use kairo_encode::aac::{AacEncoder, silent_packet};
use kairo_encode::mux::{self, write_clip};
use kairo_encode::packet::{self, Packet, Params};
use kairo_verify::decode::Decoder;
use kairo_verify::decode::linked::Linked;
use kairo_window::platform::now_hns;

use super::super::thread::Aac;
use super::*;
use crate::parts::Store;

/// The replay ring as the store. It has the picture of every tick from the start: packets of
/// silence, since nobody looks at them.
struct InRing(Mutex<Ring<Packet>>);

impl InRing {
    fn new(seconds: i64) -> Arc<InRing> {
        let silent = TRACKS.map(|t| silent_packet(t.channels, t.bit_rate).unwrap());
        let picture = silent[MIX].clone();
        let ticks = 60 * seconds;
        let ring = Ring::new(FrameRate::Fps60, silent.to_vec(), ticks, usize::MAX);
        let mut ring = ring.unwrap();
        for tick in 0..ticks {
            let picture = Pkt {
                pts: tick,
                dts: tick,
                dur: 1,
                key: tick % 60 == 0,
                bytes: 1,
                payload: picture.clone(),
            };
            ring.push_video(0, picture).unwrap();
        }
        Arc::new(InRing(Mutex::new(ring)))
    }

    /// Everything as one clip.
    fn clip(&self) -> Snapshot<Packet> {
        let ring = self.0.lock().unwrap();
        let last = ring.len() as i64 - 1;
        let plan = ring.plan_cut(last, last, 0).unwrap();
        ring.snapshot(&plan).unwrap()
    }
}

impl Store for InRing {
    fn begin(&self, _: u32, _: Params) {}
    fn picture(&self, _: u32, _: packet::Pkt) {}
    fn sound(&self, track: usize, packet: packet::Pkt) {
        self.0.lock().unwrap().push_audio(track, packet).unwrap();
    }
}

#[test]
fn beeps_come_out_of_a_clips_file_where_they_were_recorded() {
    let ring = InRing::new(24);
    eventful(Aac::new(ring.clone(), Arc::new(|_| {})));
    let clip = ring.clip();
    // FFmpeg's encoders give the packets that the stand-in's give, so what the other tests say
    // of missing sound holds for them too.
    let kept = eventful(Kept::default());
    for track in [MIX, GAME, MIC] {
        let (all, given) = (clip.audio[track].len(), kept.packets[track].len());
        assert_eq!(clip.filled[track], all - given, "track {track}");
        // The clip starts with the packet before sample 0.
        assert_eq!(clip.audio[track][0].pts, -AAC_FRAME);
    }

    // The stand-in for the picture is the first track.
    let encoder = |t: SoundTrack| AacEncoder::new(t.channels, t.bit_rate).unwrap();
    let params = [MIX, MIX, GAME, MIC].map(|t| encoder(TRACKS[t]).params());
    let titles = ["Picture", "Mix", "Game", "Mic"];
    let tracks = [0, 1, 2, 3].map(|n| mux::Track {
        title: titles[n],
        params: &params[n],
    });
    let file = std::env::temp_dir().join(format!("kairo-sound-{}.mp4", std::process::id()));
    write_clip(&file, &tracks, &clip, "Kairo").unwrap();
    let decoded = [MIX, GAME, MIC].map(|track| {
        let channels = TRACKS[track].channels;
        let mut left = Vec::new();
        let mut take = |chunk: &[f32]| {
            left.extend(chunk.iter().step_by(channels));
            ControlFlow::Continue(())
        };
        let stats = Linked::new(&file).audio(1 + track, channels, &mut take);
        stats.map(|stats| (stats.errors, left))
    });
    fs::remove_file(&file).unwrap();
    let decoded = decoded.map(|sound| {
        let (errors, mut left) = sound.unwrap();
        assert_eq!(errors, 0);
        left.split_off(AAC_FRAME as usize)
    });

    for (own, tone) in SOURCES {
        let there = &eventful_there()[own];
        let [alone, mixed] = [own, MIX].map(|track| beeps(&decoded[track], tone, there));
        eprintln!("{tone:?}, off by, in ms: {alone:.2?}, and in the mix {mixed:.2?}");
        let mut apart = alone.iter().zip(&mixed).map(|(a, b)| (a - b).abs());
        assert!(apart.all(|apart| apart < 0.1));
    }
}

/// Two sources that send sound in real time, 10 ms at a time.
struct Live {
    start_hns: i64,
    to: [SyncSender<Event>; 2],
    sent: i64,
}

impl Live {
    /// A new recording of them, and what it tells.
    fn start(store: Arc<dyn Store>) -> (Sound, Live, Arc<Mutex<Vec<Told>>>) {
        let ((to_game, game), (to_mic, mic)) = (sync_channel(250), sync_channel(250));
        to_game.send(Event::Open { channels: 2 }).unwrap();
        to_mic.send(Event::Open { channels: 1 }).unwrap();
        let live = Live {
            start_hns: now_hns(),
            to: [to_game, to_mic],
            sent: 0,
        };
        let told = Arc::new(Mutex::new(Vec::new()));
        let news = Arc::clone(&told);
        let tell = move |told| news.lock().unwrap().push(told);
        let sound = Sound::start(live.start_hns, game, mic, store, tell).unwrap();
        (sound, live, told)
    }

    fn now(&self) -> f64 {
        (now_hns() - self.start_hns) as f64 / HNS_PER_SECOND as f64
    }

    /// Goes on until so many ms after the start. False if nobody listens any more.
    fn play(&mut self, until_ms: i64) -> bool {
        while self.sent * 10 < until_ms {
            let ts_hns = self.start_hns + self.sent * 100_000;
            self.sent += 1;
            while now_hns() < ts_hns + 100_000 {
                thread::sleep(Duration::from_millis(1));
            }
            for (to, channels) in self.to.iter().zip([2, 1]) {
                let sound = packet(ts_hns, vec![0.01; 480 * channels]);
                if let Err(e) = to.try_send(sound) {
                    let gone = matches!(e, TrySendError::Disconnected(_));
                    assert!(gone, "the thread is there and takes nothing");
                    return false;
                }
            }
        }
        true
    }
}

fn packet(ts_hns: i64, data: Vec<f32>) -> Event {
    Event::Packet {
        ts_hns,
        data,
        discontinuity: false,
        timestamp_error: false,
        lost_frames: 0,
    }
}

#[test]
fn the_thread_holds_goes_on_and_ends_when_it_is_told_to() {
    /// The numbers of each track's packets.
    #[derive(Default)]
    struct Numbers(Mutex<[Vec<i64>; 3]>);
    impl Store for Numbers {
        fn begin(&self, _: u32, _: Params) {}
        fn picture(&self, _: u32, _: packet::Pkt) {}
        fn sound(&self, track: usize, packet: packet::Pkt) {
            self.0.lock().unwrap()[track].push(packet.pts / AAC_FRAME);
        }
    }
    /// Any of the engine's threads may hold the sound.
    fn shared(_: &(impl Send + Sync)) {}

    let numbers = Arc::new(Numbers::default());
    let (sound, mut live, told) = Live::start(numbers.clone());
    shared(&sound);
    assert!(live.play(1_000));
    let holds = live.now();
    sound.hold(true);
    assert!(live.play(1_500));
    let goes_on = live.now();
    sound.hold(false);
    assert!(live.play(2_500));
    let mixed = sound.counts().mixed as f64 / RATE;
    let ends = live.now();
    sound.stop();
    let (behind, took) = (ends - mixed, live.now() - ends);
    eprintln!("{behind:.3} s behind the clock, and stopped in {took:.3} s");
    // It is 200 ms behind, or more if the machine is busy.
    assert!((0.18..1.2).contains(&behind) && took < 1.0);
    assert!(!live.play(2_600), "somebody still listens");
    let told = told.lock().unwrap();
    assert_eq!(told[..], [Told::Open(Track::Game), Told::Open(Track::Mic)]);
    let packets = numbers.0.lock().unwrap().clone();
    let kept = Kept {
        packets,
        ..Kept::default()
    };
    for track in [MIX, GAME, MIC] {
        kept.assert_packets(track, &[0.0..holds, goes_on..ends]);
    }
}

#[test]
fn a_thread_that_breaks_down_says_so() {
    struct Breaks;
    impl Store for Breaks {
        fn begin(&self, _: u32, _: Params) {}
        fn picture(&self, _: u32, _: packet::Pkt) {}
        fn sound(&self, _: usize, _: packet::Pkt) {
            panic!("on purpose");
        }
    }
    let (sound, mut live, told) = Live::start(Arc::new(Breaks));
    while live.play(live.sent * 10 + 100) {
        assert!(live.sent < 1_000, "it goes on for ten seconds");
    }
    // Both do nothing any more, and neither waits.
    sound.hold(true);
    sound.stop();
    let told = told.lock().unwrap();
    assert!(matches!(told.last(), Some(Told::Ended(_))), "{told:?}");
}

/// How many ms of one core a second of sound takes, with noise so loud from both sources.
fn cost(outlet: impl Outlet, loud: f32) -> f64 {
    const SECONDS: i64 = 10;
    let mut rig = Rig::new(outlet);
    rig.game.to.send(Event::Open { channels: 2 }).unwrap();
    rig.mic.to.send(Event::Open { channels: 1 }).unwrap();
    let mut state = 1_u32;
    let mut noise = |samples| -> Vec<f32> {
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            loud * (state as f32 / u32::MAX as f32 - 0.5)
        };
        (0..samples).map(|_| next()).collect()
    };
    let mut spent = Duration::ZERO;
    for n in 0..SECONDS * 100 {
        let ts_hns = START_HNS + n * 100_000;
        rig.game.to.send(packet(ts_hns, noise(960))).unwrap();
        rig.mic.to.send(packet(ts_hns, noise(480))).unwrap();
        let started = Instant::now();
        rig.mixing.step(ts_hns + 100_000);
        spent += started.elapsed();
    }
    spent.as_secs_f64() * 1_000.0 / SECONDS as f64
}

#[test]
fn a_second_of_sound_costs_a_few_hundredths_of_one() {
    let aac = |loud| cost(Aac::new(InRing::new(11), Arc::new(|_| {})), loud);
    let mixing = cost(Kept::default(), 1.0);
    let [silence, quiet, loud] = [0.0, 0.01, 1.0].map(aac);
    eprintln!(
        "a second of sound, in ms of one core: {mixing:.1} without the encoders, {silence:.1} \
         with them for silence, {quiet:.1} for quiet noise, {loud:.1} for noise at full scale"
    );
    assert!(loud < 1_000.0, "it can't keep up");
}
