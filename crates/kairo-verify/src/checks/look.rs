// SPDX-License-Identifier: GPL-3.0-or-later
//! What the other content checks don't look at (docs/research/16-verify-testbed/README.md §6.3):
//! `content.picture`, the rest of the known picture around the bars, the patches, the flash and
//! the barcodes; and `content.look`, whether a clip of a real game, which nothing in it can
//! prove right, has stretches a person must see.

use serde_json::json;

use super::Outcome;
use crate::analyze::Reading;
use crate::analyze::audio::RATE;
use crate::analyze::bars::FrameBars;
use crate::decode::Planes;
use crate::profile;

/// `content.picture`: every picture's black background, up to all four edges, and its load
/// texture. An unreadable picture's texture isn't judged: nothing says which frame's it is.
pub(crate) fn picture(readings: &[Reading], bars: &[Option<FrameBars>]) -> Outcome {
    let (max_black, max_texture) = (
        profile::PICTURE_BLACK_MAX_CODES,
        profile::PICTURE_TEXTURE_MAX_CODES,
    );
    let mut outcome = Outcome::default();
    let (mut frames, mut black, mut texture) = (0, 0.0_f64, None::<f64>);
    for (i, (reading, b)) in readings.iter().zip(bars).enumerate() {
        let Some(b) = b else { continue };
        frames += 1;
        black = black.max(b.black.codes);
        outcome.require(b.black.codes <= max_black, || {
            let (x, y) = b.black.at;
            format!(
                "frame {i}: the background at {x},{y} is {:.0} codes off black",
                b.black.codes
            )
        });
        if let Some(codes) = b.texture.filter(|_| reading.code.is_some()) {
            texture = Some(texture.map_or(codes, |t| t.max(codes)));
            outcome.require(codes <= max_texture, || {
                format!("frame {i}: the texture band is {codes:.0} codes off its own")
            });
        }
    }
    if frames == 0 {
        return Outcome::skip("no picture's frame number is known (content.barcode)");
    }
    outcome.value = json!({"frames": frames, "black_max": black, "texture_max": texture});
    outcome.limit = json!({"black": max_black, "texture": max_texture,
                           "source": "README §2 item 14 (proposed)"});
    outcome.detail = format!("background within {black:.1} codes of black")
        + &texture.map_or(String::new(), |t| format!(", texture within {t:.1}"));
    outcome
}

/// The grid a picture is told from the next by: 30 × 30 pixels a tile at 1080p, so a cursor or a
/// clock's seconds move one by 12 codes and more.
const GRID: (usize, usize) = (64, 36);
/// The most a still picture's tile strays from the stretch's first, in codes: an encoder's own
/// was 3.5 (README §6.3).
const STILL_CODES: f64 = 4.0;
/// The brightest a black picture's tile is: black is 16.
const BLACK_CODES: f64 = 20.0;

/// A stretch under way and the longest one so far.
#[derive(Debug, Clone, Default)]
struct Stretch {
    from: usize,
    longest: std::ops::Range<usize>,
}

impl Stretch {
    /// The stretch under way now ends before `end`.
    fn upto(&mut self, end: usize) {
        if end.saturating_sub(self.from) > self.longest.len() {
            self.longest = self.from..end;
        }
    }
}

/// The longest stretches of black pictures, and of pictures that show the same but aren't black.
#[derive(Debug, Clone, Default)]
pub(crate) struct Watch {
    black: Stretch,
    still: Stretch,
    /// The tiles of the picture the ones since are compared with.
    first: Vec<f64>,
}

