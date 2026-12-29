// SPDX-License-Identifier: GPL-3.0-or-later
//! What the checks hear and see over a clip's whole length and its whole picture (README §6.3).
//! The sound: a 10 s clip at 10 fps of a 180 fps testbed, from its frame 1,000 on, so the game's
//! silent second (flash 13) and the voice's (12) are both in it. The picture: a few at 1080p. And
//! 30 s of a real game, which the pattern's scrolling layout stands in for. Each fault here passed
//! when only the beeps that were there, and only the bars and patches, were judged.

use std::ops::{ControlFlow, Range};
use std::sync::OnceLock;

use kairo_core::testsig::Tone;

use super::*;
use crate::decode::{DecodeError, DecodeStats, Decoder, Picture, Planes};
use crate::testkit::AudioSpec;

const SECONDS: u32 = 10;
const FPS: u32 = 10;

/// The titles of research 16 §7.1's four tracks, with their channels.
const TRACKS: [(&str, u16); 4] = [("Mix", 2), ("Game", 2), ("Mic", 1), ("Voice chat", 2)];

/// The container of a clip of `seconds` with the four tracks.
fn four_tracks(seconds: u32) -> Spec {
    let mut spec = spec(FPS, seconds);
    let packets = spec.audio[0].deltas.len();
    spec.audio = TRACKS
        .iter()
        .map(|&(title, channels)| AudioSpec::new(title, channels, title == "Mix", packets))
        .collect();
    spec
}

/// The testbed frame each picture shows.
fn long_content() -> Vec<u64> {
    (0..u64::from(FPS * SECONDS))
        .map(|k| 1_000 + 18 * k)
        .collect()
}

/// The clip's pictures, drawn once.
fn pictures() -> &'static [Picture] {
    static PICTURES: OnceLock<Vec<Picture>> = OnceLock::new();
    PICTURES.get_or_init(|| {
        let decoder = Synthetic::new(
            Size::new(320, 180).unwrap(),
            options(),
            long_content(),
            Damage::default(),
        );
        (0..long_content().len())
            .map(|i| decoder.frame(i).unwrap())
            .collect()
    })
}

/// Where the clip shows testbed second `s`, in seconds.
fn second(s: f64) -> f64 {
    328.0 / 15_360.0 + s - 1_000.0 / 180.0
}

/// When the beeps of `tone` start in the clip, from 3 s before it to 4 s after it, so a case can
/// move them; one is cut by the clip's start and another by its end.
fn beeps(tone: Tone) -> impl Iterator<Item = f64> {
    (2..=19)
        .filter(move |&s| tone.plays(s))
        .map(move |s| second(s as f64) + f64::from(tone.offset_ms()) / 1_000.0)
}

/// The four tracks' sound: every beep the schedule plays, on its own track and on the Mix.
fn long_audio() -> Vec<SyntheticAudio> {
    let spec = four_tracks(SECONDS);
    spec.audio
        .iter()
        .map(|track| {
            let on = |tone, title| {
                let here = track.title == "Mix" || track.title == title;
                beeps(tone)
                    .filter(move |_| here)
                    .map(move |at| (Sound::Beep(f64::from(tone.hz())), at, 0.0))
            };
            SyntheticAudio {
                frames: track.deltas.len() * 1_024,
                sounds: on(Tone::Game, "Game")
                    .chain(on(Tone::Mic, "Mic"))
                    .chain(on(Tone::Voice, "Voice chat"))
                    .collect(),
                noise_db: None,
            }
        })
        .collect()
}

/// What a case does to a track's interleaved samples, given its title and channel count.
type Hear<'a> = &'a dyn Fn(&str, usize, &mut [f32]);
/// Picture `i` of a clip.
type See<'a> = &'a dyn Fn(usize) -> Picture;

/// A decoder that gives `frames` pictures from `see`, and `sound` as `hear` leaves it.
struct Made<'a> {
    frames: usize,
    see: See<'a>,
    sound: Synthetic,
    hear: Hear<'a>,
}

impl Decoder for Made<'_> {
    fn kind(&self) -> &'static str {
        "synthetic"
    }

    fn video(
        &mut self,
        each: &mut dyn FnMut(usize, &Planes<'_>) -> ControlFlow<()>,
    ) -> Result<DecodeStats, DecodeError> {
        let mut stats = DecodeStats::default();
        for i in 0..self.frames {
            stats.frames += 1;
            if each(i, &(self.see)(i).planes()?).is_break() {
                break;
            }
        }
        Ok(stats)
    }

    fn audio(
        &mut self,
        track: usize,
        channels: usize,
        each: &mut dyn FnMut(&[f32]) -> ControlFlow<()>,
    ) -> Result<DecodeStats, DecodeError> {
        let mut all = Vec::new();
        let stats = self.sound.audio(track, channels, &mut |chunk| {
            all.extend_from_slice(chunk);
            ControlFlow::Continue(())
        })?;
        (self.hear)(TRACKS[track].0, channels, &mut all);
        let _ = each(&all);
        Ok(stats)
    }
}

