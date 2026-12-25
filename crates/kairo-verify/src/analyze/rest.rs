// SPDX-License-Identifier: GPL-3.0-or-later
//! The rest of the known picture (docs/research/16-verify-testbed/README.md §6.3
//! `content.picture`): the black around the pattern's elements, up to all four edges, and the
//! load texture. The bars, the patches, the flash and the barcodes have checks of their own; a
//! strip of wrong rows at an edge, or a band of the wrong colour, only shows here.

use kairo_core::testsig::{
    self, BARS_U, CELL_U, CODE_A_TOP_U, CODE_B_TOP_U, CODE_COLS, CODE_ROWS, FLASH_SIZE_U,
    FLASH_TOP_U, LOAD_BLOCK_U, LOAD_U, Load, Matrix, PATCH_SIZE_U, PATCHES_TOP_U, RAMP_U, Range,
    Size, UNITS_PER_HEIGHT,
};

use crate::decode::Planes;

/// The lowest picture whose texture is judged: in a lower one the two luma rows of a chroma row
/// don't fit inside a block.
const TEXTURE_MIN_HEIGHT: usize = 720;

/// The most luma pixels a tile of black is wide and high: small enough that two wrong rows or
/// columns along an edge fill a quarter of some.
const TILE: usize = 8;

/// A rectangle of black background, in luma pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tile {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Where the black and the texture are in a picture of one size.
#[derive(Debug, Clone, PartialEq)]
pub struct Rest {
    /// The black, in tiles.
    black: Vec<Tile>,
    /// The chroma row at each block row's middle.
    texture: Vec<usize>,
    /// Each chroma column's place, in layout units.
    x_u: Vec<f64>,
}

/// What the rest of a picture shows, before its frame number is known.
#[derive(Debug, Clone, PartialEq)]
pub struct RestSums {
    /// The black tile furthest from black.
    pub black: Black,
    /// Each block row's Y, Cb and Cr at its middle, by chroma column.
    texture: Vec<Vec<[u8; 3]>>,
}

/// How far from black a tile is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Black {
    /// Its worst plane's mean error, in codes.
    pub codes: f64,
    /// Its left edge and its top, in pixels.
    pub at: (usize, usize),
}

/// The mean of `columns` over `rows`.
fn mean<'a>(rows: impl Iterator<Item = &'a [u8]>, columns: std::ops::Range<usize>) -> f64 {
    let (mut sum, mut count) = (0_u32, 0_u32);
    for row in rows {
        let part = row.get(columns.clone()).unwrap_or(&[]);
        sum += part.iter().map(|&v| u32::from(v)).sum::<u32>();
        count += part.len() as u32;
    }
    f64::from(sum) / f64::from(count.max(1))
}