impl Watch {
    /// Takes in picture `i`.
    pub fn see(&mut self, i: usize, planes: &Planes<'_>) {
        let (w, h) = (planes.width(), planes.height());
        let edge = |tile: usize, of: usize, size: usize| (tile * size / of) as i64;
        let tiles: Vec<f64> = (0..GRID.0 * GRID.1)
            .filter_map(|t| {
                let (x, y) = (t % GRID.0, t / GRID.0);
                planes.luma_mean(
                    (edge(x, GRID.0, w), edge(y, GRID.1, h)),
                    (edge(x + 1, GRID.0, w), edge(y + 1, GRID.1, h)),
                )
            })
            .collect();
        let black = tiles.iter().all(|&v| v <= BLACK_CODES);
        let still = tiles.len() == self.first.len()
            && tiles
                .iter()
                .zip(&self.first)
                .all(|(a, b)| (a - b).abs() <= STILL_CODES);
        if !black {
            self.black.from = i + 1;
        }
        if black || !still {
            self.still.from = i + usize::from(black);
            self.first = tiles;
        }
        self.black.upto(i + 1);
        self.still.upto(i + 1);
    }
}

/// The longest digital silence of a track, given as (L+R)/2 and (L−R)/2, in samples.
fn silence(mid: &[f32], side: &[f32]) -> std::ops::Range<usize> {
    let quiet = |v: f32| f64::from(v.abs()) < 10_f64.powf(profile::LOOK_SILENCE_DB / 20.0);
    let mut stretch = Stretch::default();
    for (n, &m) in mid.iter().enumerate() {
        if !(quiet(m) && side.get(n).is_none_or(|&s| quiet(s))) {
            stretch.from = n + 1;
        }
        stretch.upto(n + 1);
    }
    stretch.longest
}

/// `content.look`: whether a clip without the pattern needs a person's look before it counts as
/// good: black pictures, the same picture, or digital silence on a track that should hold the
/// game's sound, for too long. `times` are the pictures' times and then the last one's end, in
/// seconds; `tracks` each such track's title, (L+R)/2 and (L−R)/2.
///
/// A loading screen is black and a menu stands still, so this never fails a clip; but nothing
/// here can call it good either, so it is an `error` (README §6.6).
pub(crate) fn look(watch: &Watch, times: &[f64], tracks: &[(&str, &[f32], &[f32])]) -> Outcome {
    let (Some(&start), Some(&end)) = (times.first(), times.last()) else {
        return Outcome::skip("no pictures");
    };
    // A clip under twice a limit is judged on half its length.
    let limit = |seconds: f64| seconds.min((end - start) / 2.0);
    let (black, same) = (
        limit(profile::LOOK_BLACK_SECONDS),
        limit(profile::LOOK_SAME_SECONDS),
    );
    let shown = |s: &Stretch| {
        let at = |i: usize| times.get(i).copied().unwrap_or(end);
        (at(s.longest.start), at(s.longest.end))
    };
    let mut stretches = vec![
        ("black pictures".to_owned(), black, shown(&watch.black)),
        ("the same picture".to_owned(), same, shown(&watch.still)),
    ];
    stretches.extend(tracks.iter().map(|(title, mid, side)| {
        let quiet = silence(mid, side);
        let heard = (quiet.start as f64 / RATE, quiet.end as f64 / RATE);
        (format!("{title}: digital silence"), same, heard)
    }));
    let mut outcome = Outcome::default();
    let mut longest = Vec::new();
    for (what, limit, (from, to)) in stretches {
        let seconds = to - from;
        outcome.require(seconds < limit, || {
            format!("{what} for {seconds:.1} s from {from:.1} s on")
        });
        longest.push(json!({"what": what, "from_s": from, "seconds": seconds}));
    }
    outcome.value = json!({"longest": longest});
    outcome.limit = json!({"black_s": black, "same_s": same, "silence_db": profile::LOOK_SILENCE_DB,
                           "source": "README §6.3 (proposed)"});
    outcome.detail = "no long black, still or silent stretch".to_owned();
    if !outcome.fails.is_empty() {
        outcome.cannot = Some(format!(
            "needs a person's look: {}",
            outcome.fails.join("; ")
        ));
    }
    outcome
}
