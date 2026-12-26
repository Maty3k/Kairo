// SPDX-License-Identifier: GPL-3.0-or-later
//! Conversions with Windows' software renderer, which every Windows machine has, so these tests
//! always run. They open no window. What they expect comes from `kairo_core::testsig`, which
//! shares nothing with the shaders.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;

use kairo_core::testsig::{
    BARS_U, CELL_U, CODE_COLS, CODE_ROWS, CodeCopy, Curve, Load, Matrix, Options, Patches, Pattern,
    RAMP_U, Range, Scene, Size, bt2390_eetf, hdr_patch_nits, px_centred, px_y, read_barcode,
    sdr_luma, srgb_decode, srgb_encode, subsample_chroma, ycbcr,
};

use super::*;
use crate::selftest::{nv12_works, read_nv12};

/// Numbers by chance: the generator in Knuth's MMIX.
fn by_chance(seed: u64) -> impl Iterator<Item = u64> {
    let next = |state: &u64| {
        let state = state.wrapping_mul(6_364_136_223_846_793_005);
        Some(state.wrapping_add(1_442_695_040_888_963_407))
    };
    std::iter::successors(Some(seed), next).skip(1)
}

/// A picture in sRGB's codes: red, green and blue, row by row. As it is captured, or exact.
struct Picture<T = u8> {
    size: (u32, u32),
    rgb: Vec<[T; 3]>,
}

impl Picture {
    fn flat(size: (u32, u32), rgb: [u8; 3]) -> Picture {
        let pixels = size.0 as usize * size.1 as usize;
        Picture {
            size,
            rgb: vec![rgb; pixels],
        }
    }

    /// Every pixel by chance, which is the hardest picture to scale.
    fn noise(size: (u32, u32), seed: u64) -> Picture {
        let mut picture = Picture::flat(size, [0; 3]);
        for (pixel, number) in picture.rgb.iter_mut().zip(by_chance(seed)) {
            let [r, g, b, ..] = number.to_be_bytes();
            *pixel = [r, g, b];
        }
        picture
    }

    /// A frame of the harness's test pattern.
    fn pattern(size: (u32, u32), frame: u64) -> Picture {
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: 60,
            run_tag: 42,
            load: Load::None,
            patches: Patches::Sdr,
        };
        let scene = Scene::new(Size::new(size.0, size.1).unwrap(), frame, &options).unwrap();
        Picture {
            size,
            rgb: scene.raster_srgb().unwrap(),
        }
    }

    fn shape(&self) -> Shape {
        Shape {
            width: self.size.0,
            height: self.size.1,
            hdr: false,
        }
    }

    /// The picture on the card, as the capture has it.
    fn on(&self, gpu: &Gpu) -> ID3D11Texture2D {
        let bgra = |&[r, g, b]: &[u8; 3]| [b, g, r, 255];
        let rows: Vec<u8> = self.rgb.iter().flat_map(bgra).collect();
        let converting = For::Converting(&rows);
        texture(gpu, DXGI_FORMAT_B8G8R8A8_UNORM, self.size, 1, converting).unwrap()
    }
}

impl<T: Copy + Into<f64>> Picture<T> {
    /// The mean of a square, `half` parts to each side of `middle`, where every pixel is `cut`
    /// parts wide. Past an edge, the pixels at the edge repeat.
    fn mean(&self, middle: [i64; 2], half: i64, cut: i64) -> [f64; 3] {
        let (width, height) = (i64::from(self.size.0), i64::from(self.size.1));
        let mut sum = [0.0; 3];
        for y in middle[1] - half..middle[1] + half {
            let row = y.div_euclid(cut).clamp(0, height - 1) * width;
            for x in middle[0] - half..middle[0] + half {
                let pixel = self.rgb[(row + x.div_euclid(cut).clamp(0, width - 1)) as usize];
                for (sum, code) in sum.iter_mut().zip(pixel) {
                    *sum += code.into();
                }
            }
        }
        sum.map(|sum: f64| sum / (4 * half * half) as f64)
    }

    /// What it has to become when `a` captured pixels go on `b` pixels of the output and nothing
    /// is free: nv12.hlsl's rule, worked out in whole numbers. Every captured pixel is cut into
    /// 2b by 2b parts, so that an output pixel is 2a parts wide and every square begins and ends
    /// between two parts.
    fn wanted(&self, (a, b): (i64, i64)) -> Wanted {
        let width = i64::from(self.size.0) * b / a;
        let height = i64::from(self.size.1) * b / a;
        let code = |middle, half| ycbcr(self.mean(middle, half, 2 * b), BT709, Range::Limited);
        let all = |width: i64, height: i64| {
            (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
        };
        Wanted {
            width: width as usize,
            y: all(width, height)
                .map(|(x, y)| code([(2 * x + 1) * a, (2 * y + 1) * a], a.max(b))[0])
                .collect(),
            uv: all(width / 2, height / 2)
                .flat_map(|(x, y)| {
                    let [_, u, v] = code([(4 * x + 1) * a, (4 * y + 2) * a], (2 * a).max(b));
                    [u, v]
                })
                .collect(),
        }
    }
}

/// A picture as it is captured from a monitor in HDR: scRGB's red, green and blue as 16-bit
/// floating point.
struct Light {
    size: (u32, u32),
    rgb: Vec<[u16; 3]>,
}

const INFINITY: u16 = 0x7C00;
const NOT_A_NUMBER: u16 = 0x7E00;
const BELOW_0: u16 = 0x8000;

/// The nearest 16-bit floating point to `nits` in scRGB, where 1 is 80 (Microsoft, "Floating-point
/// rules" and "Use DirectX with Advanced Color").
fn light(nits: f64) -> u16 {
    let size = nits.abs() / 80.0;
    let exponent = (size.log2().floor() as i32).clamp(-14, 15);
    let steps = (size / 2.0_f64.powi(exponent - 10)).round() as u16;
    let sign = if nits < 0.0 { BELOW_0 } else { 0 };
    sign | ((exponent + 14) as u16 * 1024 + steps)
}

/// The nits that a 16-bit floating point stands for.
fn nits(light: u16) -> f64 {
    let (exponent, steps) = (i32::from(light >> 10 & 31), f64::from(light & 1023));
    let size = match exponent {
        0 => steps * 2.0_f64.powi(-24),
        31 if steps == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1024.0 + steps) * 2.0_f64.powi(exponent - 25),
    };
    80.0 * if light & BELOW_0 == 0 { size } else { -size }
}