/// The report of `spec`'s clip under `plan`.
fn judge(
    spec: &Spec,
    plan: &Plan,
    tracks: Vec<SyntheticAudio>,
    hear: Hear<'_>,
    see: See<'_>,
) -> Report {
    let size = Size::new(320, 180).unwrap();
    let mut decoder = Made {
        frames: spec.deltas.len(),
        see,
        sound: Synthetic::new(size, options(), Vec::new(), Damage::default()).with_audio(tracks),
        hear,
    };
    let bytes = spec.build();
    check_with(&mut bytes.as_slice(), "clip.mp4", plan, Some(&mut decoder))
}

/// The 10 s clip's report under `plan`, with `tracks` as its sound.
fn check(plan: &Plan, tracks: Vec<SyntheticAudio>, hear: Hear<'_>) -> Report {
    let spec = four_tracks(SECONDS);
    judge(&spec, plan, tracks, hear, &|i| pictures()[i].clone())
}

/// The clip's plan: under `test`, with the tones each track carries; under `engine` without, as
/// for a save.
fn long_plan(profile: Profile) -> Plan {
    plan_of(profile, TRACKS.len())
}

/// [`long_plan`] for a clip with the first `tracks` tracks.
fn plan_of(profile: Profile, tracks: usize) -> Plan {
    let tracks: Vec<String> = TRACKS[..tracks]
        .iter()
        .map(|&(title, channels)| {
            let has = |own: &str| match title == "Mix" || title == own {
                true => "present",
                false => "absent",
            };
            let tones = format!(
                r#","tones":{{"game":"{}","voice":"{}","mic":"{}","cue":"absent"}}"#,
                has("Game"),
                has("Voice chat"),
                has("Mic")
            );
            format!(
                r#"{{"title":"{title}","channels":{channels},"default":{}{}}}"#,
                title == "Mix",
                if profile == Profile::Test { &tones } else { "" }
            )
        })
        .collect();
    let text = format!(
        r#"{{"kairo_expect":1,"pattern":1,"size":[320,180],"fps":{FPS},"source_hz":180,
            "seconds":{SECONDS},"run_tag":5,"tracks":[{}]}}"#,
        tracks.join(",")
    );
    Plan::new(profile, false, Some(Expect::parse(&text).unwrap())).unwrap()
}

/// Each sound on the tracks `on` accepts, at the gain `change` gives it, or gone.
fn changed(
    on: &[&str],
    change: impl Fn(&(Sound, f64, f64)) -> Option<(Sound, f64, f64)>,
) -> Vec<SyntheticAudio> {
    let mut tracks = long_audio();
    for (track, (title, _)) in tracks.iter_mut().zip(TRACKS) {
        if on.contains(&title) {
            track.sounds = track.sounds.iter().filter_map(&change).collect();
        }
    }
    tracks
}

const ALL: [&str; 4] = ["Mix", "Game", "Mic", "Voice chat"];
const VOICE: Sound = Sound::Beep(2_000.0);
const MIC: Sound = Sound::Beep(3_000.0);

/// A case's name, profile, tracks and what is done to their samples, then the checks it must fail
/// and words its report must hold.
type Case<'a> = (
    &'a str,
    Profile,
    Vec<SyntheticAudio>,
    Hear<'a>,
    &'a [&'a str],
    &'a str,
);

