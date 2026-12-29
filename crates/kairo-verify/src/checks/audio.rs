// SPDX-License-Identifier: GPL-3.0-or-later
//! The audio checks (docs/research/16-verify-testbed/README.md §6.3–6.5, signals.md §3.3–3.7):
//! `av.offset`, `av.offset_tight`, `av.inter_track`, `audio.tone_snr`, `audio.routing` and
//! `audio.cue`, from each audio track's (L+R)/2 and the pictures' barcode line.
//!
//! Audio sample s of a track plays at s / 48 kHz on the clip's timeline, AAC priming included,
//! and a picture at its own sample's presentation time: both from Kairo's sample tables, with no
//! edit list (`container.no_editlist` owns that). Every second of the clip has a [`Slot`] for each
//! tone a track should carry: the game's at flash m, where the barcode line or the testbed's log
//! puts testbed frame F·m; the voice's and the mic's by `kairo-tone`'s log, a synthetic clip's
//! flashes, or the beeps found. Every track is measured at every slot, so a beep lost, too quiet,
//! gone from one channel, or in a second the schedule leaves silent shows wherever it is.

use std::collections::{BTreeMap, BTreeSet};

use kairo_core::testsig;

use serde_json::{Value, json};

use super::Outcome;
use super::source::Source;
use crate::analyze::Line;
use crate::analyze::audio::{self, Beep, CueMatch, Detector, MS, RATE};
use crate::expect::Tone;
use crate::profile::{self, Plan, Profile};

/// The tones the clips carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// The testbed's 1 kHz beep, at each flash.
    Game,
    /// The voice-tone process's 2 kHz beep, at k s + 0.5 s on the performance counter.
    Voice,
    /// The 3 kHz mic marker, at k s + 0.25 s in synthetic clips.
    Mic,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Game, Kind::Voice, Kind::Mic];

    /// Its beep, as the testbed, `kairo-tone` and `synth` play it.
    fn beep(self) -> testsig::Tone {
        match self {
            Self::Game => testsig::Tone::Game,
            Self::Voice => testsig::Tone::Voice,
            Self::Mic => testsig::Tone::Mic,
        }
    }

    pub fn hz(self) -> f64 {
        f64::from(self.beep().hz())
    }

    /// The track that carries it alone.
    fn own_track(self) -> &'static str {
        match self {
            Self::Game => "Game",
            Self::Voice => "Voice chat",
            Self::Mic => "Mic",
        }
    }

    /// How much quieter Kairo's mix plays it than its own track, in dB, unless told otherwise
    /// (`kairo_core::mix`).
    fn down_db(self) -> f64 {
        match self {
            Self::Voice => 3.0,
            Self::Game | Self::Mic => 0.0,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Voice => "voice",
            Self::Mic => "mic",
        }
    }
}

/// What a track should carry (README §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Expected {
    pub game: Tone,
    pub voice: Tone,
    pub mic: Tone,
    pub cue: Tone,
}

impl Expected {
    fn tone(&self, kind: Kind) -> Tone {
        match kind {
            Kind::Game => self.game,
            Kind::Voice => self.voice,
            Kind::Mic => self.mic,
        }
    }

    /// Track `index`, titled `title`: the expect file's tones when it lists that track with
    /// tones (a tone it leaves out is `any`, the cue `absent`); otherwise the engine's matrix
    /// (README §6.4, voice present in the Mix when a Voice chat track shows consent) or an
    /// export's single track.
    pub fn of(plan: &Plan, index: usize, title: &str, has_voice_track: bool) -> Self {
        if let Some(track) = plan
            .expect
            .as_ref()
            .and_then(|e| e.tracks.get(index))
            .filter(|t| t.title == title && !t.tones.is_empty())
        {
            let get = |name: &str, default| track.tones.get(name).copied().unwrap_or(default);
            return Self {
                game: get("game", Tone::Any),
                voice: get("voice", Tone::Any),
                mic: get("mic", Tone::Any),
                cue: get("cue", Tone::Absent),
            };
        }
        let (present, absent, any) = (Tone::Present, Tone::Absent, Tone::Any);
        if plan.profile.is_share_export() {
            let voice = if plan.voice_included { present } else { absent };
            return Self {
                game: present,
                voice,
                mic: any,
                cue: absent,
            };
        }
        // Everything else holds the game only in plan A; plan B and Windows 10 hear it there
        // too (README §6.4), so without tones from an expect file it may carry it.
        let (game, voice) = match title {
            "Mix" => (present, if has_voice_track { present } else { absent }),
            "Game" => (present, absent),
            "Voice chat" => (absent, present),
            "Everything else" => (any, absent),
            _ => (any, any),
        };
        Self {
            game,
            voice,
            mic: any,
            cue: absent,
        }
    }
}

/// One audio track as the checks see it.
pub(crate) struct Track<'a> {
    pub title: String,
    pub expected: Expected,
    /// Its (L+R)/2 at 48 kHz.
    pub samples: &'a [f32],
    /// Its (L−R)/2; empty unless it is stereo.
    pub side: &'a [f32],
    /// Whether it was cut at [`profile::AUDIO_MAX_SECONDS`], so it ends before the clip does.
    pub truncated: bool,
}

impl Track<'_> {
    /// Its left and right channels over `span`, the same for a mono track; `None` past its end.
    fn channels(&self, span: std::ops::Range<usize>) -> Option<[Vec<f32>; 2]> {
        let mid = self.samples.get(span.clone())?;
        let side = self.side.get(span).unwrap_or(&[]);
        Some([1.0, -1.0].map(|sign| {
            let side = side.iter().copied().chain(std::iter::repeat(0.0));
            mid.iter().zip(side).map(|(m, s)| m + sign * s).collect()
        }))
    }

    /// The narrowband level of `hz` over the steady part of a beep that starts at `at`: the
    /// downmix's, the left channel's and the right's. Past the track's end it is silence: the
    /// track stopped early; past the 10-minute cap it isn't known.
    fn levels(&self, hz: f64, at: f64) -> Option<[f64; 3]> {
        let (start, len) = audio::plateau(at)?;
        let Some([left, right]) = self.channels(start..start + len) else {
            return (!self.truncated).then_some([audio::db(0.0); 3]);
        };
        let level = |x: &[f32], start| audio::level_db(x, hz, start, len);
        Some([
            level(self.samples, start)?,
            level(&left, 0)?,
            level(&right, 0)?,
        ])
    }
}

/// One second's beep of a tone: where it belongs, and whether one plays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Slot {
    /// The game beep's flash, the others' second.
    pub second: i64,
    /// Its onset, in samples.
    pub at: f64,
    /// False in a second the schedule leaves silent ([`testsig::Tone::plays`]).
    pub due: bool,
}