impl Light {
    fn flat(size: (u32, u32), rgb: [f64; 3]) -> Light {
        let pixels = size.0 as usize * size.1 as usize;
        Light {
            size,
            rgb: vec![rgb.map(light); pixels],
        }
    }

    /// Every colour by chance: from 0.1 to 12,000 nits, one in eight below 0, and one in 64
    /// infinite or not a number.
    fn noise(size: (u32, u32), seed: u64) -> Light {
        let (least, most) = (light(0.1), light(12_000.0));
        let mut noise = Light::flat(size, [0.0; 3]);
        let colours = noise.rgb.as_flattened_mut();
        for (colour, number) in colours.iter_mut().zip(by_chance(seed)) {
            let [what, high, low, ..] = number.to_be_bytes();
            let number = u16::from_be_bytes([high, low]);
            let size = least + number % (most - least);
            *colour = match what % 64 {
                0 => [INFINITY, BELOW_0 | INFINITY, NOT_A_NUMBER][usize::from(number % 3)],
                1..=8 => BELOW_0 | size,
                _ => size,
            };
        }
        noise
    }

    /// The same as `picture` where white has `white` nits: how Windows shows an SDR program.
    fn showing(picture: &Picture, white: f64) -> Light {
        let shown = |code: u8| light(white * srgb_decode(f64::from(code) / 255.0));
        Light {
            size: picture.size,
            rgb: picture.rgb.iter().map(|rgb| rgb.map(shown)).collect(),
        }
    }

    fn shape(&self) -> Shape {
        Shape {
            width: self.size.0,
            height: self.size.1,
            hdr: true,
        }
    }

    /// The picture on the card, as the capture has it.
    fn on(&self, gpu: &Gpu) -> ID3D11Texture2D {
        let rgba = |&[r, g, b]: &[u16; 3]| [r, g, b, light(80.0)].map(u16::to_le_bytes);
        let rows: Vec<u8> = self.rgb.iter().flat_map(rgba).flatten().collect();
        let (format, rows) = (DXGI_FORMAT_R16G16B16A16_FLOAT, For::Converting(&rows));
        texture(gpu, format, self.size, 1, rows).unwrap()
    }

    /// What it has to be in SDR, for a monitor with these levels, before the codes are rounded:
    /// BT.2408's maxRGB with the reference's curve, or with a cut at white where the monitor has
    /// nothing above it. What isn't a number is 0.
    fn in_sdr(&self, white: f64, peak: f64) -> Picture<f64> {
        let sdr = |rgb: &[u16; 3]| {
            let rgb = rgb.map(|colour| match nits(colour) {
                nits if nits.is_nan() => 0.0,
                nits => nits.clamp(0.0, 10_000.0),
            });
            let brightest = rgb.iter().copied().fold(1e-9, f64::max);
            let shown = match peak > white {
                true => bt2390_eetf(brightest, peak, white),
                false => brightest.min(white),
            };
            rgb.map(|nits| 255.0 * srgb_encode(nits * shown / brightest / white))
        };
        Picture {
            size: self.size,
            rgb: self.rgb.iter().map(sdr).collect(),
        }
    }
}

const BT709: Matrix = Matrix::Bt709;

/// The codes a picture has to have, before they are rounded. A row of U and V has as many as one
/// of Y.
struct Wanted {
    width: usize,
    y: Vec<f64>,
    uv: Vec<f64>,
}

/// A converted picture, without padding.
#[derive(Debug, PartialEq)]
struct Yuv {
    width: usize,
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Yuv {
    fn empty((width, height): (u32, u32)) -> Yuv {
        let (width, height) = (width as usize, height as usize);
        Yuv {
            width,
            y: vec![0; width * height],
            uv: vec![0; width * height / 2],
        }
    }

    /// This picture on a black one, `left` and `top` pixels from its corner, both even.
    fn framed(&self, out: (u32, u32), left: usize, top: usize) -> Yuv {
        let mut all = Yuv::empty(out);
        all.y.fill(16);
        all.uv.fill(128);
        for (from, to, top) in [(&self.y, &mut all.y, top), (&self.uv, &mut all.uv, top / 2)] {
            let rows = to.chunks_mut(all.width).skip(top);
            for (to, from) in rows.zip(from.chunks(self.width)) {
                to[left..left + self.width].copy_from_slice(from);
            }
        }
        all
    }

    /// The largest distance to `wanted`, and where it is.
    fn off(&self, wanted: &Wanted) -> (f64, String) {
        assert_eq!((self.width, self.y.len()), (wanted.width, wanted.y.len()));
        assert_eq!(self.uv.len(), wanted.uv.len());
        let mut worst = (0.0, "nowhere".to_owned());
        for (name, got, wanted) in [("Y", &self.y, &wanted.y), ("UV", &self.uv, &wanted.uv)] {
            for (at, (&got, &wanted)) in got.iter().zip(wanted).enumerate() {
                let off = (f64::from(got) - wanted).abs();
                if off > worst.0 {
                    let (x, y) = (at % self.width, at / self.width);
                    worst = (off, format!("{name} {x}, {y}: {got}, not {wanted:.2}"));
                }
            }
        }
        worst
    }
}

/// A code that is rounded right is at most this far from the exact value. What is over a half is
/// room for the card's 32-bit numbers.
const ROUNDED: f64 = 0.51;

/// The same for an HDR picture. It is rounded twice, and the first time to 10 bits: half a step of
/// those is 0.11 codes of Y, and up to 0.12 of U and V.
const ROUNDED_TWICE: f64 = ROUNDED + 0.12;

/// A software device and its lock.
struct Bench {
    gpu: Gpu,
    lock: Arc<GpuLock>,
}

impl Bench {
    fn new() -> Bench {
        Bench {
            gpu: Gpu::software().unwrap(),
            lock: GpuLock::new(),
        }
    }