impl Rest {
    /// The black and the texture of a `width` × `height` picture.
    pub fn new(width: usize, height: usize) -> Option<Self> {
        let size = Size::new(u32::try_from(width).ok()?, u32::try_from(height).ok()?).ok()?;
        let px = |u: i64| testsig::px_y(u, size.height());
        let even = |v: i64| usize::try_from(v).ok().map(|v| v.next_multiple_of(2));
        // Clear of the elements by 4 units, at least 2 pixels, for an encoder's ringing.
        let margin = px(4).max(2);
        let code_h = CODE_ROWS as i64 * CELL_U;
        let code_half = CODE_COLS as i64 * CELL_U / 2;
        // Each black band's top and bottom, and how far either side of the centre something is
        // drawn in it.
        let bands = [
            (0, CODE_A_TOP_U, 0),
            (CODE_A_TOP_U, CODE_A_TOP_U + code_h, code_half),
            (CODE_A_TOP_U + code_h, BARS_U.0, 0),
            (RAMP_U.1, FLASH_TOP_U, 0),
            (FLASH_TOP_U, FLASH_TOP_U + FLASH_SIZE_U, FLASH_SIZE_U / 2),
            (FLASH_TOP_U + FLASH_SIZE_U, PATCHES_TOP_U, 0),
            (PATCHES_TOP_U + PATCH_SIZE_U, LOAD_U.0, 0),
            (LOAD_U.1, CODE_B_TOP_U, 0),
            (CODE_B_TOP_U, CODE_B_TOP_U + code_h, code_half),
            (CODE_B_TOP_U + code_h, UNITS_PER_HEIGHT, 0),
        ];
        let mut black = Vec::new();
        for (top, bottom, half) in bands {
            let y0 = if top == 0 { 0 } else { even(px(top) + margin)? };
            let y1 = if bottom == UNITS_PER_HEIGHT {
                height
            } else {
                usize::try_from(px(bottom) - margin).ok()?
            };
            // Up to the element and on from it; a band with none is all on the left.
            let (left, right) = if half == 0 {
                (width, width)
            } else {
                let left = (testsig::px_centred(-half, size) - margin).max(0);
                let right = even(testsig::px_centred(half, size) + margin)?;
                (usize::try_from(left).ok()?, right.min(width))
            };
            for y in (y0..y1).step_by(TILE) {
                for across in [0..left, right..width] {
                    black.extend(across.clone().step_by(TILE).map(|x| Tile {
                        x,
                        y,
                        w: TILE.min(across.end - x),
                        h: TILE.min(y1 - y),
                    }));
                }
            }
        }
        // A tile one pixel wide or high has no chroma of its own.
        black.retain(|t| t.w > 1 && t.h > 1);
        let rows = (LOAD_U.1 - LOAD_U.0) / LOAD_BLOCK_U;
        let middle = |row: i64| px(LOAD_U.0 + row * LOAD_BLOCK_U + LOAD_BLOCK_U / 2) as usize / 2;
        let judged = height >= TEXTURE_MIN_HEIGHT;
        Some(Self {
            black,
            texture: (0..rows).filter(|_| judged).map(middle).collect(),
            x_u: (0..width.div_ceil(2))
                .map(|i| testsig::unit_of_pixel(2 * i as i64, size.height()))
                .collect(),
        })
    }

    /// What `planes` shows there.
    pub fn sums(&self, planes: &Planes<'_>) -> RestSums {
        let mut black = Black::default();
        for t in &self.black {
            let (rows, cols) = (t.y..t.y + t.h, t.x..t.x + t.w);
            let chroma = (t.x / 2)..(t.x + t.w) / 2;
            let half = (t.y / 2)..(t.y + t.h) / 2;
            let codes = [
                mean(rows.map(|y| planes.y_row(y)), cols) - 16.0,
                mean(half.clone().map(|y| planes.cb_row(y)), chroma.clone()) - 128.0,
                mean(half.map(|y| planes.cr_row(y)), chroma) - 128.0,
            ]
            .map(f64::abs)
            .into_iter()
            .fold(0.0, f64::max);
            if codes > black.codes {
                black = Black {
                    codes,
                    at: (t.x, t.y),
                };
            }
        }
        let texture = self
            .texture
            .iter()
            .map(|&row| {
                let (top, bottom) = (planes.y_row(2 * row), planes.y_row(2 * row + 1));
                let (cb, cr) = (planes.cb_row(row), planes.cr_row(row));
                (0..self.x_u.len())
                    .map(|i| [top[2 * i].midpoint(bottom[2 * i]), cb[i], cr[i]])
                    .collect()
            })
            .collect();
        RestSums { black, texture }
    }