/// Where the game beeps belong by the pictures: at each flash m the clip shows.
pub(crate) fn game_expected(
    line: &Line,
    numbers: &[Option<i64>],
    pts: &[i64],
    timescale: u64,
    flash_fps: u32,
) -> Vec<Slot> {
    // (testbed frame, clip time) of the readable frames after the held frame 0.
    let points: Vec<(i64, f64)> = numbers
        .iter()
        .zip(pts)
        .skip(1)
        .filter_map(|(n, &t)| Some(((*n)?, t as f64)))
        .collect();
    let (Some(first), Some(last)) = (
        points.iter().map(|p| p.0).min(),
        points.iter().map(|p| p.0).max(),
    ) else {
        return Vec::new();
    };
    let f = i64::from(flash_fps.max(1));
    let window = 0.5 * timescale as f64;
    let mut out = Vec::new();
    for m in first.div_euclid(f)..=last.div_euclid(f) + 1 {
        let n_f = f * m;
        if n_f < first || n_f > last {
            continue;
        }
        let predicted = line.alpha + line.beta * n_f as f64;
        // α_m: the 5th percentile of t − β·N over the frames within 0.5 s, so the line goes
        // through the freshest frames there (README §6.3 av.offset).
        let mut offsets: Vec<f64> = points
            .iter()
            .filter(|&&(_, t)| (t - predicted).abs() <= window)
            .map(|&(n, t)| t - line.beta * n as f64)
            .collect();
        if offsets.is_empty() {
            continue;
        }
        offsets.sort_by(f64::total_cmp);
        let alpha = offsets[((offsets.len() - 1) as f64 * 0.05).floor() as usize];
        let ticks = alpha + line.beta * n_f as f64;
        out.push(Slot {
            second: m,
            at: ticks / timescale as f64 * RATE,
            due: Kind::Game.beep().plays(m),
        });
    }
    out
}

/// The slot of `second` by a log, on the clip's clock (`clock`, from [`Source::clip_clock`]):
/// where its line says the beep played or, without a line, at `rest` if the schedule leaves the
/// second silent. `None` for a beep the log can't place.
fn logged(
    kind: Kind,
    second: i64,
    line: Option<Option<f64>>,
    rest: Option<f64>,
    clock: f64,
) -> Option<Slot> {
    let (at, due) = match line {
        Some(played) => (played?, true),
        None if !kind.beep().plays(second) => (rest?, false),
        None => return None,
    };
    Some(Slot {
        second,
        at: (at + clock) * RATE,
        due,
    })
}

/// Where the game beeps belong by the testbed's log (README §6.3 `av.offset`, with logs): beep m
/// at the time it played, for the flashes the clip shows. Comparing the clip's beeps with these is
/// exact A/V: the testbed's own aim, played against shown, drops out.
pub(crate) fn game_from_log(source: &Source, clock: f64, numbers: &[Option<i64>]) -> Vec<Slot> {
    let readable = numbers.iter().flatten();
    let (Some(&first), Some(&last)) = (readable.clone().min(), readable.max()) else {
        return Vec::new();
    };
    let lines: BTreeMap<i64, Option<f64>> = source.beeps.iter().map(|b| (b.0, b.2)).collect();
    let f = i64::from(source.nominal_fps.max(1));
    (first.div_euclid(f)..=last.div_euclid(f))
        .filter(|m| f * m >= first)
        .filter_map(|m| {
            let line = lines.get(&m).copied();
            logged(Kind::Game, m, line, source.display_s(f * m), clock)
        })
        .collect()
}

/// Where the voice beeps belong by `kairo-tone`'s log (`voices`: number, played time), `offset`
/// seconds into each second of the performance counter, within a clip of `length` samples.
pub(crate) fn voice_from_log(
    voices: &[(i64, f64)],
    offset: f64,
    clock: f64,
    length: f64,
) -> Vec<Slot> {
    let lines: BTreeMap<i64, f64> = voices
        .iter()
        .map(|&(_, played)| ((played - offset).round() as i64, played))
        .collect();
    let first = (-clock - offset).ceil();
    let last = (length / RATE - clock - offset).floor();
    (first as i64..=last as i64)
        .filter_map(|second| {
            let line = lines.get(&second).copied().map(Some);
            let rest = Some(second as f64 + offset);
            logged(Kind::Voice, second, line, rest, clock)
        })
        .collect()
}

/// Where `kind`'s beeps belong in a synthetic clip, whose seconds start at its flashes: after
/// each of the `game` slots, and after the flash before the first.
fn on_flashes(kind: Kind, game: &[Slot]) -> Vec<Slot> {
    let before = game.first().map(|s| (s.second - 1, s.at - RATE));
    before
        .into_iter()
        .chain(game.iter().map(|s| (s.second, s.at)))
        .map(|(second, flash)| Slot {
            second,
            at: flash + f64::from(kind.beep().offset_ms()) * MS,
            due: kind.beep().plays(second),
        })
        .collect()
}

/// Where `kind`'s beeps belong when nothing but the `found` ones, in order, says: a second apart
/// in a clip of `length` samples. The silent seconds are the ones that fit the beeps found best,
/// so this can't tell sound that is whole seconds off, and in a clip shorter than
/// [`testsig::REST_EVERY`] seconds one lost beep can pass for a silent second.
fn on_found(kind: Kind, found: &[f64], length: f64) -> Vec<Slot> {
    let Some(&base) = found.first() else {
        return Vec::new();
    };
    let at = |k: i64| base + k as f64 * RATE;
    let heard: BTreeSet<i64> = found
        .iter()
        .map(|f| ((f - base) / RATE).round() as i64)
        .collect();
    let seconds: Vec<i64> = ((-base / RATE).floor() as i64..=(length / RATE).ceil() as i64)
        .filter(|&k| fits(at(k), length))
        .collect();
    let misfits = |first: &i64| {
        let odd = |k: &&i64| kind.beep().plays(first + **k) != heard.contains(*k);
        seconds.iter().filter(odd).count()
    };
    let first = (0..testsig::REST_EVERY).min_by_key(misfits).unwrap_or(0);
    seconds
        .iter()
        .map(|&k| Slot {
            second: first + k,
            at: at(k),
            due: heard.contains(&k) || kind.beep().plays(first + k),
        })
        .collect()
}

/// Whether a beep that belongs at `at` is whole in a clip of `length` samples, even as far off
/// its picture as [`av_offset`] allows.
fn fits(at: f64, length: f64) -> bool {
    let slack = profile::AV_MAX_MS * MS;
    at >= slack && at + BEEP_LEN + slack <= length
}