    fn converter(&self, out: (u32, u32)) -> Converter {
        Converter::new(&self.gpu, &self.lock, out).unwrap()
    }

    /// `picture` in memory, with a converter of its own.
    fn convert(&self, picture: &Picture, out: (u32, u32)) -> Yuv {
        let texture = picture.on(&self.gpu);
        into_memory(&mut self.converter(out), &texture, picture.shape()).unwrap()
    }

    /// The same for one in HDR, from a monitor with these levels.
    fn convert_hdr(&self, picture: &Light, out: (u32, u32), (white, peak): (f64, f64)) -> Yuv {
        let mut converter = self.converter(out);
        converter.set_hdr_levels(white, peak);
        into_memory(&mut converter, &picture.on(&self.gpu), picture.shape()).unwrap()
    }

    /// What is in a slice of an NV12 texture with `out` pixels.
    fn drawn(&self, texture: &ID3D11Texture2D, slice: u32, out: (u32, u32)) -> Yuv {
        let mut yuv = Yuv::empty(out);
        let (width, height) = (yuv.width, out.1 as usize);
        let take = |bytes: &[u8], pitch: usize| {
            let (y, uv) = bytes.split_at(pitch * height);
            copy_rows(y, pitch, &mut yuv.y, width, width);
            copy_rows(uv, pitch, &mut yuv.uv, width, width);
        };
        read_nv12(&self.gpu, texture, slice, take).unwrap();
        yuv
    }
}

fn into_memory(
    converter: &mut Converter,
    picture: &ID3D11Texture2D,
    shape: Shape,
) -> Result<Yuv, String> {
    let mut yuv = Yuv::empty(converter.draws.out);
    let to = Nv12::Memory {
        y: &mut yuv.y,
        y_stride: yuv.width,
        uv: &mut yuv.uv,
        uv_stride: yuv.width,
    };
    converter.convert(picture, shape, to)?;
    Ok(yuv)
}

#[test]
fn every_shader_compiles_without_a_warning() {
    for (file, shader) in [(NV12, COVER), (NV12, LUMA), (NV12, CHROMA), (HDR, SDR)] {
        assert_eq!(compile(file, shader).unwrap().1, "");
    }
}

#[test]
fn a_shader_that_does_not_compile_is_an_error_that_names_the_line() {
    let wrong = "float4 cover()\n{ return 1 }";
    let why = compile((NV12.0, wrong), COVER).unwrap_err();
    assert!(why.contains("nv12.hlsl(2,"), "{why}");
    assert!(!why.contains('\\'), "a path: {why}");
    assert!(compile(NV12, (s!("nothing"), s!("ps_5_0"))).is_err());
}

/// docs/research/09-encoding-pipeline.md §3 has these codes.
#[test]
fn black_white_and_the_bars_have_their_codes() {
    let bench = Bench::new();
    for (rgb, [y, u, v]) in [
        ([0, 0, 0], [16, 128, 128]),
        ([255, 255, 255], [235, 128, 128]),
        ([191, 191, 191], [180, 128, 128]),
        ([191, 191, 0], [168, 44, 136]),
        ([0, 191, 191], [145, 147, 44]),
        ([0, 191, 0], [133, 63, 52]),
        ([191, 0, 191], [63, 193, 204]),
        ([191, 0, 0], [51, 109, 212]),
        ([0, 0, 191], [28, 212, 120]),
    ] {
        let got = bench.convert(&Picture::flat((64, 36), rgb), (64, 36));
        let near = |code: &u8, wanted: u8| code.abs_diff(wanted) <= 1;
        let first = [got.y[0], got.uv[0], got.uv[1]];
        assert!(got.y.iter().all(|code| near(code, y)), "{rgb:?}: {first:?}");
        let mut uv = got.uv.as_chunks::<2>().0.iter();
        assert!(
            uv.all(|c| near(&c[0], u) && near(&c[1], v)),
            "{rgb:?}: {first:?}"
        );
    }
}

#[test]
fn a_whole_pattern_at_the_same_size_is_exact() {
    let picture = Picture::pattern((1280, 720), 77);
    let codes = |rgb: &[u8; 3]| ycbcr(rgb.map(f64::from), BT709, Range::Limited);
    let codes: Vec<[f64; 3]> = picture.rgb.iter().map(codes).collect();
    let plane = |n: usize| -> Vec<f64> { codes.iter().map(|code| code[n]).collect() };
    let [u, v] = [1, 2].map(|n| subsample_chroma(&plane(n), 1280, 720).unwrap());
    let wanted = Wanted {
        width: 1280,
        y: plane(0),
        uv: u.into_iter().zip(v).flat_map(|(u, v)| [u, v]).collect(),
    };
    let (off, at) = Bench::new().convert(&picture, (1280, 720)).off(&wanted);
    assert!(off < ROUNDED, "{off}: {at}");
}

#[test]
fn at_every_scale_a_pixel_is_the_mean_of_what_it_covers() {
    let bench = Bench::new();
    let out = (96, 72);
    for (a, b) in [
        (1, 1),
        (4, 3),
        (3, 2),
        (2, 1),
        (8, 3),
        (3, 1),
        (3, 4),
        (1, 2),
        (1, 3),
    ] {
        let captured = [out.0, out.1].map(|side| side * a as u32 / b as u32);
        let picture = Picture::noise((captured[0], captured[1]), 5);
        let got = bench.convert(&picture, out);
        let (off, at) = got.off(&picture.wanted((a, b)));
        assert!(off < ROUNDED, "{a} to {b}: {off}: {at}");
        // With room to spare, the same picture is in the middle.
        for (out, left, top) in [((104, 72), 4, 0), ((96, 84), 0, 6)] {
            let framed = bench.convert(&picture, out);
            assert!(
                framed == got.framed(out, left, top),
                "{a} to {b} in {out:?}"
            );
        }
    }
}

/// What `kairo-verify` asks of a clip that was scaled, against the pattern drawn at the clip's
/// size: 40 dB in the worst plane, for Y over the moving bars and the ramp and for U and V over
/// the bars, without two rows at every edge. And the barcodes have to be readable.
#[test]
fn a_scaled_pattern_is_as_good_as_kairo_verify_wants_it() {
    let bench = Bench::new();
    let (out, frame) = ((1920, 1080), 77);
    let wanted = bench.convert(&Picture::pattern(out, frame), out);
    let rows = |(top, bottom)| px_y(top, 1080) as usize + 2..px_y(bottom, 1080) as usize - 2;
    let (bars, ramp) = (rows(BARS_U), rows(RAMP_U));
    let half: Vec<usize> = (bars.start.div_ceil(2)..bars.end / 2).collect();
    let both: Vec<usize> = bars.chain(ramp).collect();
    for size in [(2560, 1440), (3840, 2160), (1280, 720)] {
        let got = bench.convert(&Picture::pattern(size, frame), out);
        for (name, got, wanted, rows, from, step) in [
            ("Y", &got.y, &wanted.y, &both, 0, 1),
            ("U", &got.uv, &wanted.uv, &half, 0, 2),
            ("V", &got.uv, &wanted.uv, &half, 1, 2),
        ] {
            let codes = |&row: &usize| (row * 1920 + from..(row + 1) * 1920).step_by(step);
            let off = |at: usize| f64::from(got[at].abs_diff(wanted[at]));
            let squares: f64 = rows.iter().flat_map(codes).map(|at| off(at).powi(2)).sum();
            let count = (rows.len() * 1920 / step) as f64;
            let psnr = 10.0 * (255.0_f64.powi(2) * count / squares).log10();
            eprintln!("{size:?} to {out:?}: {name} {psnr:.1} dB");
            assert!(psnr >= 40.0, "{size:?}: {name} has {psnr:.1} dB");
        }
        for copy in [CodeCopy::A, CodeCopy::B] {
            let mut cells = [[0.0; CODE_COLS]; CODE_ROWS];
            for (row, y) in cells.iter_mut().zip(0..) {
                for (cell, x) in row.iter_mut().zip(0..) {
                    let middle = |n: i64| n * CELL_U + CELL_U / 2;
                    let x = px_centred(
                        middle(x - CODE_COLS as i64 / 2),
                        Size::new(1920, 1080).unwrap(),
                    );
                    let y = px_y(copy.top_u() + middle(y), 1080);
                    *cell = got.y[(y * 1920 + x) as usize].into();
                }
            }
            let code = read_barcode(&cells).unwrap();
            assert_eq!((code.frame24, code.tag), (77, 42), "{size:?}");
        }
    }
}

#[test]
fn the_picture_and_the_bars_are_where_they_belong() {
    let bench = Bench::new();
    let out = (192, 108);
    for (captured, [left, top, width, height]) in [
        // Wide: 80.4 rows.
        ((344, 144), [0, 14, 192, 80]),
        ((801, 333), [0, 14, 192, 80]),
        // Tall: 60.8 and 44.9 columns.
        ((108, 192), [66, 0, 60, 108]),
        ((333, 801), [74, 0, 44, 108]),
        // Odd, but near enough to the output's proportions, or to its size.
        ((137, 77), [0, 0, 192, 108]),
        ((191, 107), [0, 0, 192, 108]),
        // Smaller than the output.
        ((64, 48), [24, 0, 144, 108]),
    ] {
        // Red, so that U and V show where they are too.
        let got = bench.convert(&Picture::flat(captured, [255, 0, 0]), out);
        for (at, y) in got.y.iter().enumerate() {
            let (x, row) = (at % got.width, at / got.width);
            let inside = (left..left + width).contains(&x) && (top..top + height).contains(&row);
            assert_eq!(
                *y,
                if inside { 63 } else { 16 },
                "{captured:?}: Y {x}, {row}"
            );
        }
        for (at, uv) in got.uv.as_chunks::<2>().0.iter().enumerate() {
            let (x, row) = (at % (got.width / 2) * 2, at / (got.width / 2) * 2);
            let inside = (left..left + width).contains(&x) && (top..top + height).contains(&row);
            let wanted = if inside { [102, 240] } else { [128, 128] };
            assert_eq!(*uv, wanted, "{captured:?}: U and V at {x}, {row}");
        }
    }
}

#[test]
fn padding_between_the_rows_stays_as_it_was() {
    let bench = Bench::new();
    let picture = Picture::noise((64, 36), 1);
    let wanted = bench.convert(&picture, (64, 36));
    let (y_stride, uv_stride) = (64 + 13, 64 + 6);
    // The last rows have no padding, so the memory is as small as it can be.
    let (mut y, mut uv) = (
        vec![0xA5; y_stride * 35 + 64],
        vec![0xA5; uv_stride * 17 + 64],
    );
    let to = Nv12::Memory {
        y: &mut y,
        y_stride,
        uv: &mut uv,
        uv_stride,
    };
    let texture = picture.on(&bench.gpu);
    bench
        .converter((64, 36))
        .convert(&texture, picture.shape(), to)
        .unwrap();
    for (plane, stride, wanted) in [(y, y_stride, wanted.y), (uv, uv_stride, wanted.uv)] {
        for (row, wanted) in plane.chunks(stride).zip(wanted.chunks(64)) {
            assert_eq!(&row[..64], wanted);
            assert!(row[64..].iter().all(|&byte| byte == 0xA5));
        }
    }
}

/// As when a window is resized: every picture has another shape than the one before it.
#[test]
fn a_picture_has_nothing_of_the_one_before_it() {
    let bench = Bench::new();
    let out = (96, 72);
    let pictures: Vec<Picture> = [(96, 72), (200, 40), (40, 200), (96, 72), (97, 71), (30, 30)]
        .into_iter()
        .zip(1..)
        .map(|(size, seed)| Picture::noise(size, seed))
        .collect();
    let alone: Vec<Yuv> = pictures
        .iter()
        .map(|picture| bench.convert(picture, out))
        .collect();
    let textures: Vec<_> = pictures
        .iter()
        .map(|picture| picture.on(&bench.gpu))
        .collect();
    let mut converter = bench.converter(out);
    for round in 0..3 {
        for ((picture, texture), alone) in pictures.iter().zip(&textures).zip(&alone) {
            let got = into_memory(&mut converter, texture, picture.shape()).unwrap();
            assert!(got == *alone, "round {round}, {:?}", picture.size);
        }
    }
}

/// Another converter takes the lock for its own draws. A third thread sets things on the shared
/// context and looks whether they stay: with the lock, as FFmpeg does, and without it, as the
/// encoder's driver does, which doesn't know our lock.
#[test]
fn others_can_use_the_context_at_the_same_time() {
    let bench = &Bench::new();
    let keeps_its_settings = move || {
        let context = bench.gpu.context();
        let texture = texture(&bench.gpu, DXGI_FORMAT_R8_UNORM, (8, 8), 1, For::Drawing).unwrap();
        let mine = target(&bench.gpu, &texture, 0, DXGI_FORMAT_R8_UNORM).unwrap();
        for round in 0..3000_u32 {
            let held = round.is_multiple_of(2).then(|| bench.lock.enter());
            let port = D3D11_VIEWPORT {
                Width: 1.0 + round as f32,
                Height: 1.0,
                ..D3D11_VIEWPORT::default()
            };
            let (mut found, mut count) = ([D3D11_VIEWPORT::default(); 1], 1);
            let (mut target, mut shown) = ([None], [None]);
            // SAFETY: a target of the same device; the out-pointers are locals.
            unsafe {
                context.RSSetViewports(Some(&[port]));
                context.OMSetRenderTargets(Some(&[Some(mine.clone())]), None);
                thread::yield_now();
                context.RSGetViewports(&mut count, Some(found.as_mut_ptr()));
                context.OMGetRenderTargets(Some(&mut target), None);
                context.PSGetShaderResources(0, Some(&mut shown));
            }
            assert_eq!((count, found), (1, [port]), "round {round}");
            assert_eq!(target, [Some(mine.clone())], "round {round}");
            assert_eq!(shown, [None], "round {round}");
            drop(held);
        }
    };
    let converts = move |size, out, seed| {
        let picture = Picture::noise(size, seed);
        let wanted = bench.convert(&picture, out);
        let (texture, mut converter) = (picture.on(&bench.gpu), bench.converter(out));
        for round in 0..40 {
            let got = into_memory(&mut converter, &texture, picture.shape()).unwrap();
            assert!(got == wanted, "{size:?}, round {round}");
        }
    };
    thread::scope(|threads| {
        threads.spawn(keeps_its_settings);
        threads.spawn(move || converts((200, 100), (64, 64), 7));
        converts((96, 72), (96, 72), 8);
    });
}

/// The software renderer takes arrays of 1 and 2 pictures in NV12, and no larger ones
/// [CI, 2026-12-26].
#[test]
fn every_slice_of_an_nv12_texture_gets_its_own_picture() {
    let bench = Bench::new();
    let out = (96, 72);
    let pictures = [(200, 100), (97, 71)].map(|size| Picture::noise(size, size.0.into()));
    let wanted = pictures
        .each_ref()
        .map(|picture| bench.convert(picture, out));
    let captured = pictures.each_ref().map(|picture| picture.on(&bench.gpu));
    let mut converter = bench.converter(out);
    for slices in [1, 2] {
        let target = texture(&bench.gpu, DXGI_FORMAT_NV12, out, slices, For::Drawing).unwrap();
        let mut draw = |slice: u32, n: usize| {
            let to = Nv12::Texture {
                texture: &target,
                slice,
            };
            converter.convert(&captured[n], pictures[n].shape(), to)
        };
        // The other picture first, so that nothing of it may stay.
        for slice in 0..slices {
            assert_eq!(draw(slice, 1 - slice as usize), Ok(()));
        }
        for slice in 0..slices {
            assert_eq!(draw(slice, slice as usize), Ok(()));
        }
        assert!(draw(slices, 0).is_err());
        for slice in 0..slices {
            let got = bench.drawn(&target, slice, out);
            assert!(got == wanted[slice as usize], "slice {slice} of {slices}");
        }
    }
}

/// While somebody else holds the lock, as FFmpeg does, none of our draws may come between.
#[test]
fn a_picture_waits_for_the_lock() {
    let bench = &Bench::new();
    let held = bench.lock.enter();
    thread::scope(|threads| {
        let (tell, told) = mpsc::channel();
        threads.spawn(move || {
            bench.convert(&Picture::flat((64, 36), [0; 3]), (64, 36));
            tell.send(())
        });
        let early = told.recv_timeout(Duration::from_millis(300));
        drop(held);
        assert_eq!(early, Err(RecvTimeoutError::Timeout));
        assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(()));
    });
}

