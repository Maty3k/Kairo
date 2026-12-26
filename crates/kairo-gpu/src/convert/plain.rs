// SPDX-License-Identifier: GPL-3.0-or-later
//! The converter's plain parts: where a picture goes in the output, how its rows go into memory,
//! and what is kept from one picture to the next. None needs Windows, so the tests run anywhere.

/// Direct3D 11's largest texture, in pixels a side.
pub(crate) const MAX_SIDE: u32 = 16_384;

/// Where a picture goes in the output, for the shader: the order and the types are those of
/// `Place` in nv12.hlsl.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Place {
    /// The picture's top left corner in the output.
    origin: [f32; 2],
    /// Its width and height there.
    extent: [f32; 2],
    /// How many captured pixels an output pixel is wide and high.
    scale: [f32; 2],
    /// The last captured column and row.
    last: [i32; 2],
}

/// Where a picture of the size `picture` goes in the output `out`: as large as fits, and in the
/// middle. Each side has 1 to [`MAX_SIDE`] pixels, and the output's are even.
///
/// - The picture starts at an even pixel and has an even size, because U and V come once for two by
///   two pixels.
/// - It takes the whole side if less than 4 pixels would stay free: bars that thin can't be the
///   same on both sides, and one of 2 pixels looks like a fault. It is stretched by 3 pixels at
///   most.
/// - A picture that is a pixel off its place isn't scaled, which would blur all of it. Its last row
///   or column is there twice or not at all.
pub(crate) fn fit(picture: (u32, u32), out: (u32, u32)) -> Place {
    let picture = [picture.0, picture.1].map(u64::from);
    let out = [out.0, out.1].map(u64::from);
    // The side that the picture fills: 0 for the width, 1 for the height.
    let full = usize::from(picture[0] * out[1] < picture[1] * out[0]);
    let extent = [0, 1].map(|side| {
        // `picture[side]` times `out[full] / picture[full]`, to the nearest even number.
        let double = 2 * picture[full];
        let even = (picture[side] * out[full] + picture[full]) / double * 2;
        if even + 4 > out[side] {
            out[side]
        } else {
            even.max(2)
        }
    });
    let as_it_is = (0..2).all(|side| extent[side].abs_diff(picture[side]) < 2);
    let scale = |side: usize| match as_it_is {
        true => 1.0,
        false => picture[side] as f32 / extent[side] as f32,
    };
    Place {
        origin: [0, 1].map(|side| ((out[side] - extent[side]) / 4 * 2) as f32),
        extent: extent.map(|pixels| pixels as f32),
        scale: [scale(0), scale(1)],
        last: picture.map(|pixels| pixels as i32 - 1),
    }
}

/// Whether `bytes` bytes hold `rows` rows of `width` bytes that start `stride` bytes apart.
pub(crate) fn has_room(bytes: usize, stride: usize, width: usize, rows: usize) -> bool {
    let before_the_last = rows.saturating_sub(1).checked_mul(stride);
    let needed = before_the_last.and_then(|before| before.checked_add(width));
    stride >= width && needed.is_some_and(|needed| needed <= bytes)
}

/// Copies rows of `width` bytes. They start `pitch` bytes apart in `from`, which ends with the
/// last one, and `stride` bytes apart in `to`. What is between two rows in `to` stays as it was.
pub(crate) fn copy_rows(from: &[u8], pitch: usize, to: &mut [u8], stride: usize, width: usize) {
    for (from, to) in from.chunks(pitch).zip(to.chunks_mut(stride)) {
        if let (Some(from), Some(to)) = (from.get(..width), to.get_mut(..width)) {
            to.copy_from_slice(from);
        }
    }
}

/// What was made for the textures and sizes in use, so that it isn't made again for every picture.
pub(crate) struct Kept<K, V> {
    things: Vec<Thing<K, V>>,
    keep: u64,
    picture: u64,
}

struct Thing<K, V> {
    of: K,
    used: u64,
    made: V,
}

impl<K: PartialEq, V> Kept<K, V> {
    /// A thing goes when more than `keep` pictures in a row didn't use it.
    pub(crate) fn new(keep: u64) -> Kept<K, V> {
        Kept {
            things: Vec::new(),
            keep,
            picture: 0,
        }
    }