    /// How far the texture is from testbed frame `frame`'s under `load`, in codes: the worst
    /// plane's mean error over the middles of a row's blocks, in the worst row; `None` in a
    /// picture too small to judge.
    pub fn texture(&self, sums: &RestSums, frame: u64, load: Load) -> Option<f64> {
        let quarter = LOAD_BLOCK_U as f64 / 4.0;
        let row_error = |(r, row): (usize, &Vec<[u8; 3]>)| {
            let y_u = (r as f64 + 0.5) * LOAD_BLOCK_U as f64;
            let (mut total, mut count) = ([0.0; 3], 0_u32);
            for (&x_u, seen) in self.x_u.iter().zip(row) {
                let code = |x_u: f64| testsig::load_codes(x_u, y_u, frame, load);
                let drawn = code(x_u - quarter);
                // Near a block's side, the neighbour's colour mixes in.
                if drawn != code(x_u + quarter) {
                    continue;
                }
                let want = testsig::ycbcr(drawn.map(f64::from), Matrix::Bt709, Range::Limited);
                for ((t, want), &seen) in total.iter_mut().zip(want).zip(seen) {
                    *t += (f64::from(seen) - want).abs();
                }
                count += 1;
            }
            total.into_iter().fold(0.0, f64::max) / f64::from(count.max(1))
        };
        let rows = sums.texture.iter().enumerate().map(row_error);
        rows.max_by(f64::total_cmp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Picture;
    use crate::decode::synthetic::{Damage, Synthetic};
    use kairo_core::testsig::{Options, Patches, Pattern};

    fn picture((w, h): (u32, u32), frame: u64, load: Load, damage: Damage) -> Picture {
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: 180,
            run_tag: 0,
            load,
            patches: Patches::Sdr,
        };
        let size = Size::new(w, h).unwrap();
        Synthetic::new(size, options, vec![frame], damage)
            .frame(0)
            .unwrap()
    }

    fn sums(p: &Picture) -> (Rest, RestSums) {
        let rest = Rest::new(p.width, p.height).unwrap();
        let sums = rest.sums(&p.planes().unwrap());
        (rest, sums)
    }

    #[test]
    fn a_strip_along_any_edge_is_off_black() {
        for size in [
            (320, 180),
            (480, 270),
            (1_280, 720),
            (1_920, 1_080),
            (2_560, 1_440),
        ] {
            let good = picture(size, 1_234, Load::Scroll, Damage::default());
            assert_eq!(sums(&good).1.black.codes, 0.0, "{size:?}");
            let (w, h) = (good.width, good.height);
            // Two rows or columns of the green an unwritten 4:2:0 buffer decodes to.
            for (name, xs, ys) in [
                ("top", 0..w, 0..2),
                ("bottom", 0..w, h - 2..h),
                ("left", 0..2, 0..h),
                ("right", w - 2..w, 0..h),
            ] {
                let mut p = good.clone();
                for y in ys.clone() {
                    p.y[y * w..][xs.clone()].fill(0);
                }
                for y in ys.start / 2..ys.end / 2 {
                    let half = xs.start / 2..xs.end / 2;
                    p.cb[y * w / 2..][half.clone()].fill(0);
                    p.cr[y * w / 2..][half].fill(0);
                }
                let black = sums(&p).1.black;
                assert!(black.codes >= 32.0, "{size:?} {name}: {black:?}");
            }
        }
    }

    #[test]
    fn the_texture_is_its_own_frames() {
        let (n, scroll) = (1_234, Load::Scroll);
        let worst = |p: &Picture, frame, load| {
            let (rest, sums) = sums(p);
            rest.texture(&sums, frame, load)
        };
        for size in [(1_280, 720), (1_920, 1_080), (2_560, 1_440)] {
            for load in [scroll, Load::Churn] {
                let p = picture(size, n, load, Damage::default());
                let own = worst(&p, n, load).unwrap();
                assert!(own < 0.5, "{size:?} {load:?}: {own}");
                let next = worst(&p, n + 3, load).unwrap();
                assert!(next > 50.0, "{size:?} {load:?}: {next}");
            }
        }
        // The band without its colours, all grey, and one block row of it black.
        let mut grey = picture((1_920, 1_080), n, scroll, Damage::default());
        let mut row = grey.clone();
        grey.cb.fill(128);
        grey.cr.fill(128);
        assert!(worst(&grey, n, scroll).unwrap() > 35.0);
        grey.y.fill(126);
        assert!(worst(&grey, n, scroll).unwrap() > 40.0);
        row.y[840 * 1_920..848 * 1_920].fill(16);
        assert!(worst(&row, n, scroll).unwrap() > 60.0);
        // A 1440p testbed scaled to 1080p blurs the blocks' sides, not their middles.
        let damage = Damage {
            scale_from: Some(Size::new(2_560, 1_440).unwrap()),
            ..Damage::default()
        };
        let scaled = picture((1_920, 1_080), n, scroll, damage);
        assert!(worst(&scaled, n, scroll).unwrap() < 8.0);
        assert!(sums(&scaled).1.black.codes < 1.0);
        let small = picture((960, 540), n, scroll, Damage::default());
        assert_eq!(worst(&small, n, scroll), None);
    }
}