/// The capture and FFmpeg go on while a picture is read back. A `Map` that waits for the card
/// holds up another thread's call for more than half of the whole time, and ours for less than a
/// twentieth [CI, 2026-12-26].
#[test]
fn nobody_waits_while_a_picture_is_read_back() {
    let bench = &Bench::new();
    let picture = Picture::flat((2560, 1440), [0; 3]);
    let (texture, mut converter) = (picture.on(&bench.gpu), bench.converter((1920, 1080)));
    let mut round = || {
        let done = &AtomicBool::new(false);
        thread::scope(|threads| {
            let others = threads.spawn(move || {
                let mut longest = Duration::ZERO;
                while !done.load(Ordering::Relaxed) {
                    let since = Instant::now();
                    // SAFETY: a single call without arguments, which the device protects.
                    unsafe { bench.gpu.context().RSSetViewports(None) };
                    longest = longest.max(since.elapsed());
                    thread::sleep(Duration::from_millis(1));
                }
                longest
            });
            let since = Instant::now();
            let converted = into_memory(&mut converter, &texture, picture.shape());
            let all = since.elapsed();
            done.store(true, Ordering::Relaxed);
            converted.unwrap();
            (others.join().unwrap(), all)
        })
    };
    // A busy machine can hold up any call, so one good round of five is enough.
    let rounds: Vec<_> = (0..5).map(|_| round()).collect();
    let good = |&(longest, all): &(Duration, Duration)| longest < all / 4;
    assert!(
        rounds.iter().any(good),
        "longest call, whole time: {rounds:?}"
    );
}

