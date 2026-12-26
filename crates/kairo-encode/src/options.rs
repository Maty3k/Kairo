// SPDX-License-Identifier: GPL-3.0-or-later
//! The encoders' options (docs/research/15-implementation-cookbook.md §4.4), in one list for each
//! encoder. Every option is set, and compared with what FFmpeg then holds: once before the encoder
//! opens and once after, since FFmpeg changes some by itself. An option that it doesn't know, won't
//! take or has changed is an error.
//!
//! **What this doesn't show.** FFmpeg passes the options on to AMD's driver and to Windows, and
//! ignores most of their answers (FFmpeg 9.0.2, `amfenc_h264.c` and `mfenc.c`). So whether the
//! encoder did what it was told, only its H.264 shows, and `kairo-verify` reads that.
//!
//! The lists and the check of the settings need no FFmpeg, so the Mac tests them too.

#![allow(unsafe_code)]

use std::fmt;

use kairo_core::ffmpeg_cli::amf_buffer_start;

use crate::settings::{Encoder, Frames, VideoSettings};

/// The highest peak that any encoder is asked for, until SP7 has shown that more is safe
/// (CLAUDE.md). It holds for Windows' encoders too, which may be the same card's.
pub const MOST_PEAK: u32 = 50_000_000;

/// What an option is set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    /// A number. A switch is 0 or 1.
    Number(u32),
    /// A name that FFmpeg has for one of the option's numbers.
    Name(&'static str),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Number(number) => number.fmt(f),
            Value::Name(name) => name.fmt(f),
        }
    }
}

use Value::{Name, Number};