/// Each case fails exactly its checks and says its words.
fn hold(cases: &[Case<'_>]) {
    for (name, profile, tracks, hear, fails, says) in cases {
        let report = check(&long_plan(*profile), tracks.clone(), hear);
        let json = report.to_json();
        assert_eq!(&failing(&report), fails, "{name}: {}", report.to_text());
        assert!(json.contains(says), "{name}: {json}");
    }
}

/// A `hear` that leaves the sound alone.
const AS_IS: Hear<'static> = &|_, _, _| {};

#[test]
fn every_beep_due_is_on_its_track_and_in_the_mix() {
    let voice_until =
        |end: f64, on: &[&str]| changed(on, |s| (s.0 != VOICE || s.1 < end).then_some(*s));
    hold(&[
        (
            "a good clip",
            Profile::Test,
            long_audio(),
            AS_IS,
            &[],
            r#""verdict":"pass""#,
        ),
        // Nothing says what an engine save was played, so the beeps found do.
        ("a good save", Profile::Engine, long_audio(), AS_IS, &[], ""),
        (
            "voices gone from 2 s on",
            Profile::Test,
            voice_until(2.0, &["Mix", "Voice chat"]),
            AS_IS,
            &["audio.routing"],
            "Voice chat: 6 of 8 voice beeps aren't at -33 to -27 dBFS, the first at 2.966 s: -240.0 dBFS",
        ),
        (
            "a Mix that loses the voices",
            Profile::Engine,
            voice_until(2.0, &["Mix"]),
            AS_IS,
            &["audio.routing"],
            "Mix: 6 of 8 voice beeps",
        ),
        (
            "one mic marker lost from its track",
            Profile::Test,
            changed(&["Mic"], |s| (!(5.0..6.0).contains(&s.1)).then_some(*s)),
            AS_IS,
            &["audio.routing"],
            "Mic: 1 of 10 mic beeps",
        ),
        (
            "a silent Mic track while the Mix has the marker",
            Profile::Engine,
            changed(&["Mic"], |_| None),
            AS_IS,
            &["audio.routing"],
            "Mic: 10 of 10 mic beeps",
        ),
        (
            "a save without a marker",
            Profile::Engine,
            changed(&ALL, |s| (s.0 != MIC).then_some(*s)),
            AS_IS,
            &[],
            "",
        ),
    ]);
}

#[test]
fn beeps_keep_their_level_on_both_channels() {
    let louder = |db: f64, on: &[&str]| changed(on, move |s| Some((s.0, s.1, db)));
    let mixed = |voice: f64| {
        changed(&["Mix"], move |s| {
            Some((s.0, s.1, if s.0 == VOICE { voice } else { 0.0 }))
        })
    };
    let one_side = |gain: f32| {
        move |title: &str, channels: usize, x: &mut [f32]| {
            if title == "Mix" {
                x.iter_mut()
                    .skip(1)
                    .step_by(channels)
                    .for_each(|v| *v *= gain);
            }
        }
    };
    let (dead, faint, near) = (one_side(0.0), one_side(0.7), one_side(0.72));
    hold(&[
        // 3 dB either way is the limit; a voice may be another 3 dB down in the mix, as Kairo
        // plays it there, but not on its own track.
        (
            "2.9 dB louder",
            Profile::Test,
            louder(2.9, &ALL),
            AS_IS,
            &[],
            r#""verdict":"pass""#,
        ),
        (
            "2.9 dB quieter",
            Profile::Test,
            louder(-2.9, &ALL),
            AS_IS,
            &[],
            r#""verdict":"pass""#,
        ),
        (
            "Kairo's own mix, 2.9 dB down",
            Profile::Engine,
            mixed(-5.9),
            AS_IS,
            &[],
            "",
        ),
        (
            "Kairo's own mix, 3.1 dB down",
            Profile::Engine,
            mixed(-6.1),
            AS_IS,
            &["audio.routing"],
            "Mix: 8 of 8 voice beeps aren't at -36 to -27 dBFS",
        ),
        (
            "a voice track 3.1 dB down",
            Profile::Test,
            louder(-3.1, &["Voice chat"]),
            AS_IS,
            &["audio.routing"],
            "Voice chat: 8 of 8 voice beeps",
        ),
        (
            "everything 28 dB too quiet",
            Profile::Test,
            louder(-28.0, &ALL),
            AS_IS,
            &["audio.routing"],
            "Game: 9 of 9 game beeps",
        ),
        (
            "everything 29 dB too loud",
            Profile::Test,
            louder(29.0, &ALL),
            AS_IS,
            &["audio.routing"],
            "Mix: 9 of 9 game beeps",
        ),
        (
            "a dead right channel",
            Profile::Test,
            long_audio(),
            &dead,
            &["audio.routing"],
            "-240.0 dBFS on the right",
        ),
        (
            "a dead right channel in a save",
            Profile::Engine,
            long_audio(),
            &dead,
            &["audio.routing"],
            "-240.0 dBFS on the right",
        ),
        // 0.7 is 3.1 dB down, 0.72 2.9.
        (
            "the right 3.1 dB down",
            Profile::Test,
            long_audio(),
            &faint,
            &["audio.routing"],
            "-33.1 dBFS on the right",
        ),
        (
            "the right 2.9 dB down",
            Profile::Test,
            long_audio(),
            &near,
            &[],
            r#""verdict":"pass""#,
        ),
    ]);
}

/// White noise from a fixed seed at `db` dBFS RMS, added to the last channel wherever `here` says:
/// 6 dB quieter in (L+R)/2.
fn noise(x: &mut [f32], channels: usize, db: f64, here: impl Fn(f64) -> bool) {
    // Uniform noise of peak p has an RMS of p / √3.
    let peak = 10_f64.powf(db / 20.0) * 3_f64.sqrt();
    let mut state = 0x9E37_79B9_u32;
    for (n, frame) in x.chunks_mut(channels).enumerate() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if here(n as f64 / 48_000.0) {
            let v = (f64::from(state) / f64::from(u32::MAX) * 2.0 - 1.0) * peak;
            frame[channels - 1] += v as f32;
        }
    }
}

#[test]
fn sound_between_the_beeps_has_a_limit() {
    // In the free stretch after the voice beep's 100 ms, 50 ms clear of it and of the next flash.
    let between = |db: f64, on: &'static str| {
        move |title: &str, channels: usize, x: &mut [f32]| {
            if title == on {
                noise(x, channels, db, |t| {
                    (0.15..0.85).contains(&(t - second(0.0)).rem_euclid(1.0))
                });
            }
        }
    };
    let (full, over, under) = (
        between(-5.0, "Game"),
        between(-67.0, "Game"),
        between(-69.0, "Game"),
    );
    let room = between(-50.0, "Mix");
    let click = |title: &str, channels: usize, x: &mut [f32]| {
        if title == "Game" {
            x[192_000 * channels..][..channels].fill(0.1);
        }
    };
    hold(&[
        (
            "full-scale noise between the Game track's beeps",
            Profile::Test,
            long_audio(),
            &full,
            // Loud enough to hold the other tones too.
            &["audio.tone_snr", "audio.routing"],
            "Game: -4",
        ),
        // The limit is the SNR rule's own: 35 dB under a −33 dBFS RMS beep.
        (
            "noise at −67 dBFS",
            Profile::Test,
            long_audio(),
            &over,
            &["audio.tone_snr"],
            "over -68",
        ),
        (
            "noise at −69 dBFS",
            Profile::Test,
            long_audio(),
            &under,
            &[],
            r#""verdict":"pass""#,
        ),
        (
            "a click",
            Profile::Test,
            long_audio(),
            &click,
            &["audio.tone_snr"],
            "at 3.99",
        ),
        // A microphone hears the room, so a save's Mix only warns.
        (
            "room noise in a save's Mix",
            Profile::Engine,
            long_audio(),
            &room,
            &[],
            "Mix: -4",
        ),
    ]);
}