/// The levels that SP3 judges by (docs/PLAN.md), the converter's own, and the ends of what they can
/// be. The last three monitors have no room above white, so there the curve is a cut at white.
const LEVELS: [(f64, f64); 9] = [
    (240.0, 1_000.0),
    (200.0, 1_000.0),
    (203.0, 1_499.0),
    (80.0, 4_000.0),
    (80.0, 400.0),
    (998.0, 1_000.0),
    (400.0, 400.000_03),
    (480.0, 400.0),
    (1_000.0, 400.0),
];

/// docs/research/16-verify-testbed/signals.md §4 has these codes, for a white of 240 nits and a
/// peak of 1,000. `kairo-verify` allows 2 codes.
#[test]
fn the_testbeds_hdr_patches_have_their_codes() {
    let bench = Bench::new();
    let codes = [
        16.0, 65.4, 113.5, 150.1, 177.0, 195.3, 207.8, 215.0, 229.4, 234.0, 235.0, 235.0,
    ];
    for (patch, wanted) in codes.into_iter().enumerate() {
        let grey = Light::flat((64, 36), [hdr_patch_nits(patch, 240.0); 3]);
        let got = bench.convert_hdr(&grey, (64, 36), (240.0, 1_000.0));
        let near = |&code: &u8| (f64::from(code) - wanted).abs() < 0.8;
        assert!(got.y.iter().all(near), "patch {patch}: {}", got.y[0]);
        assert!(got.uv.iter().all(|&code| code == 128), "patch {patch}");
    }
}