/// What was played while the clip was recorded, as far as its pictures and the logs say.
pub(crate) struct Played {
    /// The game beeps' slots and how they were placed, for the report; or why there are none.
    pub game: Result<(Vec<Slot>, &'static str), String>,
    /// The voice beeps' slots by `kairo-tone`'s log.
    pub voice: Option<Vec<Slot>>,
    /// The voice beep's peak, in dBFS.
    pub voice_db: f64,
    /// Whether the voice and the mic marker keep to the flashes, as in a synthetic clip.
    pub synthetic: bool,
    /// Whether the Mic track is a real microphone's, as in a save: the Mix then holds its room too.
    pub live: bool,
}

/// The beeps and levels each track shows in every slot, worked out once for all six checks.
pub(crate) struct Audio<'a> {
    tracks: Vec<Track<'a>>,
    detectors: BTreeMap<Kind, Detector>,
    /// Per tone, where its beeps belong; empty for a tone no track should carry, or none does.
    slots: BTreeMap<Kind, Vec<Slot>>,
    /// Per track, per tone, the beep measured in each slot.
    beeps: Vec<BTreeMap<Kind, Vec<Option<Beep>>>>,
    /// Per track, per tone, the levels in each slot ([`Track::levels`]).
    levels: Vec<BTreeMap<Kind, Vec<Option<[f64; 3]>>>>,
    /// Per track, per tone without slots, the loudest 80 ms window of a sliding scan: of all, and
    /// of those the microphone doesn't explain ([`Audio::room`]).
    scans: Vec<BTreeMap<Kind, [f64; 2]>>,
    /// Per tone the Mix should carry, for each slot, what it can show there [`Beside`] the room;
    /// empty without one.
    beside: BTreeMap<Kind, Vec<Beside>>,
    /// Per tone, for each slot, how loud the room explains the tone in the Mix ([`explained`]).
    room_db: BTreeMap<Kind, Vec<f64>>,
    /// Per track, the cue's best match, and the cue's length in samples.
    cues: Vec<Option<CueMatch>>,
    cue_len: f64,
    /// The Mic track of a save, whose room its Mix holds as well: what the Mix shows is held against
    /// what its own tracks add up to there, since a voice or music in the room covers the beeps and
    /// has sound at every tone.
    room: Option<usize>,
    /// Why the pictures place no game beeps, when they don't.
    no_game: Option<String>,
    /// How the game's slots were placed, for the report.
    game_via: &'static str,
    /// Whether the voice's slots come from `kairo-tone`'s log.
    voice_logged: bool,
    voice_db: f64,
}

/// How far a beep is searched for around its slot on a track that should carry it: ±250 ms, then
/// ±500 ms (half way to the next) where none is that close. On another track, ±100 ms around the
/// carrying track's beep.
const NEAR_RADIUS: f64 = 250.0 * MS;
const WIDE_RADIUS: f64 = 500.0 * MS;
const EVENT_RADIUS: f64 = 100.0 * MS;

/// A beep's length, in samples.
const BEEP_LEN: f64 = testsig::BEEP_MS as f64 * MS;

/// What the Mix can show of one beep beside the sound of the room: the track that carries that beep
/// by itself and the Mic track, added up.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Beside {
    /// Whether the other track has the beep and the room hides it from the detector, or moves where
    /// the detector sees it start, so the Mix can't be timed by it. Its level still says it is
    /// there: one 33 ms from its place on the other track reads 3 dB less.
    hidden: bool,
    /// The levels it reads with the room's sound on it, as [`Track::levels`] gives them.
    levels: Option<[f64; 3]>,
}

impl Beside {
    /// The beep at `at` on `carrier`, which `has` it, `down` dB quieter in the mix, beside `room`.
    fn new(
        detector: &Detector,
        (carrier, down): (&Track<'_>, f64),
        room: &Track<'_>,
        (at, has): (f64, bool),
    ) -> Self {
        let gain = 10_f64.powf(-down / 20.0) as f32;
        let from = (at - WIDE_RADIUS - BEEP_LEN).max(0.0) as usize;
        let to = (at + WIDE_RADIUS + 2.0 * BEEP_LEN) as usize;
        let sample = |x: &[f32], n: usize| x.get(n).copied().unwrap_or(0.0);
        let shows = |louder_db: f64| {
            let loud = 10_f64.powf(louder_db / 20.0) as f32;
            let both: Vec<f32> = (from..to)
                .map(|n| gain * sample(carrier.samples, n) + loud * sample(room.samples, n))
                .collect();
            let at = at - from as f64;
            search(detector, &both, at)
                .filter(|b| detector.counts(b))
                .is_some_and(|b| (b.at - at).abs() <= profile::AV_INTER_TRACK_MS * MS)
        };
        // The two tracks' AAC noise differs, so a beep the room all but hides counts as hidden.
        let hidden = has && !(shows(0.0) && shows(profile::ROUTING_LEVEL_TOLERANCE_DB));
        let levels = audio::plateau(at).and_then(|(start, len)| {
            let span = start..start + len;
            let (own, heard) = (carrier.channels(span.clone())?, room.channels(span)?);
            let add = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| gain * a + b).collect();
            let [left, right]: [Vec<f32>; 2] = [add(&own[0], &heard[0]), add(&own[1], &heard[1])];
            let mid: Vec<f32> = left
                .iter()
                .zip(&right)
                .map(|(l, r)| (l + r) / 2.0)
                .collect();
            let level = |x: &[f32]| audio::level_db(x, detector.hz(), 0, len);
            Some([level(&mid)?, level(&left)?, level(&right)?])
        });
        Self { hidden, levels }
    }
}

/// The loudest `hz` that `room`, what the microphone heard, explains in the Mix over the `len`
/// samples from `start`, in dBFS: its own level there and [`profile::ROUTING_LEVEL_TOLERANCE_DB`]
/// more, or [`profile::ROUTING_ROOM_NOISE_DB`] under all of its sound from 40 ms before to 40 ms
/// after, since each track's AAC adds its own noise to a loud sound and spreads it over 42.7 ms.
fn explained(room: &[f32], hz: f64, start: usize, len: usize) -> f64 {
    let around = (40.0 * MS) as usize;
    let (from, to) = (start.saturating_sub(around), start + len + around);
    let near = &room[from.min(room.len())..to.min(room.len())];
    let power: f64 = near.iter().map(|&v| f64::from(v).powi(2)).sum();
    let all = audio::db((power / near.len().max(1) as f64).sqrt());
    let own = audio::level_db(room, hz, start, len).unwrap_or(audio::db(0.0));
    (own + profile::ROUTING_LEVEL_TOLERANCE_DB).max(all - profile::ROUTING_ROOM_NOISE_DB)
}

/// The beep of `detector`'s tone nearest its slot at `at` on a track that should carry it. It is
/// searched for further out where none that counts is near, so a late or slipping one is timed
/// rather than missed.
fn search(detector: &Detector, x: &[f32], at: f64) -> Option<Beep> {
    let near = detector.measure(x, at, NEAR_RADIUS);
    near.filter(|b| detector.counts(b))
        .or_else(|| detector.find(x, at, WIDE_RADIUS))
        .or(near)
}

/// One beep timed against the pictures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Timed {
    /// The flash it belongs to, for the game beep; `None` for a voice or mic beep.
    pub flash: Option<i64>,
    /// Where it should start (the game beep) or starts, in seconds.
    pub at_s: f64,
    /// How far after its picture it plays, in ms; `None` where a track that carries the beep has
    /// none within [`WIDE_RADIUS`] of its slot.
    pub offset_ms: Option<f64>,
    /// Whether one that isn't found is hidden by the room ([`Beside::hidden`]).
    pub hidden: bool,
}

impl Timed {
    /// The beep, for messages: its flash and time, or its time.
    fn label(&self, kind: &str) -> String {
        match self.flash {
            Some(m) => format!("the {kind} beep of flash {m} at {:.3} s", self.at_s),
            None => format!("the {kind} beep at {:.3} s", self.at_s),
        }
    }
}