/// Someone talking near the microphone, by the sample at 48 kHz: a voice that glides between 95 and
/// 145 Hz with overtones past 3 kHz, in syllables and with a breath every few seconds, so it has
/// sound at every tone. Its loudest syllables are at −20 dBFS RMS.
fn talk() -> &'static [f32] {
    use std::f64::consts::TAU;
    static TALK: OnceLock<Vec<f32>> = OnceLock::new();
    TALK.get_or_init(|| {
        (0..48_000 * SECONDS as usize)
            .map(|n| {
                let t = n as f64 / 48_000.0;
                let phase = TAU * 120.0 * t - 25.0 / 0.4 * (TAU * 0.4 * t).cos();
                let syllable = (TAU * 2.1 * t).sin().max(0.0).sqrt();
                let breath = f64::from(u8::from((0.3 * t).fract() < 0.8));
                let voice: f64 = (1..=28)
                    .map(|k| (f64::from(k) * phase + f64::from(k * k)).sin() / f64::from(k))
                    .sum();
                (0.11 * syllable * breath * voice) as f32
            })
            .collect()
    })
}

/// A save with the four tracks, or without Voice chat's, and what fails in it when someone talks in
/// the room, `down` dB quieter than [`talk`], and `on` lists the tracks that hold the talk.
fn with_talk(
    tracks: &[SyntheticAudio],
    profile: Profile,
    down: f64,
    on: &[&str],
) -> (Vec<&'static str>, String) {
    let gain = 10_f64.powf(-down / 20.0) as f32;
    let mut spec = four_tracks(SECONDS);
    spec.audio.truncate(tracks.len());
    let plan = plan_of(profile, tracks.len());
    let hear = |title: &str, channels: usize, x: &mut [f32]| {
        if on.contains(&title) {
            for (frame, heard) in x.chunks_mut(channels).zip(talk()) {
                frame.iter_mut().for_each(|v| *v += gain * heard);
            }
        }
    };
    let see = |i: usize| pictures()[i].clone();
    let report = judge(&spec, &plan, tracks.to_vec(), &hear, &see);
    (failing(&report), report.to_json())
}

/// A save's tracks, without the mic marker, which only a test plays: with voice chat recorded, or
/// the first three, without.
fn saved(voices: bool) -> Vec<SyntheticAudio> {
    let mut tracks = changed(&["Mix", "Mic"], |s| {
        (s.0 != MIC && (voices || s.0 != VOICE)).then_some(*s)
    });
    tracks.truncate(if voices { 4 } else { 3 });
    tracks
}

const ROOM: &[&str] = &["Mix", "Mic"];

#[test]
fn a_room_that_covers_the_beeps_is_no_fault() {
    // Louder than the beeps, less loud, and so quiet that it hides none.
    for (voices, down, hides) in [
        (true, 0.0, true),
        (false, 0.0, true),
        (false, 10.0, true),
        (true, 40.0, false),
        (false, 40.0, false),
    ] {
        let (fails, json) = with_talk(&saved(voices), Profile::Engine, down, ROOM);
        let case = format!("voices {voices}, {down} dB down");
        assert_eq!(fails, [""; 0], "{case}: {json}");
        assert_eq!(json.contains("hidden by the room"), hides, "{case}: {json}");
    }
}