/// From black to brighter than any monitor, in steps of a hundredth: against the reference.
#[test]
fn every_grey_follows_the_curve_at_every_level() {
    let bench = Bench::new();
    let size = (48, 32);
    let mut greys = Light::flat(size, [0.0; 3]);
    for (pixel, step) in greys.rgb.iter_mut().skip(1).zip(0..) {
        *pixel = [light(0.004 * 1.01_f64.powi(step)); 3];
    }
    let brightest = nits(greys.rgb[greys.rgb.len() - 1][0]);
    assert!(brightest > 10_000.0, "{brightest}");
    let texture = greys.on(&bench.gpu);
    let mut converter = bench.converter(size);
    for (white, peak) in LEVELS {
        converter.set_hdr_levels(white, peak);
        let got = into_memory(&mut converter, &texture, greys.shape()).unwrap();
        // The reference's curve cuts off at the peak first, and a white above that would be grey.
        let curve = match peak > white {
            true => Curve::Natural,
            false => Curve::MatchSdrApps,
        };
        for (code, [grey, ..]) in got.y.iter().zip(&greys.rgb) {
            let wanted = sdr_luma(nits(*grey), curve, peak, white).unwrap();
            let off = (f64::from(*code) - wanted).abs();
            let case = format!("{} nits for {white} of {peak}", nits(*grey));
            assert!(off < ROUNDED_TWICE, "{case}: {code}, not {wanted:.2}");
        }
        assert!(got.uv.iter().all(|&code| code == 128), "{white} of {peak}");
    }
}