    /// What belongs to `of`. If it isn't there, `make` makes it. Called once for each picture.
    pub(crate) fn get(
        &mut self,
        of: K,
        make: impl FnOnce() -> Result<V, String>,
    ) -> Result<&V, String> {
        self.picture += 1;
        let (now, keep) = (self.picture, self.keep);
        self.things.retain(|thing| now - thing.used <= keep);
        let at = match self.things.iter().position(|thing| thing.of == of) {
            Some(at) => at,
            None => {
                let made = make()?;
                self.things.push(Thing {
                    of,
                    used: now,
                    made,
                });
                self.things.len() - 1
            }
        };
        self.things[at].used = now;
        Ok(&self.things[at].made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture's place as x, y, width and height, and whether it is scaled.
    fn place(picture: (u32, u32), out: (u32, u32)) -> ([f32; 4], bool) {
        let Place {
            origin: [x, y],
            extent: [width, height],
            scale,
            last,
        } = fit(picture, out);
        assert_eq!(last, [picture.0 as i32 - 1, picture.1 as i32 - 1]);
        ([x, y, width, height], scale != [1.0, 1.0])
    }

    const FULL_HD: (u32, u32) = (1920, 1080);

    #[test]
    fn a_picture_with_the_outputs_proportions_fills_it() {
        let whole = [0.0, 0.0, 1920.0, 1080.0];
        assert_eq!(place((1920, 1080), FULL_HD), (whole, false));
        assert_eq!(place((2560, 1440), FULL_HD), (whole, true));
        assert_eq!(place((3840, 2160), FULL_HD), (whole, true));
        assert_eq!(place((1280, 720), FULL_HD), (whole, true));
        assert_eq!(fit((2560, 1440), FULL_HD).scale, [4.0 / 3.0; 2]);
    }

    #[test]
    fn other_proportions_get_bars_that_are_even_and_the_same_on_both_sides() {
        // Wide: 803.7 rows, so 804, and 138 above and below.
        let wide = [0.0, 138.0, 1920.0, 804.0];
        assert_eq!(place((3440, 1440), FULL_HD), (wide, true));
        let wider = [0.0, 270.0, 1920.0, 540.0];
        assert_eq!(place((5120, 1440), FULL_HD), (wider, true));
        // Tall: 607.5 columns, so 608, and 656 left and right.
        let tall = [656.0, 0.0, 608.0, 1080.0];
        assert_eq!(place((1080, 1920), FULL_HD), (tall, true));
        // 4:3, smaller than the output.
        let old = [240.0, 0.0, 1440.0, 1080.0];
        assert_eq!(place((1024, 768), FULL_HD), (old, true));
    }

    #[test]
    fn a_picture_that_is_a_pixel_off_its_place_is_not_scaled() {
        let whole = [0.0, 0.0, 1920.0, 1080.0];
        for almost in [(1919, 1080), (1920, 1079), (1921, 1081), (1919, 1079)] {
            assert_eq!(place(almost, FULL_HD), (whole, false), "{almost:?}");
        }
        assert_eq!(place((1918, 1078), FULL_HD), (whole, true));
        let odd_window = [0.0, 0.0, 1002.0, 702.0];
        assert_eq!(place((1001, 701), (1002, 702)), (odd_window, false));
    }

    #[test]
    fn a_bar_too_thin_for_both_sides_is_no_bar() {
        // 1918.7 columns: 2 would stay free.
        let whole = [0.0, 0.0, 1920.0, 1080.0];
        assert_eq!(place((2560, 1441), FULL_HD), (whole, true));
        assert_eq!(place((1366, 768), FULL_HD), (whole, true));
        // 1915.9 columns, so 1916: 2 on each side.
        let thin = [2.0, 0.0, 1916.0, 1080.0];
        assert_eq!(place((2560, 1443), FULL_HD), (thin, true));
    }

    #[test]
    fn every_size_stays_inside_on_even_pixels_and_keeps_its_proportions() {
        let sides = [1, 2, 3, 17, 640, 801, 1080, 1367, 2559, 5120, MAX_SIDE];
        let outs = [(2, 2), (640, 360), (1080, 1920), (1920, 1080), (3440, 1440)];
        for out in outs {
            for width in sides {
                for height in sides {
                    let ([x, y, w, h], _) = place((width, height), out);
                    let case = format!("{width}x{height} in {out:?}: {x} {y} {w} {h}");
                    assert!([x, y, w, h].iter().all(|n| n % 2.0 == 0.0), "{case}");
                    let (free_x, free_y) = (out.0 as f32 - w, out.1 as f32 - h);
                    assert!(w >= 2.0 && h >= 2.0, "{case}");
                    assert!(free_x == 0.0 || free_y == 0.0, "{case}");
                    // In the middle, to 2 pixels.
                    assert!((0.0..=2.0).contains(&(free_x - 2.0 * x)), "{case}");
                    assert!((0.0..=2.0).contains(&(free_y - 2.0 * y)), "{case}");
                    // The side that doesn't fill the output is off by 3 pixels at most.
                    let (wide, high) = (width as f32, height as f32);
                    let off = (h - w * high / wide).abs().min((w - h * wide / high).abs());
                    assert!(off <= 3.01, "{case}");
                }
            }
        }
    }

    #[test]
    fn room_for_the_rows_and_no_byte_less() {
        // Three rows of 4 bytes, 6 apart: the last one needs no padding.
        assert!(has_room(16, 6, 4, 3));
        assert!(!has_room(15, 6, 4, 3));
        assert!(!has_room(100, 3, 4, 3));
        assert!(!has_room(usize::MAX, usize::MAX, 4, 3));
    }

    #[test]
    fn the_padding_between_rows_stays_as_it_was() {
        let from = [1, 2, 0, 0, 3, 4, 0, 0, 5, 6];
        let mut to = [9; 11];
        copy_rows(&from, 4, &mut to, 3, 2);
        assert_eq!(to, [1, 2, 9, 3, 4, 9, 5, 6, 9, 9, 9]);
    }

    #[test]
    fn a_thing_is_made_once_and_goes_when_it_is_no_longer_used() {
        let mut kept = Kept::new(3);
        let mut count = 0;
        let mut get = |of| {
            let made = kept.get(of, || {
                count += 1;
                Ok(count)
            });
            let made = *made.unwrap();
            (made, kept.things.len())
        };
        assert_eq!(get('a'), (1, 1));
        assert_eq!(get('b'), (2, 2));
        // Three pictures without a, and it is still there. With the fourth it goes.
        assert_eq!([get('b'), get('b')], [(2, 2); 2]);
        assert_eq!(get('b'), (2, 1));
        assert_eq!(get('a'), (3, 2));
        assert!(kept.get('c', || Err("no".to_owned())).is_err());
        assert_eq!(kept.things.len(), 2);
    }
}