#[test]
fn a_room_doesnt_cover_for_a_fault() {
    type Played = (Sound, f64, f64);
    let mix = |change: &dyn Fn(&Played) -> Option<Played>| {
        let mut tracks = saved(false);
        tracks[0].sounds = tracks[0].sounds.iter().filter_map(change).collect();
        tracks
    };
    let lost_in = |from: f64, to: f64| move |s: &Played| (!(from..to).contains(&s.1)).then_some(*s);
    let mut leak = saved(false);
    leak[0] = saved(true)[0].clone();
    let routing: &[&str] = &["audio.routing"];
    let both: &[&str] = &["av.offset", "audio.routing"];
    for (name, tracks, profile, down, on, fails, says) in [
        (
            "the Mix without any game sound",
            mix(&|_| None),
            Profile::Engine,
            0.0,
            ROOM,
            routing,
            "Mix: 9 of 9 game beeps",
        ),
        (
            "a Mix that loses the game sound for three seconds",
            mix(&lost_in(4.0, 7.0)),
            Profile::Engine,
            10.0,
            ROOM,
            both,
            "Mix: 3 of 9 game beeps",
        ),
        (
            "a Mix with its game sound 45 ms late",
            mix(&|s| Some((s.0, s.1 + 0.045, s.2))),
            Profile::Engine,
            10.0,
            ROOM,
            &["av.offset", "av.inter_track", "audio.routing"],
            "off the pictures",
        ),
        (
            "a Mix with its game sound 6 dB quieter",
            mix(&|s| Some((s.0, s.1, s.2 - 6.0))),
            Profile::Engine,
            10.0,
            ROOM,
            routing,
            "Mix: 9 of 9 game beeps",
        ),
        (
            "voices in the Mix that nobody agreed to",
            leak,
            Profile::Engine,
            10.0,
            ROOM,
            routing,
            "Mix carries the voice beep at up to -",
        ),
        (
            "a room that only the Mix has",
            saved(false),
            Profile::Engine,
            10.0,
            &["Mix"],
            both,
            "Mix carries the voice beep at up to -",
        ),
        (
            "a room on the Game track",
            saved(false),
            Profile::Engine,
            10.0,
            &["Mix", "Game", "Mic"],
            &["av.offset", "audio.tone_snr", "audio.routing"],
            "Game carries the voice beep at up to -",
        ),
    ] {
        let (failed, json) = with_talk(&tracks, profile, down, on);
        assert_eq!(failed, fails, "{name}: {json}");
        assert!(json.contains(says), "{name}: {json}");
    }
}

#[test]
fn sound_whole_seconds_off_fails() {
    let later = |by: f64, on: &[&str], which: Option<Sound>| {
        changed(on, move |s| {
            let moves = which.is_none_or(|w| w == s.0);
            Some((s.0, if moves { s.1 + by } else { s.1 }, s.2))
        })
    };
    let voices = ["Mix", "Voice chat"];
    let both: &[&str] = &["av.offset", "audio.routing"];
    hold(&[
        (
            "everything 1 s late",
            Profile::Test,
            later(1.0, &ALL, None),
            AS_IS,
            both,
            "Game: a game beep in the second at 7.466 s, which has none: the sound is whole seconds off",
        ),
        (
            "a save 1 s late",
            Profile::Engine,
            later(1.0, &ALL, None),
            AS_IS,
            both,
            "second at 7.466 s",
        ),
        (
            "3 s early",
            Profile::Engine,
            later(-3.0, &ALL, None),
            AS_IS,
            both,
            "second at 7.466 s",
        ),
        (
            "the voices alone 1 s late",
            Profile::Test,
            later(1.0, &voices, Some(VOICE)),
            AS_IS,
            both,
            "Voice chat: a voice beep in the second at 6.966 s",
        ),
        // 40 ms is av.offset's own limit, and doesn't touch the seconds.
        (
            "39 ms late",
            Profile::Test,
            later(0.039, &ALL, None),
            AS_IS,
            &[],
            r#""verdict":"pass""#,
        ),
    ]);
}

/// The clips of CI's corpus that differ in their sound, and the one with a bad edge (README
/// §7.3): `synth`'s own pictures and WAVs, the WAVs behind AAC's priming, judged by the clip's
/// manifest entry.
#[test]
fn the_corpus_clips_fail_their_own_checks() {
    use crate::corpus::{Encoder, Make, Video, recipes};
    use crate::synth::{AudioTrack, Codec, Defect, Synth};

    let good = Synth {
        format: "480x270@10".parse().unwrap(),
        source_hz: 180,
        seconds: Encoder::Ipcm.seconds(),
        defect: None,
        hdr: None,
        codec: Codec::Nv12,
    };
    let plan = Plan::new(Profile::Test, false, Some(good.expect(true))).unwrap();
    let mut spec = four_tracks(good.seconds);
    (spec.width, spec.height) = (480, 270);
    (spec.sps.width, spec.sps.height) = (480, 270);
    let pictures = |defect: Option<Defect>| -> Vec<Picture> {
        let source = Synth { defect, ..good }.source().unwrap();
        (0..spec.deltas.len())
            .map(|i| source.frame(i).unwrap())
            .collect()
    };
    let (whole, cut) = (pictures(None), pictures(Some(Defect::BottomEdge)));
    let mut judged = 0;
    for recipe in recipes(Encoder::Ipcm) {
        let (shown, defect) = match recipe.make {
            Make::Mux {
                video: Video::Good,
                audio,
            } => (&whole, audio),
            Make::Mux {
                video: Video::Defect(Defect::BottomEdge),
                audio,
            } => (&cut, audio),
            _ => continue,
        };
        let wavs = AudioTrack::ALL.map(|track| {
            let mut wav = Vec::new();
            let synth = Synth { defect, ..good };
            synth.write_wav(track, &mut wav).unwrap();
            crate::wav::read(&wav).unwrap().samples
        });
        let silence = spec.audio.iter().map(|track| SyntheticAudio {
            frames: track.deltas.len() * 1_024,
            ..SyntheticAudio::default()
        });
        let play = |title: &str, channels: usize, x: &mut [f32]| {
            let wav = &wavs[TRACKS.iter().position(|t| t.0 == title).unwrap()];
            x[1_024 * channels..][..wav.len()].copy_from_slice(wav);
        };
        let see = |i: usize| shown[i].clone();
        let report = judge(&spec, &plan, silence.collect(), &play, &see);
        let entry = recipe.entry(Encoder::Ipcm);
        let result = crate::corpus::judge(&entry, report.verdict, &report.checks);
        let text = report.to_text();
        assert!(result.problems.is_empty(), "{:?}\n{text}", result.problems);
        judged += 1;
    }
    // The good clip, eight bad sounds and the edge.
    assert_eq!(judged, 10);
}