/// Colours in BT.709 and outside of it, below the knee and above the peak, and with values that are
/// no brightness at all, which may only change their own pixel.
#[test]
fn every_colour_follows_its_brightest_part_at_every_scale() {
    let bench = Bench::new();
    let out = (96, 72);
    for (a, b) in [(1, 1), (4, 3), (2, 1), (3, 4)] {
        let captured = [out.0, out.1].map(|side| side * a as u32 / b as u32);
        let picture = Light::noise((captured[0], captured[1]), 9);
        let texture = picture.on(&bench.gpu);
        let mut converter = bench.converter(out);
        for (white, peak) in LEVELS {
            converter.set_hdr_levels(white, peak);
            let got = into_memory(&mut converter, &texture, picture.shape()).unwrap();
            let (off, at) = got.off(&picture.in_sdr(white, peak).wanted((a, b)));
            let case = format!("{a} to {b}, {white} of {peak}");
            assert!(off < ROUNDED_TWICE, "{case}: {off}: {at}");
        }
    }
}

/// By name, and calculated by hand: the curve makes 240 nits 193.2, and 400 nits 226.4.
#[test]
fn a_bright_colour_keeps_its_hue_and_one_outside_bt709_goes_to_its_edge() {
    let bench = Bench::new();
    for (nits, rgb) in [
        // Red as bright as white, brighter, and beyond the peak.
        ([240.0, 0.0, 0.0], [232, 0, 0]),
        ([400.0, 0.0, 0.0], [249, 0, 0]),
        ([5_000.0, 0.0, 0.0], [255, 0, 0]),
        // Fire, and the same ten times as bright.
        ([400.0, 120.0, 12.0], [249, 145, 47]),
        ([4_000.0, 1_200.0, 120.0], [255, 149, 48]),
        // BT.2020's green and blue in BT.709: Report ITU-R BT.2407-0, equation 1.
        ([-58.8, 113.3, -10.1], [0, 183, 0]),
        ([-7.3, -0.8, 111.9], [0, 0, 182]),
    ] {
        let picture = Light::flat((64, 36), nits);
        let got = bench.convert_hdr(&picture, (64, 36), (240.0, 1_000.0));
        let got = [got.y[0], got.uv[0], got.uv[1]];
        let wanted = ycbcr(rgb.map(f64::from), BT709, Range::Limited);
        let near = |(code, wanted): (&u8, &f64)| (f64::from(*code) - wanted).abs() < 1.1;
        let right = got.iter().zip(&wanted).all(near);
        assert!(right, "{nits:?}: {got:?}, not {wanted:.1?}");
    }
}

/// Where the monitor has nothing above white, an SDR program looks in a clip as it does from a
/// monitor in SDR, also when it is scaled.
#[test]
fn without_room_above_white_an_sdr_program_is_the_same_in_hdr() {
    let bench = Bench::new();
    let picture = Picture::noise((128, 96), 3);
    let shown = Light::showing(&picture, 480.0);
    for out in [(128, 96), (96, 72), (64, 64)] {
        let got = bench.convert_hdr(&shown, out, (480.0, 400.0));
        let wanted = bench.convert(&picture, out);
        let near = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 1;
        assert!(got.y.iter().zip(&wanted.y).all(near), "{out:?}");
        assert!(got.uv.iter().zip(&wanted.uv).all(near), "{out:?}");
    }
}

#[test]
fn a_picture_of_broken_values_leaves_nothing_behind() {
    let bench = Bench::new();
    let mut converter = bench.converter((64, 36));
    let grey = Light::flat((64, 36), [100.0; 3]);
    let wanted = into_memory(&mut converter, &grey.on(&bench.gpu), grey.shape()).unwrap();
    // The most a 16-bit floating point can be is 5 million nits.
    for (value, y) in [
        (NOT_A_NUMBER, 16),
        (BELOW_0 | NOT_A_NUMBER, 16),
        (BELOW_0 | INFINITY, 16),
        (light(-80.0), 16),
        (INFINITY, 235),
        (INFINITY - 1, 235),
    ] {
        let mut broken = Light::flat((64, 36), [0.0; 3]);
        broken.rgb.fill([value; 3]);
        let got = into_memory(&mut converter, &broken.on(&bench.gpu), broken.shape()).unwrap();
        assert!(
            got.y.iter().all(|&code| code == y),
            "{value:x}: {}",
            got.y[0]
        );
        assert!(got.uv.iter().all(|&code| code == 128), "{value:x}");
        let next = into_memory(&mut converter, &grey.on(&bench.gpu), grey.shape()).unwrap();
        assert!(next == wanted, "after {value:x}");
    }
}