/// An option, under FFmpeg's name for it, and what it is set to.
pub type Named = (&'static str, Value);

/// Why no encoder is opened with `s`, if there is a reason.
pub fn check(s: &VideoSettings) -> Result<(), String> {
    let (width, height) = s.size;
    if [width, height]
        .iter()
        .any(|&side| side == 0 || side % 2 != 0)
    {
        return Err(format!(
            "a picture of {width}x{height}: both have to be even"
        ));
    }
    if s.bit_rate == 0 || s.bit_rate > s.peak {
        let (rate, peak) = (s.bit_rate, s.peak);
        return Err(format!("{rate} bits a second with a peak of {peak}"));
    }
    if s.peak > MOST_PEAK {
        return Err(format!(
            "a peak of {} bits a second: {MOST_PEAK} is the most",
            s.peak
        ));
    }
    Ok(())
}

/// Every option of the encoder that `s` asks for, in the order in which they are set.
pub fn list(s: &VideoSettings) -> Vec<Named> {
    // One second, so a clip can start at any second. `rate` is at most 120.
    let gop = s.rate.hz() as u32;
    let mut list = match s.encoder {
        Encoder::Amf => amf(s, gop),
        Encoder::MediaFoundation => media_foundation(s, gop),
    };
    // What the converter makes. AMF writes them into its stream. Media Foundation doesn't, but the
    // file gets them from here either way.
    list.extend([
        ("color_range", Name("tv")),
        ("colorspace", Name("bt709")),
        ("color_primaries", Name("bt709")),
        ("color_trc", Name("bt709")),
    ]);
    list
}

/// `h264_amf`'s: the ones that M1 measures with (`kairo_core::ffmpeg_cli::amf_h264`, which a test
/// holds them against).
fn amf(s: &VideoSettings, gop: u32) -> Vec<Named> {
    vec![
        ("usage", Name("transcoding")),
        ("quality", Name("balanced")),
        ("rc", Name("vbr_peak")),
        ("b", Number(s.bit_rate)),
        ("maxrate", Number(s.peak)),
        ("bufsize", Number(s.peak)),
        // Left to itself, FFmpeg gives the driver nonsense at a peak of 50 Mbps, and no option
        // that is read back shows it.
        ("rc_init_occupancy", Number(amf_buffer_start(s.peak))),
        ("g", Number(gop)),
        ("vbaq", Number(1)),
        ("preanalysis", Number(0)),
        ("high_motion_quality_boost_enable", Number(0)),
        ("preencode", Number(0)),
        ("bf", Number(0)),
        ("max_b_frames", Number(0)),
        ("frame_skipping", Number(0)),
        ("filler_data", Number(0)),
        ("coder", Name("cabac")),
        ("profile", Name("high")),
        // The stream's headers before every keyframe.
        ("header_spacing", Number(gop)),
        ("async_depth", Number(4)),
    ]
}

/// `h264_mf`'s. FFmpeg also asks for CABAC, by itself (`mfenc.c`), but Windows' encoder in software
/// writes CAVLC all the same (measured on CI's runner).
fn media_foundation(s: &VideoSettings, gop: u32) -> Vec<Named> {
    vec![
        // On, FFmpeg looks only at the cards' encoders, and off, only at the ones in software.
        (
            "hw_encoding",
            Number(u32::from(s.frames == Frames::Textures)),
        ),
        ("rate_control", Name("pc_vbr")),
        // Pictures at a constant rate. Otherwise Windows may leave some out (`mfenc.c`).
        ("scenario", Name("camera_record")),
        ("b", Number(s.bit_rate)),
        ("maxrate", Number(s.peak)),
        // One second at the peak, as for AMF. FFmpeg counts it in bits but passes it on as it is,
        // and Windows takes bytes for H.264 (learn.microsoft.com, AVEncCommonBufferSize).
        ("bufsize", Number(s.peak / 8)),
        ("g", Number(gop)),
        ("bf", Number(0)),
        // High, which has no name here. Without it FFmpeg asks for Baseline.
        ("profile", Number(100)),
    ]
}

#[cfg(windows)]
pub(crate) use held::{read_back, set};

/// The options in FFmpeg's hands.
#[cfg(windows)]
mod held {
    use std::ffi::{CString, c_void};
    use std::ptr;

    use ffmpeg_next::codec::Context;
    use ffmpeg_sys_next::{AV_OPT_SEARCH_CHILDREN, av_opt_find, av_opt_get_int, av_opt_set};

    use super::{Named, Value};
    use crate::error::text;

    /// `word` for FFmpeg. None of ours has a zero in it. One that had would come out empty, and
    /// FFmpeg has no option of that name.
    fn c(word: &str) -> CString {
        CString::new(word).unwrap_or_default()
    }

    /// The context as the options' functions take it, which only read it unless they say `set`.
    fn object(context: &Context) -> *mut c_void {
        // SAFETY: only hands the pointer on.
        unsafe { context.as_ptr() }.cast_mut().cast()
    }

    /// Sets the options of `list` on an encoder that isn't open yet.
    pub(crate) fn set(context: &mut Context, list: &[Named]) -> Result<(), String> {
        for (name, value) in list {
            let (option, word) = (c(name), c(&value.to_string()));
            // Its own options come before the ones that every encoder has, as with the program.
            let flags = AV_OPT_SEARCH_CHILDREN;
            // SAFETY: nobody else uses the context now, and both words end with a zero and outlive
            // the call, which copies what it needs.
            let code =
                unsafe { av_opt_set(object(context), option.as_ptr(), word.as_ptr(), flags) };
            if code < 0 {
                let why = text(code.into());
                return Err(format!("the encoder's option {name} = {value}: {why}"));
            }
        }
        Ok(())
    }

    /// The options of `list` as FFmpeg holds them, or an error if one isn't what was asked for.
    pub(crate) fn read_back(
        context: &Context,
        list: &[Named],
    ) -> Result<Vec<(String, String)>, String> {
        let held = |&(name, value): &Named| {
            let mut number = 0;
            let (option, flags) = (c(name), AV_OPT_SEARCH_CHILDREN);
            // SAFETY: `option` and `number` are ours and outlive the call.
            let code =
                unsafe { av_opt_get_int(object(context), option.as_ptr(), flags, &mut number) };
            if code < 0 {
                let why = text(code.into());
                return Err(format!("reading the encoder's option {name} back: {why}"));
            }
            if meant(context, name, value) == Some(number) {
                Ok((name.to_owned(), value.to_string()))
            } else {
                Err(format!(
                    "the encoder's option {name} is {number}, not {value}"
                ))
            }
        };
        list.iter().map(held).collect()
    }

    /// The number that `value` stands for in the option `name`.
    fn meant(context: &Context, name: &str, value: Value) -> Option<i64> {
        let word = match value {
            Value::Number(number) => return Some(i64::from(number)),
            Value::Name(word) => c(word),
        };
        let (object, option, flags) = (object(context), c(name), AV_OPT_SEARCH_CHILDREN);
        // SAFETY: the words outlive the calls, which give null or an entry of FFmpeg's own tables,
        // which are there for good. A name's entry has its number in `i64_` (opt.h).
        unsafe {
            let option = av_opt_find(object, option.as_ptr(), ptr::null(), 0, flags).as_ref()?;
            let named = av_opt_find(object, word.as_ptr(), option.unit, 0, flags).as_ref()?;
            Some(named.default_val.i64_)
        }
    }
}

#[cfg(test)]
mod tests {
    use kairo_core::ffmpeg_cli;
    use kairo_core::timeline::FrameRate;

    use super::*;

    const HIGH: VideoSettings = VideoSettings {
        encoder: Encoder::Amf,
        frames: Frames::Textures,
        size: (2560, 1440),
        rate: FrameRate::Fps60,
        bit_rate: 36_000_000,
        peak: 50_000_000,
    };

    /// What the harness has measured is what the engine asks for.
    #[test]
    fn amf_gets_the_harness_s_options() {
        for (rate, gop) in [(FrameRate::Fps60, 60), (FrameRate::Fps120, 120)] {
            let program = ffmpeg_cli::amf_h264("36000000", "50000000", gop, 0);
            let (pairs, rest) = program.as_chunks::<2>();
            assert!(rest.is_empty());
            // The first two aren't options of the encoder.
            assert_eq!(pairs[0], ["-pix_fmt", "nv12"]);
            assert_eq!(pairs[1], ["-c:v", "h264_amf"]);
            let theirs: Vec<(&str, String)> = pairs[2..]
                .iter()
                .map(|[name, value]| {
                    let name = name.trim_start_matches('-').trim_end_matches(":v");
                    (name, value.clone())
                })
                .collect();

            let ours = list(&VideoSettings { rate, ..HIGH });
            let ours: Vec<(&str, String)> = ours
                .iter()
                .map(|(name, value)| (*name, value.to_string()))
                .collect();
            let (options, colours) = ours.split_at(theirs.len());
            assert_eq!(options, theirs);
            assert!(colours.iter().all(|(name, _)| name.starts_with("color")));
        }
    }

    /// FFmpeg takes all of AMF's options without an AMD card, and says no to what it doesn't know.
    #[cfg(windows)]
    #[test]
    fn an_option_that_ffmpeg_doesn_t_know_or_hold_is_an_error() {
        let amf = ffmpeg_next::encoder::find_by_name("h264_amf").unwrap();
        let mut context = ffmpeg_next::codec::Context::new_with_codec(amf);
        let list = list(&HIGH);
        assert_eq!(set(&mut context, &list), Ok(()));
        assert_eq!(read_back(&context, &list).unwrap().len(), list.len());

        for unknown in [("no_such_option", Number(1)), ("rc", Name("no_such_mode"))] {
            assert!(set(&mut context, &[unknown]).is_err());
            assert!(read_back(&context, &[unknown]).is_err());
        }
        for changed in [("g", Number(61)), ("profile", Name("main"))] {
            assert!(read_back(&context, &[changed]).is_err());
        }
    }

    #[test]
    fn media_foundation_is_the_card_s_with_textures_and_windows_own_with_memory() {
        for (frames, card) in [(Frames::Textures, 1), (Frames::Memory, 0)] {
            let encoder = Encoder::MediaFoundation;
            let list = list(&VideoSettings {
                encoder,
                frames,
                ..HIGH
            });
            assert!(list.contains(&("hw_encoding", Number(card))));
            assert!(list.contains(&("bf", Number(0))));
            assert!(list.contains(&("g", Number(60))));
            // 50 Mbps for a second, in bytes.
            assert!(list.contains(&("bufsize", Number(6_250_000))));
        }
    }

    #[test]
    fn no_encoder_gets_a_size_or_a_rate_that_it_must_not_have() {
        let size = |width, height| {
            check(&VideoSettings {
                size: (width, height),
                ..HIGH
            })
        };
        assert_eq!(size(1920, 1080), Ok(()));
        assert_eq!(size(1366, 768), Ok(()));
        for (width, height) in [(1365, 768), (1366, 767), (0, 768), (1366, 0)] {
            assert!(size(width, height).is_err(), "{width}x{height}");
        }

        let rates = |bit_rate, peak| {
            check(&VideoSettings {
                bit_rate,
                peak,
                ..HIGH
            })
        };
        assert_eq!(rates(50_000_000, 50_000_000), Ok(()));
        for (bit_rate, peak) in [(50_000_000, 50_000_001), (2, 1), (0, 1), (0, 0)] {
            assert!(rates(bit_rate, peak).is_err(), "{bit_rate} of {peak}");
        }
    }
}