/// The testbed's log and `kairo-tone`'s of the clip's run, where flash s shows, and voice second s
/// starts, at 100 + s seconds: a `b` or `v` line for each second `played` gives a word for.
fn logged_plan(played: impl Fn(Tone, i64) -> Option<bool>) -> Plan {
    use kairo_core::testbed_log::{TestbedLog, ToneLog};
    let hns = |s: f64| ((100.0 + s) * 1e7).round() as i64;
    let line = |at: i64, played: bool| match played {
        true => format!("{at} {at}\n"),
        false => format!("{at} -\n"),
    };
    let mut testbed = format!(
        "# kairo-testbed 1\nh pattern=1 run=5 mode=borderless pace=vsync fps=180 F=180 size=320x180 refresh_mhz=180000 hdr=0 sdr_white_nits=- max_nits=- start_hns={}\n",
        hns(0.0)
    );
    for n in 900..=2_900 {
        let at = hns(f64::from(n) / 180.0);
        testbed += &format!("f {n} {at} {} {at}\n", at - 20_000);
        if n % 180 == 0
            && let Some(played) = played(Tone::Game, i64::from(n / 180))
        {
            testbed += &format!("b {} {n} {}", n / 180, line(at, played));
        }
    }
    let mut tone = "# kairo-tone 1\nh run=5 hz=2000 offset_ms=500 dbfs=-30\n".to_owned();
    for s in 4..=17 {
        if let Some(played) = played(Tone::Voice, s) {
            tone += &format!("v {s} {}", line(hns(s as f64 + 0.5), played));
        }
    }
    Plan {
        testbed_log: Some(TestbedLog::parse(&testbed).unwrap()),
        voice_log: Some(ToneLog::parse(&tone).unwrap()),
        ..long_plan(Profile::Engine)
    }
}

#[test]
fn the_logs_say_which_beeps_a_save_should_have() {
    let schedule = |tone: Tone, s: i64| tone.plays(s).then_some(true);
    let late = |by: f64| {
        changed(&["Mix", "Voice chat"], move |s| {
            Some((s.0, if s.0 == VOICE { s.1 + by } else { s.1 }, s.2))
        })
    };
    // Flash 10's beep never played: the log says so, and the save isn't blamed for it.
    let at = second(10.0);
    let unplayed = changed(&["Mix", "Game"], |s| {
        ((s.1 - at).abs() > 0.01).then_some(*s)
    });
    // A log from before the schedule left a beep out: one each second, and all of them played.
    let mut every = long_audio();
    for (title, sound, at) in [
        (0, Sound::Beep(1_000.0), second(13.0)),
        (1, Sound::Beep(1_000.0), second(13.0)),
        (0, VOICE, second(12.5)),
        (3, VOICE, second(12.5)),
    ] {
        every[title].sounds.push((sound, at, 0.0));
    }
    let cases: [(&str, Plan, Vec<SyntheticAudio>, &[&str]); 5] = [
        ("a good save", logged_plan(schedule), long_audio(), &[]),
        (
            "the voice's path 1 s late",
            logged_plan(schedule),
            late(1.0),
            &["av.offset", "audio.routing"],
        ),
        (
            "a beep the log says never played",
            logged_plan(|tone, s| schedule(tone, s).map(|_| (tone, s) != (Tone::Game, 10))),
            unplayed.clone(),
            &[],
        ),
        (
            "the same beep, though the log says it played",
            logged_plan(schedule),
            unplayed,
            &["av.offset", "audio.routing"],
        ),
        ("an older log", logged_plan(|_, _| Some(true)), every, &[]),
    ];
    for (name, plan, tracks, fails) in cases {
        let report = check(&plan, tracks, AS_IS);
        assert_eq!(failing(&report), fails, "{name}: {}", report.to_text());
        if fails.is_empty() {
            assert_eq!(
                report.verdict,
                crate::Verdict::Pass,
                "{name}: {}",
                report.to_text()
            );
        }
    }
}