/// A recording goes on while the monitor's HDR is switched on and off, a window changes its size
/// and the user moves Windows' setting. No picture may go another one's way or get its levels.
#[test]
fn hdr_can_come_and_go_with_every_picture() {
    let bench = Bench::new();
    let (out, wide, tall) = ((96, 72), (200, 40), (40, 200));
    // The picture on the card, what is said before it, and what it is with a converter of its own.
    let sdr = |size, seed| {
        let picture = Picture::noise(size, seed);
        let texture = picture.on(&bench.gpu);
        (texture, picture.shape(), None, bench.convert(&picture, out))
    };
    let hdr = |size, seed, said, levels| {
        let picture = Light::noise(size, seed);
        let texture = picture.on(&bench.gpu);
        let alone = bench.convert_hdr(&picture, out, levels);
        (texture, picture.shape(), said, alone)
    };
    let known = (240.0, 1_500.0);
    let pictures = [
        sdr(out, 1),
        // Switched on, before anybody has said the levels. Then they come, and stay.
        hdr(out, 2, None, (200.0, 1_000.0)),
        hdr(out, 3, Some(known), known),
        hdr(out, 4, None, known),
        hdr(out, 5, Some((0.0, f64::NAN)), known),
        sdr(out, 6),
        hdr(out, 7, None, known),
        // Other levels with every picture, also when the size is another one.
        hdr(out, 8, Some((80.0, 400.0)), (80.0, 400.0)),
        hdr(out, 9, Some((480.0, 0.0)), (480.0, 400.0)),
        hdr(wide, 10, Some((120.0, 2_000.0)), (120.0, 2_000.0)),
        sdr(wide, 11),
        hdr(tall, 12, None, (120.0, 2_000.0)),
        sdr(tall, 13),
        hdr(out, 14, Some((200.0, 1_000.0)), (200.0, 1_000.0)),
    ];
    let mut converter = bench.converter(out);
    let say = |converter: &mut Converter, said: &Option<(f64, f64)>| {
        if let Some((white, peak)) = *said {
            converter.set_hdr_levels(white, peak);
        }
    };
    for round in 0..3 {
        for (n, (texture, shape, said, alone)) in pictures.iter().enumerate() {
            say(&mut converter, said);
            let got = into_memory(&mut converter, texture, *shape).unwrap();
            assert!(got == *alone, "round {round}, picture {n}");
            // What only HDR needs goes with it.
            assert_eq!(converter.draws.between.is_some(), shape.hdr, "picture {n}");
        }
        // The card gets all of them before anybody asks for the first.
        let drawn = pictures.each_ref().map(|(captured, shape, said, _)| {
            say(&mut converter, said);
            let texture = texture(&bench.gpu, DXGI_FORMAT_NV12, out, 1, For::Drawing).unwrap();
            let to = Nv12::Texture {
                texture: &texture,
                slice: 0,
            };
            converter.convert(captured, *shape, to).unwrap();
            texture
        });
        for (n, (texture, (.., alone))) in drawn.iter().zip(&pictures).enumerate() {
            let right = bench.drawn(texture, 0, out) == *alone;
            assert!(right, "round {round}, picture {n} in a texture");
        }
    }
}

#[test]
fn what_cannot_be_converted_is_an_error() {
    let bench = Bench::new();
    let new = |out| Converter::new(&bench.gpu, &bench.lock, out).map(|_| ());
    for out in [(0, 0), (63, 36), (64, 35), (64, 0), (16_386, 64)] {
        assert!(new(out).is_err(), "{out:?}");
    }

    let picture = Picture::flat((64, 36), [0; 3]);
    let texture = picture.on(&bench.gpu);
    let right = picture.shape();
    let mut converter = bench.converter((64, 36));
    let mut into = |shape, sizes: [usize; 4]| {
        let [y, y_stride, uv, uv_stride] = sizes;
        let to = Nv12::Memory {
            y: &mut vec![0; y],
            y_stride,
            uv: &mut vec![0; uv],
            uv_stride,
        };
        converter.convert(&texture, shape, to)
    };
    let room = [64 * 36, 64, 64 * 18, 64];
    assert_eq!(into(right, room), Ok(()));
    // The shape says how to read the texture, so a wrong one can't give a wrong picture.
    let hdr = Shape { hdr: true, ..right };
    assert!(into(hdr, room).unwrap_err().contains("scRGB"));
    // The shape of another picture, such as the one after a resize.
    assert!(into(Shape { width: 66, ..right }, room).is_err());
    assert!(into(right, [64 * 36 - 1, 64, 64 * 18, 64]).is_err());
    assert!(into(right, [64 * 36, 64, 64 * 18 - 1, 64]).is_err());
    assert!(into(right, [64 * 36, 63, 64 * 18, 64]).is_err());
    assert_eq!(into(right, room), Ok(()));

    // The other way round.
    let light = Light::flat((64, 36), [80.0; 3]);
    let captured = light.on(&bench.gpu);
    assert!(into_memory(&mut converter, &captured, right).is_err());
    assert!(into_memory(&mut converter, &captured, light.shape()).is_ok());

    // A target that isn't NV12.
    let to = Nv12::Texture {
        texture: &texture,
        slice: 0,
    };
    assert!(converter.convert(&texture, right, to).is_err());
}

/// Direct3D 11 has no call that loses a device. The software renderer loses its device once it was
/// given a texture of another one: 60 times out of 60 [CI, 2026-12-26].
#[test]
fn a_lost_device_is_an_error() {
    let (bench, other) = (Bench::new(), Bench::new());
    let picture = Picture::flat((64, 36), [0; 3]);
    let (ours, theirs) = (picture.on(&bench.gpu), picture.on(&other.gpu));
    let mut converter = bench.converter((64, 36));
    let mut convert = |texture| into_memory(&mut converter, texture, picture.shape());

    // The converter looks first and refuses such a texture, so nothing happens.
    assert!(convert(&theirs).unwrap_err().contains("this device"));
    assert!(convert(&ours).is_ok());

    assert!(shown(&bench.gpu, &theirs).is_err());
    for _ in 0..2 {
        let why = convert(&ours).unwrap_err();
        assert!(why.contains("lost"), "{why}");
    }
    assert!(Converter::new(&bench.gpu, &bench.lock, (64, 36)).is_err());
    assert!(nv12_works(&bench.gpu, &bench.lock).is_err());
}