/// Prefers the track titled `first`, then the Mix, then the others in order.
fn preference(tracks: &[Track<'_>], first: &str) -> Vec<usize> {
    let mut order: Vec<usize> = (0..tracks.len()).collect();
    order.sort_by_key(|&i| match tracks[i].title.as_str() {
        t if t == first => 0,
        "Mix" => 1,
        _ => 2,
    });
    order
}

impl<'a> Audio<'a> {
    /// Measures `tracks` against what was `played`. `cue` is the cue's PCM at 48 kHz.
    pub fn new(mut tracks: Vec<Track<'a>>, played: Played, cue: &[f32]) -> Self {
        let detectors: BTreeMap<Kind, Detector> = Kind::ALL
            .iter()
            .map(|&k| (k, Detector::new(k.hz())))
            .collect();
        // An engine save isn't told whether a mic marker was played: one at the marker's own
        // level in the Mix or on the Mic track says so, and belongs in both.
        let unsaid: Vec<usize> = (0..tracks.len())
            .filter(|&i| matches!(tracks[i].title.as_str(), "Mix" | "Mic"))
            .filter(|&i| tracks[i].expected.mic == Tone::Any)
            .collect();
        let marker = |b: &Beep| {
            (b.level_db - testsig::BEEP_PEAK_DBFS).abs() <= profile::ROUTING_LEVEL_TOLERANCE_DB
        };
        if unsaid.iter().any(|&i| {
            let found = detectors[&Kind::Mic].scan(tracks[i].samples);
            found.iter().any(marker)
        }) {
            for i in unsaid {
                tracks[i].expected.mic = Tone::Present;
            }
        }
        let (game, game_via, no_game) = match played.game {
            Ok((game, via)) => (Some(game), via, None),
            Err(why) => (None, "game beeps", Some(why)),
        };
        let longest = tracks.iter().map(|t| t.samples.len()).max().unwrap_or(0) as f64;
        let named = |title: &str| tracks.iter().position(|t| t.title == title);
        let mix = named("Mix");
        let room = named("Mic").filter(|_| played.live && mix.is_some());
        let mut beside = BTreeMap::new();
        let mut room_db = BTreeMap::new();
        let mut slots = BTreeMap::new();
        let mut beeps: Vec<BTreeMap<Kind, Vec<Option<Beep>>>> =
            tracks.iter().map(|_| BTreeMap::new()).collect();
        let mut levels: Vec<BTreeMap<Kind, Vec<Option<[f64; 3]>>>> =
            tracks.iter().map(|_| BTreeMap::new()).collect();
        let mut scans: Vec<BTreeMap<Kind, [f64; 2]>> =
            tracks.iter().map(|_| BTreeMap::new()).collect();
        let mut game_windows: Vec<(f64, f64)> = Vec::new();
        for (&kind, detector) in &detectors {
            let counts = |b: &Beep| detector.counts(b);
            let carriers: Vec<usize> = preference(&tracks, kind.own_track())
                .into_iter()
                .filter(|&i| tracks[i].expected.tone(kind) == Tone::Present)
                .collect();
            let mut placed = match (kind, &game, &played.voice) {
                _ if carriers.is_empty() => Vec::new(),
                (Kind::Game, Some(game), _) => game.clone(),
                (Kind::Voice, _, Some(voice)) => voice.clone(),
                (Kind::Voice | Kind::Mic, Some(game), _) if played.synthetic => {
                    on_flashes(kind, game)
                }
                _ => {
                    let scan = |&i: &usize| detector.scan(tracks[i].samples);
                    let mut found: Vec<f64> =
                        carriers.iter().flat_map(scan).map(|b| b.at).collect();
                    found.sort_by(f64::total_cmp);
                    on_found(kind, &found, longest)
                }
            };
            placed.retain(|s| fits(s.at, longest));
            for &i in &carriers {
                let find = |s: &Slot| search(detector, tracks[i].samples, s.at);
                beeps[i].insert(kind, placed.iter().map(find).collect());
            }
            // The others are measured where the first carrying track's beep is.
            let onsets: Vec<f64> = placed
                .iter()
                .enumerate()
                .map(|(j, s)| {
                    carriers
                        .iter()
                        .find_map(|&i| beeps[i][&kind][j].filter(counts))
                        .map_or(s.at, |b| b.at)
                })
                .collect();
            for (i, track) in tracks.iter().enumerate() {
                let beeps = beeps[i].entry(kind).or_insert_with(|| {
                    let near = |&at: &f64| detector.measure(track.samples, at, EVENT_RADIUS);
                    onsets.iter().map(near).collect()
                });
                let level = |(&at, beep): (&f64, &Option<Beep>)| {
                    track.levels(kind.hz(), beep.filter(counts).map_or(at, |b| b.at))
                };
                levels[i].insert(kind, onsets.iter().zip(&*beeps).map(level).collect());
                if placed.is_empty() {
                    let heard = room.filter(|_| mix == Some(i)).map(|r| tracks[r].samples);
                    let scan = scan_level(track.samples, kind.hz(), &game_windows, heard);
                    scans[i].insert(kind, scan);
                }
            }
            if let (Some(mix), Some(room)) = (mix, room) {
                let heard = |&at: &f64| {
                    let (start, len) = audio::plateau(at).unwrap_or_default();
                    explained(tracks[room].samples, kind.hz(), start, len)
                };
                room_db.insert(kind, onsets.iter().map(heard).collect());
                // What the Mix can show of each beep that another track carries by itself.
                if carriers.contains(&mix)
                    && let Some(&own) = carriers.iter().find(|&&i| i != mix && i != room)
                {
                    let has = beeps[own][&kind].iter().map(|b| b.filter(counts).is_some());
                    let own = (&tracks[own], kind.down_db());
                    let new = |at| Beside::new(detector, own, &tracks[room], at);
                    beside.insert(kind, onsets.iter().copied().zip(has).map(new).collect());
                }
            }
            if kind == Kind::Game {
                let around = |&at: &f64| (at - 10.0 * MS, at + BEEP_LEN + 10.0 * MS);
                game_windows = onsets.iter().map(around).collect();
            }
            slots.insert(kind, placed);
        }
        let cues = tracks
            .iter()
            .map(|t| audio::match_cue(t.samples, cue))
            .collect();
        Self {
            tracks,
            detectors,
            slots,
            beeps,
            levels,
            scans,
            beside,
            room_db,
            cues,
            cue_len: cue.len() as f64,
            room,
            no_game,
            game_via,
            voice_logged: played.voice.is_some(),
            voice_db: played.voice_db,
        }
    }

    /// The beep of `kind` that counts on track `i` in each slot.
    fn counted(&self, i: usize, kind: Kind) -> impl Iterator<Item = (&Slot, Option<Beep>)> {
        let detector = &self.detectors[&kind];
        self.slots[&kind]
            .iter()
            .zip(&self.beeps[i][&kind])
            .map(|(slot, beep)| (slot, beep.filter(|b| detector.counts(b))))
    }

    /// What track `i` can show of the beep of `kind` in slot `j` beside the sound of the room; `None`
    /// unless it is the Mix of a save.
    fn beside(&self, i: usize, kind: Kind, j: usize) -> Option<&Beside> {
        self.beside
            .get(&kind)
            .filter(|_| self.holds_room(i))?
            .get(j)
    }

    /// Whether track `i` holds the room's sound besides what it was played: the Mix of a save.
    fn holds_room(&self, i: usize) -> bool {
        self.room.is_some() && self.tracks[i].title == "Mix"
    }

    /// The beeps of `kind` due on track `i` timed against their slots; `None` on a track that
    /// shouldn't carry them, or has none at all, which is routing's to judge.
    fn timed(&self, i: usize, kind: Kind) -> Option<Vec<Timed>> {
        if self.tracks[i].expected.tone(kind) != Tone::Present {
            return None;
        }
        let end = self.tracks[i].samples.len() as f64;
        let timed: Vec<Timed> = self
            .counted(i, kind)
            .enumerate()
            // A beep that would run past the track's end isn't expected in it.
            .filter(|(_, (slot, beep))| slot.due && (beep.is_some() || slot.at + BEEP_LEN <= end))
            .map(|(j, (slot, beep))| Timed {
                flash: (kind == Kind::Game).then_some(slot.second),
                at_s: slot.at / RATE,
                offset_ms: beep.map(|b| (b.at - slot.at) / MS),
                hidden: beep.is_none() && self.beside(i, kind, j).is_some_and(|b| b.hidden),
            })
            .collect();
        timed.iter().any(|t| t.offset_ms.is_some()).then_some(timed)
    }

    /// Each track's beeps timed against the pictures (README §6.3 av.offset), with how. A track
    /// that should carry the game beep and does is timed at every flash that has one, and with
    /// `kairo-tone`'s log a voice track at every beep the log places in it, never through the Mix,
    /// which shares any delay of the voice path; a beep not found counts as missing. Otherwise a
    /// voice-only or mic-only track is timed through the anchor, the Mix if it times the game
    /// beep, else the first track that does: each of its beeps is the anchor's offset at the
    /// nearest flash plus the beep's distance from the anchor's same beep.
    fn offsets(&self) -> Vec<Option<(Vec<Timed>, Kind, String)>> {
        let direct: Vec<Option<Vec<Timed>>> = (0..self.tracks.len())
            .map(|i| self.timed(i, Kind::Game))
            .collect();
        let anchor = preference(&self.tracks, "Mix")
            .into_iter()
            .find(|&i| direct[i].is_some());
        (0..self.tracks.len())
            .map(|i| {
                if let Some(timed) = &direct[i] {
                    return Some((timed.clone(), Kind::Game, self.game_via.to_owned()));
                }
                if self.voice_logged && self.tracks[i].expected.voice == Tone::Present {
                    let via = "voice beeps, against kairo-tone's log".to_owned();
                    return Some((self.timed(i, Kind::Voice)?, Kind::Voice, via));
                }
                let a = anchor.filter(|&a| a != i)?;
                let anchor_timed: Vec<(f64, f64)> = direct[a]
                    .as_ref()?
                    .iter()
                    .filter_map(|t| Some((t.at_s, t.offset_ms?)))
                    .collect();
                [Kind::Voice, Kind::Mic].into_iter().find_map(|kind| {
                    if self.tracks[i].expected.tone(kind) != Tone::Present {
                        return None;
                    }
                    let timed: Vec<Timed> = self
                        .counted(i, kind)
                        .zip(self.counted(a, kind))
                        .filter_map(|((_, x), (_, y))| {
                            let (x, y) = (x?, y?);
                            let at = y.at / RATE;
                            let base = anchor_timed
                                .iter()
                                .min_by(|p, q| (p.0 - at).abs().total_cmp(&(q.0 - at).abs()))?
                                .1;
                            Some(Timed {
                                flash: None,
                                at_s: x.at / RATE,
                                offset_ms: Some(base + (x.at - y.at) / MS),
                                hidden: false,
                            })
                        })
                        .collect();
                    (!timed.is_empty()).then(|| {
                        let what = if kind == Kind::Voice {
                            "voice beeps"
                        } else {
                            "mic markers"
                        };
                        (
                            timed,
                            kind,
                            format!("{what}, through {}", self.tracks[a].title),
                        )
                    })
                })
            })
            .collect()
    }

    /// The levels a beep of `kind` may read on track `i`, in dBFS: the one it was played at, ±
    /// [`profile::ROUTING_LEVEL_TOLERANCE_DB`]. Kairo's mix plays voice chat quieter
    /// ([`Kind::down_db`]) and a synthetic clip's doesn't, so off its own track a voice beep may be
    /// that much quieter too.
    fn level_range(&self, i: usize, kind: Kind) -> (f64, f64) {
        let tolerance = profile::ROUTING_LEVEL_TOLERANCE_DB;
        let (played, down) = match kind {
            Kind::Voice if self.tracks[i].title == kind.own_track() => (self.voice_db, 0.0),
            Kind::Voice => (self.voice_db, kind.down_db()),
            Kind::Game | Kind::Mic => (testsig::BEEP_PEAK_DBFS, 0.0),
        };
        (played - down - tolerance, played + tolerance)
    }

    /// The loudest 10 ms between track `i`'s first beep and its last, in either channel, as its
    /// time in seconds and its RMS in dBFS: at least 50 ms from every beep of any tone, found or
    /// due, since an AAC transform spreads one over 42.7 ms, and from the cue, which has its own
    /// check.
    fn between_beeps(&self, i: usize) -> Option<(f64, f64)> {
        let mut busy: Vec<(f64, f64)> = Vec::new();
        for kind in Kind::ALL {
            let carries = self.tracks[i].expected.tone(kind) == Tone::Present;
            for (slot, beep) in self.slots[&kind].iter().zip(&self.beeps[i][&kind]) {
                let due = (carries && slot.due).then_some(slot.at);
                busy.extend(beep.map(|b| b.at).or(due).map(|at| (at, at + BEEP_LEN)));
            }
        }
        let first = busy.iter().map(|b| b.0).min_by(f64::total_cmp)?;
        let last = busy.iter().map(|b| b.1).max_by(f64::total_cmp)?;
        let cue = self.cues[i].filter(|c| c.ncc >= profile::CUE_PRESENT_NCC);
        busy.extend(cue.map(|c| (c.at as f64, c.at as f64 + self.cue_len)));
        let (len, clear) = ((10.0 * MS) as usize, 50.0 * MS);
        (first.max(0.0) as usize..last as usize)
            .step_by(len)
            .filter(|&n| {
                let (from, to) = (n as f64, (n + len) as f64);
                !busy
                    .iter()
                    .any(|&(a, b)| from < b + clear && to > a - clear)
            })
            .filter_map(|n| {
                let rms = self.tracks[i].channels(n..n + len)?.map(|x| {
                    let power: f64 = x.iter().map(|&v| f64::from(v).powi(2)).sum();
                    audio::db((power / len as f64).sqrt())
                });
                Some((n as f64 / RATE, rms[0].max(rms[1])))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}

/// The loudest narrowband level of `hz` over 80 ms windows every 40 ms, skipping those that
/// touch `skip`: of all, and of those louder than `room`, what the microphone heard, explains.
/// −240 dBFS for a track too short for one.
fn scan_level(x: &[f32], hz: f64, skip: &[(f64, f64)], room: Option<&[f32]>) -> [f64; 2] {
    let len = (80.0 * MS) as usize;
    let hop = (40.0 * MS) as usize;
    let mut loudest = [audio::db(0.0); 2];
    let mut start = 0;
    while start + len <= x.len() {
        let (a, b) = (start as f64, (start + len) as f64);
        if !skip.iter().any(|&(s, e)| a < e && b > s)
            && let Some(level) = audio::level_db(x, hz, start, len)
        {
            loudest[0] = loudest[0].max(level);
            if level > loudest[1] && room.is_none_or(|r| level > explained(r, hz, start, len)) {
                loudest[1] = level;
            }
        }
        start += hop;
    }
    loudest
}

/// The median of `values`, if any.
fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(sorted[sorted.len() / 2])
}

fn fmt_ms(v: f64) -> String {
    format!("{v:+.2} ms")
}

/// `av.offset`: each track's beeps against the pictures, every event within 40 ms, no flash
/// without its beep on a track that carries the game beep, and no beep in a second the schedule
/// leaves silent, which is how sound that is whole seconds off shows. A beep that the room hides
/// in a save's Mix is counted, not failed: `audio.routing` still wants it there, at its level.
pub(crate) fn av_offset(audio: &Audio<'_>) -> Outcome {
    if let Some(why) = &audio.no_game {
        return Outcome::cannot(why.clone());
    }
    let limit = profile::AV_MAX_MS;
    let mut outcome = Outcome {
        limit: json!({"max_abs_ms": limit, "every_event": true, "source": "PLAN:351, README §6.5"}),
        ..Outcome::default()
    };
    let mut values = Vec::new();
    let mut medians = Vec::new();
    for (track, found) in audio.tracks.iter().zip(audio.offsets()) {
        let Some((timed, kind, how)) = found else {
            values.push(json!({"track": track.title, "measured": false}));
            continue;
        };
        let offsets: Vec<f64> = timed.iter().filter_map(|t| t.offset_ms).collect();
        let (min, max) = offsets
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &o| {
                (a.min(o), b.max(o))
            });
        let mid = median(&offsets).unwrap_or(0.0);
        let hidden = timed.iter().filter(|t| t.hidden).count();
        medians.push(match hidden {
            0 => format!("{} {}", track.title, fmt_ms(mid)),
            n => format!("{} {} ({n} hidden by the room)", track.title, fmt_ms(mid)),
        });
        values.push(json!({"track": track.title, "measured": true, "via": how,
                           "events": offsets.len(), "hidden": hidden,
                           "missing": timed.len() - offsets.len() - hidden,
                           "median_ms": mid, "min_ms": min, "max_ms": max}));
        for t in &timed {
            match t.offset_ms {
                Some(o) => outcome.require(o.abs() <= limit, || {
                    format!(
                        "{}: {} is {} off the pictures",
                        track.title,
                        t.label(kind.name()),
                        fmt_ms(o)
                    )
                }),
                None if t.hidden => {}
                None => outcome.fails.push(match t.flash {
                    Some(m) => format!(
                        "{}: no game beep within {} ms of flash {m} at {:.3} s",
                        track.title,
                        WIDE_RADIUS / MS,
                        t.at_s
                    ),
                    None => format!(
                        "{}: no {} beep within {} ms of where kairo-tone's log puts it, at {:.3} s",
                        track.title,
                        kind.name(),
                        WIDE_RADIUS / MS,
                        t.at_s
                    ),
                }),
            }
        }
    }
    for (i, track) in audio.tracks.iter().enumerate() {
        for kind in Kind::ALL {
            if track.expected.tone(kind) != Tone::Present {
                continue;
            }
            for (slot, beep) in audio.counted(i, kind).filter(|(slot, _)| !slot.due) {
                outcome.require(beep.is_none(), || {
                    format!(
                        "{}: a {} beep in the second at {:.3} s, which has none: the sound is whole seconds off",
                        track.title,
                        kind.name(),
                        slot.at / RATE
                    )
                });
            }
        }
    }
    if medians.is_empty() {
        return Outcome::cannot("no track carries a beep to time");
    }
    outcome.value = json!({"tracks": values});
    outcome.detail = medians.join(", ");
    outcome
}

/// `av.offset_tight`: M3 task 9's pair on the game-carrying tracks, median ≤10 ms and maximum
/// ≤21.3 ms.
pub(crate) fn av_offset_tight(audio: &Audio<'_>) -> Outcome {
    if let Some(why) = &audio.no_game {
        return Outcome::cannot(why.clone());
    }
    let (median_limit, max_limit) = profile::AV_TIGHT_MS;
    let mut outcome = Outcome {
        limit: json!({"median_abs_ms": median_limit, "max_abs_ms": max_limit, "source": "CB:1193 (M3 task 9)"}),
        ..Outcome::default()
    };
    let mut measured = 0;
    for (track, found) in audio.tracks.iter().zip(audio.offsets()) {
        let Some((timed, Kind::Game, _)) = found else {
            continue;
        };
        // A missing beep is av.offset's to report.
        let offsets: Vec<f64> = timed.iter().filter_map(|t| t.offset_ms).collect();
        measured += 1;
        let mid = median(&offsets).unwrap_or(0.0);
        let worst = offsets.iter().fold(0.0_f64, |a, &o| a.max(o.abs()));
        outcome.require(mid.abs() <= median_limit, || {
            format!(
                "{}: median {}, over {median_limit} ms",
                track.title,
                fmt_ms(mid)
            )
        });
        outcome.require(worst <= max_limit, || {
            format!(
                "{}: a beep {worst:.2} ms off, over {max_limit} ms",
                track.title
            )
        });
    }
    if measured == 0 {
        return Outcome::cannot("no track carries the game beep to time");
    }
    outcome.detail = format!("{measured} tracks within {median_limit}/{max_limit} ms");
    outcome
}

/// `av.inter_track`: the same beep on the Mix and on each other track that carries it agrees
/// within ±0.5 ms. Beeps pair by event, however far apart (each track is searched near the same
/// flash or onset); a track missing a beep the Mix has is routing's to judge. One the room hides in
/// a save's Mix isn't compared: the room can move its start by a cycle, 1 ms.
pub(crate) fn av_inter_track(audio: &Audio<'_>) -> Outcome {
    let limit = profile::AV_INTER_TRACK_MS;
    let mut outcome = Outcome {
        limit: json!({"max_abs_ms": limit, "source": "README §6.3 (proposed), PLAN:191"}),
        ..Outcome::default()
    };
    let Some(mix) = audio.tracks.iter().position(|t| t.title == "Mix") else {
        return Outcome::skip("no Mix track to compare the others with");
    };
    let mut pairs = Vec::new();
    for kind in Kind::ALL {
        if audio.tracks[mix].expected.tone(kind) != Tone::Present {
            continue;
        }
        for (i, track) in audio.tracks.iter().enumerate() {
            if i == mix || track.expected.tone(kind) != Tone::Present {
                continue;
            }
            let hidden = |j: usize| audio.beside(mix, kind, j).is_some_and(|b| b.hidden);
            let gaps: Vec<f64> = audio
                .counted(i, kind)
                .zip(audio.counted(mix, kind))
                .enumerate()
                .filter(|(j, _)| !hidden(*j))
                .filter_map(|(_, ((_, x), (_, y)))| Some((x?.at - y?.at) / MS))
                .collect();
            if gaps.is_empty() {
                continue;
            }
            let worst = gaps.iter().fold(0.0_f64, |a, &g| a.max(g.abs()));
            pairs.push(json!({"tone": kind.name(), "track": track.title, "beeps": gaps.len(), "max_abs_ms": worst}));
            outcome.require(worst <= limit, || {
                format!(
                    "{} beeps on {} and the Mix are up to {worst:.3} ms apart",
                    kind.name(),
                    track.title
                )
            });
        }
    }
    if pairs.is_empty() {
        return Outcome::skip("no beep is on both the Mix and another track");
    }
    outcome.detail = format!("{} track pairs within ±{limit} ms", pairs.len());
    outcome.value = json!({"pairs": pairs});
    outcome
}

/// `audio.tone_snr`: each beep a track should carry, fitted over its steady part, jointly with
/// any other tone there: SNR ≥35 dB and within 1 Hz; and between the beeps, nothing louder than
/// that leaves under them. In engine clips with a Mic track, and their `original` copies, noise
/// in the Mix and on the Mic track only warns (the room's, README §6.5).
pub(crate) fn tone_snr(audio: &Audio<'_>, plan: &Plan) -> Outcome {
    let (min_db, hz_tolerance) = (profile::TONE_SNR_MIN_DB, profile::TONE_HZ_TOLERANCE);
    // A sine's RMS is 3 dB under its peak.
    let quiet_db = testsig::BEEP_PEAK_DBFS - 3.0 - min_db;
    let mut outcome = Outcome {
        limit: json!({"min_snr_db": min_db, "hz": hz_tolerance, "between_beeps_db": quiet_db,
                      "source": "README §6.5 (proposed), signals.md §3.5"}),
        ..Outcome::default()
    };
    let has_mic = audio.tracks.iter().any(|t| t.title == "Mic");
    let mut worst: Option<f64> = None;
    let mut loudest: Option<f64> = None;
    let mut fitted = 0;
    for (i, track) in audio.tracks.iter().enumerate() {
        let soft = matches!(plan.profile, Profile::Engine | Profile::Original)
            && matches!(track.title.as_str(), "Mix" | "Mic")
            && has_mic;
        let carries = Kind::ALL
            .iter()
            .any(|&k| track.expected.tone(k) == Tone::Present);
        if let Some((at_s, db)) = audio.between_beeps(i).filter(|_| carries) {
            loudest = Some(loudest.map_or(db, |l: f64| l.max(db)));
            if db > quiet_db {
                outcome.violation(!soft, format!(
                    "{}: {db:.1} dBFS of sound between the beeps at {at_s:.3} s, over {quiet_db}",
                    track.title
                ));
            }
        }
        for kind in Kind::ALL {
            if track.expected.tone(kind) != Tone::Present {
                continue;
            }
            for beep in audio.beeps[i][&kind].iter().flatten() {
                if beep.level_db < audio::BEEP_MIN_DB {
                    continue;
                }
                let Some((start, len)) = audio::plateau(beep.at) else {
                    continue;
                };
                // Other tones whose beeps overlap this steady part fit jointly.
                let mut freqs = vec![kind.hz()];
                for other in Kind::ALL {
                    if other != kind
                        && audio.beeps[i][&other].iter().flatten().any(|b| {
                            b.level_db >= audio::BEEP_MIN_DB
                                && b.at < (start + len) as f64
                                && b.at + 100.0 * MS > start as f64
                        })
                    {
                        freqs.push(other.hz());
                    }
                }
                let Some(fit) = audio::fit(track.samples, &freqs, start, len) else {
                    continue;
                };
                fitted += 1;
                worst = Some(worst.map_or(fit.snr_db, |w: f64| w.min(fit.snr_db)));
                let at_s = beep.at / RATE;
                if fit.snr_db < min_db {
                    outcome.violation(!soft, format!(
                        "{}: the {} beep at {at_s:.3} s is {:.1} dB over its noise, under {min_db}",
                        track.title,
                        kind.name(),
                        fit.snr_db
                    ));
                }
                if (beep.hz - kind.hz()).abs() > hz_tolerance {
                    outcome.violation(!soft, format!(
                        "{}: the {} beep at {at_s:.3} s is at {:.2} Hz, not {} ± {hz_tolerance}",
                        track.title,
                        kind.name(),
                        beep.hz,
                        kind.hz()
                    ));
                }
            }
        }
    }
    if fitted == 0 {
        return Outcome::skip("no beep a track should carry was found (audio.routing)");
    }
    outcome.value = json!({"beeps": fitted, "min_snr_db": worst, "between_beeps_db": loudest});
    outcome.detail = format!("{fitted} beeps, worst {:.1} dB", worst.unwrap_or(0.0));
    outcome
}

/// `audio.routing`: each tone's narrowband level in each track against what the track should
/// carry. Present: every beep due in the clip, on both channels, within 3 dB of the level it was
/// played at ([`Audio::level_range`]). Absent: at ≤−70 dBFS wherever the tone plays elsewhere.
/// A save's Mix holds the room as well: there a beep may also read within 3 dB of what it does
/// with the Mic track's sound on it, and a tone may be as loud as the Mic track explains
/// ([`explained`]; README §2 item 16).
pub(crate) fn routing(audio: &Audio<'_>) -> Outcome {
    let absent_db = profile::ROUTING_ABSENT_DB;
    let tolerance = profile::ROUTING_LEVEL_TOLERANCE_DB;
    let mut outcome = Outcome {
        limit: json!({"beep_db": testsig::BEEP_PEAK_DBFS, "within_db": profile::ROUTING_LEVEL_TOLERANCE_DB,
                      "absent_db": absent_db, "source": "README §2 item 16 (proposed)"}),
        ..Outcome::default()
    };
    let longest = audio.tracks.iter().map(|t| t.samples.len()).max();
    let mut table = Vec::new();
    for (i, track) in audio.tracks.iter().enumerate() {
        for kind in Kind::ALL {
            let (title, name) = (&track.title, kind.name());
            let want = track.expected.tone(kind);
            let (low, high) = audio.level_range(i, kind);
            let off = |level: f64| (low - level).max(level - high);
            // Each beep due but off its level: where it is, its worst level, and the channel if
            // only one is off.
            let mut due = 0;
            let mut wrong: Vec<(f64, f64, &str)> = Vec::new();
            let scan = audio.scans[i].get(&kind).copied();
            let [mut loudest, mut leaked] = scan.unwrap_or([audio::db(0.0); 2]);
            let room_db = audio.room_db.get(&kind).filter(|_| audio.holds_room(i));
            for (j, (slot, levels)) in audio.slots[&kind]
                .iter()
                .zip(&audio.levels[i][&kind])
                .enumerate()
            {
                let Some(levels) = levels else {
                    continue;
                };
                let peak = levels.iter().copied().fold(audio::db(0.0), f64::max);
                loudest = loudest.max(peak);
                if room_db.is_none_or(|room| peak > room[j]) {
                    leaked = leaked.max(peak);
                }
                if !slot.due {
                    continue;
                }
                due += 1;
                // Off the level it was played at, and off the one the room gives it.
                let beside = audio.beside(i, kind, j).and_then(|b| b.levels);
                let mut channels = levels.iter().zip(beside.unwrap_or([f64::NAN; 3]));
                if channels.all(|(l, b)| off(*l) <= 0.0 || (l - b).abs() <= tolerance) {
                    continue;
                }
                let worst = levels
                    .iter()
                    .copied()
                    .max_by(|a, b| off(*a).total_cmp(&off(*b)));
                let Some(worst) = worst.filter(|&l| off(l) > 0.0) else {
                    continue;
                };
                let channel = match levels.map(|l| off(l) > 0.0) {
                    [_, true, false] => " on the left",
                    [_, false, true] => " on the right",
                    _ => "",
                };
                wrong.push((slot.at / RATE, worst, channel));
            }
            table.push(
                json!({"track": title, "tone": name, "want": want, "beeps": due,
                              "off_level": wrong.len(), "loudest_db": loudest}),
            );
            match want {
                Tone::Present => {
                    if let Some(&(at_s, level, channel)) = wrong.first() {
                        outcome.fails.push(format!(
                            "{title}: {} of {due} {name} beeps aren't at {low:.0} to {high:.0} dBFS, the first at {at_s:.3} s: {level:.1} dBFS{channel}",
                            wrong.len()
                        ));
                    }
                    // Any 2.2 s hold one beep whole, even around a silent second.
                    outcome.require(
                        !audio.slots[&kind].is_empty() || longest < Some((2.2 * RATE) as usize),
                        || format!("{title}: no {name} beep, which it should carry"),
                    );
                }
                Tone::Absent => outcome.require(leaked <= absent_db, || {
                    format!("{title} carries the {name} beep at up to {leaked:.1} dBFS, which it shouldn't")
                }),
                Tone::Any => {}
            }
        }
    }
    outcome.detail = format!("{} tracks match their routes", audio.tracks.len());
    outcome.value = Value::from(table);
    outcome
}

/// `audio.cue`: Kairo's cue by matched filter in every track: present at NCC ≥0.5 and
/// ≥−70 dBFS, possible from 0.2 (a warning), against where it should be (absent everywhere
/// unless an expect file says otherwise; README §6.3).
pub(crate) fn cue(audio: &Audio<'_>) -> Outcome {
    let (present_ncc, possible_ncc, min_db) = (
        profile::CUE_PRESENT_NCC,
        profile::CUE_POSSIBLE_NCC,
        profile::CUE_MIN_DB,
    );
    let mut outcome = Outcome {
        limit: json!({"present_ncc": present_ncc, "possible_ncc": possible_ncc, "min_db": min_db,
                      "source": "README §6.3 (proposed), signals.md §3.7"}),
        ..Outcome::default()
    };
    let mut table = Vec::new();
    for (track, found) in audio.tracks.iter().zip(&audio.cues) {
        let (ncc, level, at) = found.map_or((0.0, audio::db(0.0), 0.0), |c| {
            (c.ncc, c.level_db, c.at as f64 / RATE)
        });
        let present = ncc >= present_ncc && level >= min_db;
        let possible = !present && ncc >= possible_ncc;
        table.push(json!({"track": track.title, "ncc": ncc, "level_db": level, "at_s": at}));
        match track.expected.cue {
            Tone::Absent if present => outcome.fails.push(format!(
                "{}: the cue at {at:.3} s (NCC {ncc:.3}, {level:.1} dBFS), which it shouldn't carry",
                track.title
            )),
            Tone::Absent if possible => outcome.warns.push(format!(
                "{}: something like the cue at {at:.3} s (NCC {ncc:.3})",
                track.title
            )),
            Tone::Present if !present => outcome.fails.push(format!(
                "{}: no cue (best NCC {ncc:.3}), which it should carry",
                track.title
            )),
            _ => {}
        }
    }
    outcome.detail = format!("{} tracks checked for the cue", audio.tracks.len());
    outcome.value = Value::from(table);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_and_export_tracks_get_the_matrix() {
        let engine = Plan::new(Profile::Engine, false, None).unwrap();
        let mix = Expected::of(&engine, 0, "Mix", true);
        assert_eq!(
            (mix.game, mix.voice, mix.cue),
            (Tone::Present, Tone::Present, Tone::Absent)
        );
        assert_eq!(Expected::of(&engine, 0, "Mix", false).voice, Tone::Absent);
        let voice = Expected::of(&engine, 3, "Voice chat", true);
        assert_eq!((voice.game, voice.voice), (Tone::Absent, Tone::Present));
        let share = Plan::new(Profile::Share, false, None).unwrap();
        assert_eq!(Expected::of(&share, 0, "Mix", false).voice, Tone::Absent);
    }

    #[test]
    fn the_scan_skips_the_game_windows() {
        let mut x = vec![0.0_f32; 96_000];
        for (n, v) in x.iter_mut().enumerate().skip(24_000).take(4_800) {
            *v =
                kairo_core::testsig::tone_burst_at(2_000.0, 100, (n - 24_000) as f64 / RATE) as f32;
        }
        let scan = |skip: &[(f64, f64)], room| scan_level(&x, 2_000.0, skip, room);
        assert!(scan(&[], None).iter().all(|&l| l > -31.0));
        let skipped = scan(&[(23_000.0, 30_000.0)], None);
        assert!(skipped.iter().all(|&l| l < -200.0));
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
    }

    #[test]
    fn the_scan_knows_what_the_microphone_heard() {
        let tone = |db: f64, from: usize| {
            let gain = 10_f64.powf(db / 20.0);
            let sample = |n: usize| (TAU_2K * n as f64).sin() * gain;
            let mut x = vec![0.0_f32; 96_000];
            for (n, v) in x.iter_mut().enumerate().skip(from).take(24_000) {
                *v = sample(n) as f32;
            }
            x
        };
        const TAU_2K: f64 = std::f64::consts::TAU * 2_000.0 / RATE;
        let mix = tone(-50.0, 24_000);
        // What the microphone gives, and the loudest sound left that it doesn't explain.
        for (heard, from, left) in [
            (-50.0, 24_000, -240.0),
            (-52.0, 24_000, -240.0),
            (-54.0, 24_000, -50.0),
            // As loud, but at another time.
            (-50.0, 72_000, -50.0),
        ] {
            let [loudest, leaked] = scan_level(&mix, 2_000.0, &[], Some(&tone(heard, from)));
            assert!((loudest + 50.0).abs() < 0.1, "{heard}: {loudest}");
            assert!((leaked - left).abs() < 0.1, "{heard}: {leaked}");
        }
    }
}