/// Eight pictures a second for 1 s at 1080p, with nothing but video.
#[test]
fn the_rest_of_the_picture_is_judged() {
    const W: usize = 1_920;
    let mut spec = spec(8, 1);
    spec.deltas[0] = spec.deltas[1];
    spec.audio.clear();
    (spec.width, spec.height) = (1_920, 1_080);
    (spec.sps.width, spec.sps.height) = (1_920, 1_080);
    spec.sps.level = 42;
    let plan = |profile| {
        let text = r#"{"kairo_expect":1,"pattern":1,"size":[1920,1080],"fps":8,"source_hz":180,
            "seconds":1,"run_tag":5,"tracks":[]}"#;
        Plan::new(profile, false, Some(Expect::parse(text).unwrap())).unwrap()
    };
    let good: Vec<Picture> = {
        let content = (0..8).map(|k| 1_000 + 45 * k / 2).collect();
        let size = Size::new(1_920, 1_080).unwrap();
        let decoder = Synthetic::new(size, options(), content, Damage::default());
        (0..8).map(|i| decoder.frame(i).unwrap()).collect()
    };
    // What an unwritten 4:2:0 buffer decodes to, over these columns and rows.
    let green = |p: &mut Picture, xs: Range<usize>, ys: Range<usize>| {
        for y in ys.clone() {
            p.y[y * W..][xs.clone()].fill(0);
        }
        for y in ys.start / 2..ys.end / 2 {
            let half = xs.start / 2..xs.end / 2;
            p.cb[y * W / 2..][half.clone()].fill(0);
            p.cr[y * W / 2..][half].fill(0);
        }
    };
    // Luma `by` codes up over these rows.
    let lift = |p: &mut Picture, ys: Range<usize>, by: u8| {
        for v in &mut p.y[ys.start * W..ys.end * W] {
            *v = v.saturating_add(by);
        }
    };
    type Edit<'a> = &'a dyn Fn(usize, &mut Picture);
    let cases: [(&str, Edit, &str); 11] = [
        ("a good clip", &|_, _| {}, ""),
        (
            "8 wrong rows at the bottom, in one picture",
            &|i, p| {
                if i == 5 {
                    green(p, 0..W, 1_072..1_080);
                }
            },
            "frame 5: the background at 0,1076 is 128 codes off black",
        ),
        (
            "2 wrong rows at the bottom",
            &|_, p| green(p, 0..W, 1_078..1_080),
            "is 64 codes off black",
        ),
        (
            "2 wrong rows at the top",
            &|_, p| green(p, 0..W, 0..2),
            "the background at 0,0",
        ),
        (
            "2 wrong columns on the left",
            &|_, p| green(p, 0..2, 448..640),
            "the background at 0,",
        ),
        (
            "2 wrong columns on the right",
            &|_, p| green(p, W - 2..W, 448..640),
            "the background at 1916,",
        ),
        (
            "a green texture band",
            &|_, p| green(p, 0..W, 834..926),
            "the texture band is",
        ),
        (
            "a texture band left from the picture before",
            &|i, p| {
                let rows = 832 * W..928 * W;
                p.y[rows.clone()].copy_from_slice(&good[i.saturating_sub(1)].y[rows]);
            },
            "frame 1: the texture band is",
        ),
        // Near the limits of 24 and 25 codes.
        (
            "a background 23 codes up",
            &|_, p| lift(p, 640..672, 23),
            "",
        ),
        (
            "a texture band 24 codes up",
            &|_, p| lift(p, 832..928, 24),
            "",
        ),
        (
            "a texture band 26 codes up",
            &|_, p| lift(p, 832..928, 26),
            "the texture band is 26 codes off its own",
        ),
    ];
    for (name, edit, says) in cases {
        let see = |i: usize| {
            let mut p = good[i].clone();
            edit(i, &mut p);
            p
        };
        for profile in [Profile::Test, Profile::Engine, Profile::Capture] {
            let report = judge(&spec, &plan(profile), Vec::new(), AS_IS, &see);
            let text = report.to_text();
            let bad = !says.is_empty();
            let fails: &[&str] = match bad && profile != Profile::Capture {
                true => &["content.picture"],
                false => &[],
            };
            assert_eq!(failing(&report), fails, "{name}, {profile}: {text}");
            let warns = status(&report, "content.picture") == Status::Warn;
            assert_eq!(warns, bad && profile == Profile::Capture, "{name}: {text}");
            assert!(text.contains(says), "{name}: {text}");
        }
    }
}

/// How a real game's clip looks and sounds, 10 pictures a second.
#[derive(Clone)]
struct Game {
    seconds: u32,
    /// The black pictures.
    black: Range<usize>,
    /// The pictures that show what the one before them all did.
    still: Range<usize>,
    /// Whether a cursor moves over them.
    cursor: bool,
    /// The track that is silent from 2 s on, and for how many seconds.
    silent: (&'static str, usize),
    /// Whether each right channel is its left's opposite, so that (L+R)/2 is silent.
    wide: bool,
}

/// 30 s that move and sound throughout.
const GAME: Game = Game {
    seconds: 30,
    black: 0..0,
    still: 0..0,
    cursor: false,
    silent: ("", 0),
    wide: false,
};

/// The clip's report under `profile`.
fn play(profile: Profile, game: &Game) -> Report {
    static MOVING: OnceLock<Vec<Picture>> = OnceLock::new();
    // The layout scrolled by some rows, so no barcode is where it belongs, and never the same in
    // two pictures running.
    let moving = MOVING.get_or_init(|| {
        let motion = Options {
            pattern: Pattern::Motion,
            ..options()
        };
        let content = (0..8).map(|k| 1_000 + 18 * k).collect();
        let size = Size::new(320, 180).unwrap();
        let decoder = Synthetic::new(size, motion, content, Damage::default());
        (0..8).map(|i| decoder.frame(i).unwrap()).collect()
    });
    let see = |i: usize| {
        let still = game.still.contains(&i);
        let shown = if still { game.still.start - 1 } else { i };
        let mut p = moving[shown % 8].clone();
        if still && game.cursor {
            for row in 88..91 {
                p.y[row * 320 + i..][..2].fill(235);
            }
        }
        if game.black.contains(&i) {
            p.y.fill(16);
            p.cb.fill(128);
            p.cr.fill(128);
        }
        p
    };
    let mut spec = spec(10, game.seconds);
    let plan = if profile.is_share_export() {
        spec.audio.truncate(1);
        Plan::new(profile, false, None)
    } else {
        let text = format!(
            r#"{{"kairo_expect":1,"size":[320,180],"fps":10,"seconds":{},"tracks":[
            {{"title":"Mix","channels":2,"default":true}},
            {{"title":"Game","channels":2,"default":false}},
            {{"title":"Mic","channels":1,"default":false}}]}}"#,
            game.seconds
        );
        Plan::new(profile, false, Some(Expect::parse(&text).unwrap()))
    };
    // A sound a second on every track.
    let track = |t: &AudioSpec| SyntheticAudio {
        frames: t.deltas.len() * 1_024,
        sounds: (0..game.seconds)
            .map(|s| (Sound::Beep(700.0), f64::from(s), 0.0))
            .collect(),
        noise_db: None,
    };
    let tracks = spec.audio.iter().map(track).collect();
    let hush = |title: &str, channels: usize, x: &mut [f32]| {
        if title == game.silent.0 {
            x[2 * 48_000 * channels..][..game.silent.1 * 48_000 * channels].fill(0.0);
        }
        if game.wide && channels == 2 {
            x.iter_mut().skip(1).step_by(2).for_each(|v| *v = -*v);
        }
    };
    judge(&spec, &plan.unwrap(), tracks, &hush, &see)
}

#[test]
fn a_real_game_black_still_or_silent_for_long_needs_a_look() {
    let (engine, share) = (Profile::Engine, Profile::Share);
    let black = |black| Game { black, ..GAME };
    let still = |still| Game { still, ..GAME };
    let silent = |on, seconds| Game {
        silent: (on, seconds),
        ..GAME
    };
    let cases = [
        ("moving and heard", engine, GAME, ""),
        (
            "black after 1 s",
            engine,
            black(10..300),
            "black pictures for 29.0 s from 1.0 s on",
        ),
        ("4.9 s of a black loading screen", engine, black(30..79), ""),
        (
            "black for 5 s",
            engine,
            black(30..80),
            "black pictures for 5.0 s from 3.0 s on",
        ),
        // The picture that is repeated counts too.
        (
            "frozen after 12 s",
            engine,
            still(121..300),
            "the same picture for 18.0 s from 12.0 s on",
        ),
        (
            "a menu that stands still for 9.9 s",
            engine,
            still(31..129),
            "",
        ),
        (
            "still for 10 s",
            engine,
            still(31..130),
            "the same picture for 10.0 s from 3.0 s on",
        ),
        (
            "a still menu with a moving cursor",
            engine,
            Game {
                cursor: true,
                ..still(31..230)
            },
            "",
        ),
        ("8.9 s without game sound", engine, silent("Game", 8), ""),
        (
            "20 s without game sound, though the Mix has some",
            engine,
            silent("Game", 20),
            "Game: digital silence for 20.9 s from 1.1 s on",
        ),
        (
            "a silent Mix",
            engine,
            silent("Mix", 20),
            "Mix: digital silence for 20.9 s",
        ),
        ("nobody speaks", engine, silent("Mic", 20), ""),
        (
            "a sound that (L+R)/2 cancels",
            engine,
            Game { wide: true, ..GAME },
            "",
        ),
        // A clip under twice a limit is judged on half its length.
        (
            "half of a 6 s clip black",
            engine,
            Game {
                seconds: 6,
                ..black(29..60)
            },
            "black pictures for 3.1 s from 2.9 s on",
        ),
        ("a good share copy", share, GAME, ""),
        (
            "a share copy whose one track is silent",
            share,
            silent("Mix", 20),
            "Mix: digital silence for 20.9 s",
        ),
    ];
    for (name, profile, game, says) in cases {
        let report = play(profile, &game);
        let text = report.to_text();
        assert!(failing(&report).is_empty(), "{name}: {text}");
        // Neither the verdict nor the exit code lets a clip that needs a look count as good.
        let code = report.verdict.exit_code();
        assert_eq!(code, if says.is_empty() { 0 } else { 3 }, "{name}: {text}");
        let line = "  LOOK      content.look: needs a person's look: ";
        assert_eq!(text.contains(line), !says.is_empty(), "{name}: {text}");
        assert!(text.contains(says), "{name}: {text}");
    }
    // The testbed's own pattern says more than a look could.
    let report = check(&long_plan(Profile::Engine), long_audio(), AS_IS);
    assert_eq!(status(&report, "content.look"), Status::Skip);
}
