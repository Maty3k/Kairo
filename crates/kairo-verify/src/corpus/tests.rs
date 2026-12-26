// SPDX-License-Identifier: GPL-3.0-or-later
//! The corpus's recipes, manifest and judging, without FFmpeg; and, opt-in, CI's lossless
//! corpus built and judged through Homebrew's FFmpeg.

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
#[cfg(feature = "dev-tools")]
use crate::Report;
use crate::checks::Finding;
use crate::profile::{CONTENT_CHECKS, STRUCTURE_CHECKS};

#[test]
fn every_corpus_holds_research_16s_clips() {
    let gate = [
        "drop1",
        "dup1",
        "judder",
        "av50",
        "bars",
        "bframes",
        "nofaststart",
        "editlist",
        "colr",
        "swapped",
    ];
    let extras = [
        "nocolr",
        "two-defaults",
        "vfr",
        "gop2s",
        "bars-sparse",
        "unreadable",
        "cue",
        "leak",
        "noisy",
        "curve-swap",
        "av1000",
        "voice-stops",
        "dead-right",
        "bottom-edge",
        "rotated",
    ];
    for encoder in [
        Encoder::Amf,
        Encoder::Mf,
        Encoder::VideoToolbox,
        Encoder::Ipcm,
    ] {
        let recipes = recipes(encoder);
        let names: Vec<&str> = recipes.iter().map(|r| r.name).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "{encoder}");
        for name in ["good-1080p60", "good-1440p60", "good-hdr-1080p60"]
            .iter()
            .chain(&gate)
            .chain(&extras)
        {
            // CI's lossless corpus has every defect but B-frames (README §9).
            let wanted = !(encoder == Encoder::Ipcm && *name == "bframes");
            assert_eq!(names.contains(name), wanted, "{encoder}: {name}");
        }
        // The good clips come first, so the PC calibrates before any bad clip is judged, and
        // the box edits come after the good clip they edit.
        assert_eq!(
            names[..3],
            ["good-1080p60", "good-1440p60", "good-hdr-1080p60"]
        );
        for recipe in &recipes {
            let known = |id: &&str| STRUCTURE_CHECKS.contains(id) || CONTENT_CHECKS.contains(id);
            assert!(recipe.must_fail.iter().all(known), "{}", recipe.name);
            assert!(recipe.may_fail.iter().all(known), "{}", recipe.name);
            let good = recipe.name.starts_with("good");
            assert_eq!(recipe.must_fail.is_empty(), good, "{}", recipe.name);
            let entry = recipe.entry(encoder);
            assert_eq!(entry.is_good(), good);
            assert_eq!(entry.profile, "test");
            assert_eq!(
                entry.hold_ticks,
                (recipe.name != "bframes").then_some(HOLD_TICKS),
                "{}",
                recipe.name
            );
            assert_eq!(
                entry.av_offset_ms,
                (recipe.name == "av50").then_some(50.0),
                "{}",
                recipe.name
            );
            assert_eq!(entry.expect_file(), format!("{}.expect.json", recipe.name));
        }
    }
    // The defect frame scales with the clip (README §7.3: 930 of 1,800, 150 of CI's 240).
    let defect = |encoder, name| {
        recipes(encoder)
            .into_iter()
            .find(|r| r.name == name)
            .and_then(|r| r.defect(encoder))
    };
    assert_eq!(
        defect(Encoder::VideoToolbox, "drop1").as_deref(),
        Some("drop@930")
    );
    assert_eq!(defect(Encoder::Ipcm, "dup1").as_deref(), Some("dup@150"));
    assert_eq!(defect(Encoder::Amf, "gop2s").as_deref(), Some("gop=120"));
    assert_eq!(
        defect(Encoder::Amf, "colr").as_deref(),
        Some("set-colr 6 6 6 0")
    );
    assert_eq!(
        defect(Encoder::Amf, "swapped").as_deref(),
        Some("swap-game-voice")
    );
    assert_eq!(defect(Encoder::Amf, "good-1080p60"), None);
}

#[test]
fn encoders_parse_and_size_their_clips() {
    for name in ["h264_amf", "h264_mf", "h264_videotoolbox", "ipcm"] {
        assert_eq!(
            name.parse::<Encoder>().map(|e| e.to_string()),
            Ok(name.to_owned())
        );
    }
    for bad in ["libx264", "libx265", "copy", "h264_nvenc", ""] {
        assert!(bad.parse::<Encoder>().is_err(), "{bad}");
    }
    let vt = Encoder::VideoToolbox;
    assert_eq!(
        (
            vt.synth(Video::Good).format.width,
            vt.synth(Video::Good).seconds
        ),
        (1920, 30)
    );
    let high = vt.synth(Video::High);
    assert_eq!((high.format.width, high.source_hz), (2560, 360));
    let ci = Encoder::Ipcm.synth(Video::Gop2s);
    assert_eq!((ci.format.width, ci.seconds), (480, 4));
    assert_eq!(ci.codec, crate::synth::Codec::Ipcm { gop: 120 });
    for video in [
        Video::Good,
        Video::High,
        Video::Hdr(Curve::Natural),
        Video::Defect(Defect::Judder),
        Video::Gop2s,
        Video::Bframes,
    ] {
        assert!(Encoder::Amf.synth(video).check().is_ok(), "{video:?}");
        assert!(Encoder::Ipcm.synth(video).check().is_ok(), "{video:?}");
    }
}

#[cfg(feature = "dev-tools")]
#[test]
fn encoder_sessions_use_research_16s_recipes() {
    use super::build::{encode_args, mux_args};

    let amf = Encoder::Amf;
    let line = |encoder: Encoder, video, hw| {
        encode_args(encoder, video, &encoder.synth(video), hw, false).join(" ")
    };
    // README §7.2's PC row, word for word.
    assert_eq!(
        line(amf, Video::Good, Some(1)),
        "-hide_banner -nostdin -loglevel debug -n -init_hw_device d3d11va=kd:1 \
         -f rawvideo -pix_fmt nv12 -video_size 1920x1080 -framerate 60 -i pipe:0 \
         -vf setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv \
         -pix_fmt nv12 -c:v h264_amf -usage transcoding -quality balanced -rc vbr_peak \
         -b:v 25M -maxrate 40M -bufsize 40M -rc_init_occupancy 30000000 -g 60 -vbaq 1 \
         -preanalysis 0 -high_motion_quality_boost_enable 0 -preencode 0 -bf 0 -max_b_frames 0 \
         -frame_skipping 0 -filler_data 0 -coder cabac -profile:v high -header_spacing 60 \
         -async_depth 4 -an -movflags +faststart -use_editlist 0 v-good.mp4"
    );
    let high = line(amf, Video::High, None);
    assert!(
        high.contains("-init_hw_device d3d11va=kd -f rawvideo"),
        "{high}"
    );
    assert!(high.contains("-video_size 2560x1440"), "{high}");
    assert!(
        high.contains("-b:v 36M -maxrate 50M -bufsize 50M"),
        "{high}"
    );
    let bframes = line(amf, Video::Bframes, None);
    assert!(bframes.contains("-bf 2 -max_b_frames 2"), "{bframes}");
    assert!(
        bframes.contains("+faststart+negative_cts_offsets"),
        "{bframes}"
    );
    let gop = line(amf, Video::Gop2s, None);
    assert!(
        gop.contains("-g 120") && gop.contains("-header_spacing 120"),
        "{gop}"
    );
    assert_eq!(
        line(Encoder::VideoToolbox, Video::Good, None),
        "-hide_banner -nostdin -loglevel verbose -n \
         -f rawvideo -pix_fmt nv12 -video_size 1920x1080 -framerate 60 -i pipe:0 \
         -vf setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv \
         -c:v h264_videotoolbox -b:v 25M -maxrate 40M -g 60 -bf 0 -profile:v high \
         -an -movflags +faststart -use_editlist 0 v-good.mp4"
    );
    assert_eq!(
        line(Encoder::Ipcm, Video::Good, None),
        "-hide_banner -nostdin -loglevel verbose -n -f h264 -r 60 -i pipe:0 -c:v copy \
         -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv \
         -an -movflags +faststart -use_editlist 0 v-good.mp4"
    );
    // Media Foundation: High as its number, since h264_mf has no named profiles, on a hardware
    // MFT (PR 5c's review).
    assert_eq!(
        line(Encoder::Mf, Video::Bframes, None),
        "-hide_banner -nostdin -loglevel verbose -n \
         -f rawvideo -pix_fmt nv12 -video_size 1920x1080 -framerate 60 -i pipe:0 \
         -vf setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv \
         -pix_fmt nv12 -c:v h264_mf -hw_encoding 1 -b:v 25M -maxrate 40M -g 60 -bf 2 \
         -profile:v 100 -an -movflags +faststart+negative_cts_offsets -use_editlist 0 \
         v-bframes.mp4"
    );
    // README §7.2's colour fix goes after the encoder's options when asked for.
    let finished = encode_args(amf, Video::Good, &amf.synth(Video::Good), Some(1), true).join(" ");
    assert!(
        finished.contains(&format!(
            "-async_depth 4 -bsf:v {} -an",
            build::H264_METADATA
        )),
        "{finished}"
    );
    // Only the four encoders, AAC and stream copies are ever named (CLAUDE.md: no GPL code).
    for encoder in [
        Encoder::Amf,
        Encoder::Mf,
        Encoder::VideoToolbox,
        Encoder::Ipcm,
    ] {
        for recipe in recipes(encoder) {
            let (video, audio) = match recipe.make {
                Make::Mux { video, audio } => (video, audio),
                Make::Mutate(_) => continue,
            };
            let words = encode_args(encoder, video, &encoder.synth(video), None, true)
                .into_iter()
                .chain(mux_args(&recipe, video, audio));
            for word in words {
                assert!(
                    !word.contains("x264") && !word.contains("x265"),
                    "{encoder}: {word}"
                );
            }
        }
    }
    // The mux: four tracks with their titles, bitrates and the Mix alone the default.
    let swapped = recipes(Encoder::VideoToolbox)
        .into_iter()
        .find(|r| r.name == "swapped")
        .unwrap();
    let mux = mux_args(&swapped, Video::Good, Some(Defect::SwapGameVoice)).join(" ");
    for want in [
        "-i v-good.mp4 -i a-swap-game-voice-mix.wav -i a-swap-game-voice-game.wav",
        "-map 0:v -map 1:a -map 2:a -map 3:a -map 4:a -c:v copy -c:a aac",
        "-b:a:0 160k -metadata:s:a:0 title=Mix -metadata:s:a:0 handler_name=Mix \
         -metadata:s:a:0 language=und -disposition:a:0 default",
        "-b:a:2 128k -metadata:s:a:2 title=Mic",
        "-metadata:s:a:3 title=Voice chat",
        "-disposition:a:3 0 -movflags +faststart -use_editlist 0 swapped.mp4",
    ] {
        assert!(mux.contains(want), "{want} in {mux}");
    }
}

#[cfg(feature = "dev-tools")]
#[test]
fn a_relative_ffmpeg_is_found_from_the_callers_folder() {
    let program = |ffmpeg: &std::path::Path| {
        build::Build {
            encoder: Encoder::Ipcm,
            ffmpeg,
            hw_index: None,
            hw_device: None,
            presets: &Preset::ALL,
            finishing: false,
            out: std::path::Path::new("corpus"),
        }
        .program()
    };
    let here = std::env::current_dir().unwrap();
    let relative = std::path::Path::new("bin").join("ffmpeg");
    assert_eq!(program(&relative), here.join(&relative));
    assert_eq!(
        program(std::path::Path::new("ffmpeg")),
        std::path::PathBuf::from("ffmpeg")
    );
    // Absolute on this system: a drive letter on Windows, where `/opt/…` is relative.
    let absolute = here.join("tools").join("ffmpeg");
    assert_eq!(program(&absolute), absolute);
}

/// The lines of FFmpeg 8.0.1's verbose log that the checks read, from a VideoToolbox encode
/// on the Mac.
#[cfg(feature = "dev-tools")]
const VT_LOG: &str = "Input #0, rawvideo, from 'pipe:0':
  Stream #0:0: Video: rawvideo, 1 reference frame (NV12 / 0x3231564E), nv12, 640x360, 165888 kb/s, 60 tbr, 60 tbn
Stream mapping:
  Stream #0:0 -> #0:0 (rawvideo (native) -> h264 (h264_videotoolbox))
Output #0, mp4, to 'v.mp4':
  Metadata:
    encoder         : Lavf62.3.100
  Stream #0:0: Video: h264, 1 reference frame (avc1 / 0x31637661), nv12(tv, bt709, progressive), 640x360, q=2-31, 25000 kb/s, 60 fps, 15360 tbn
";

#[cfg(feature = "dev-tools")]
#[test]
fn logs_show_the_encoder_and_its_colour() {
    use super::build::{adapter_device, encode_log_problems, mux_log_problems, version};

    assert!(encode_log_problems(Encoder::VideoToolbox, VT_LOG, None, None).is_empty());
    // An unused option, another encoder, or BT.601 output each stop the build.
    let unused = format!(
        "{VT_LOG}[out#0/mp4 @ 0x1] Codec AVOption usage (x) has not been used for any stream."
    );
    assert_eq!(
        encode_log_problems(Encoder::VideoToolbox, &unused, None, None),
        ["an option no stream used"]
    );
    // Another encoder's log: no AMF mapping, neither device line, no adapter asked for and none
    // named.
    assert_eq!(
        encode_log_problems(Encoder::Amf, VT_LOG, None, None).len(),
        5
    );
    let bt601 = VT_LOG.replace("nv12(tv, bt709", "nv12(tv, smpte170m");
    assert_eq!(
        encode_log_problems(Encoder::VideoToolbox, &bt601, None, None),
        ["the output's video isn't \"nv12(tv, bt709\""]
    );
    // AMF's device lines and the adapter it opened, which must be the one asked for (README
    // §7.2, PR 5c's review): FFmpeg names the index before looking it up, and with an index that
    // doesn't exist it falls back to the default adapter without naming a vendor:device.
    let fallback = VT_LOG.replace("h264_videotoolbox", "h264_amf")
        + "[AVHWDeviceContext @ 0x1] Selecting d3d11va adapter 1\n\
           [h264_amf @ 0x2] Using device kd (type d3d11va) with h264_amf encoder.\n\
           [AVHWDeviceContext @ 0x3] AMF via D3D11.\n";
    assert_eq!(
        encode_log_problems(Encoder::Amf, &fallback, Some(1), None),
        [
            "no \"Using device vvvv:dddd\": the adapter wasn't found, and FFmpeg fell back to the default one"
        ]
    );
    let amf = fallback.replace(
        "Selecting d3d11va adapter 1\n",
        "Selecting d3d11va adapter 1\n[AVHWDeviceContext @ 0x1] Using device 1002:7550 (AMD Radeon).\n",
    );
    assert_eq!(adapter_device(&amf).as_deref(), Some("1002:7550"));
    assert_eq!(adapter_device(&fallback), None);
    assert!(encode_log_problems(Encoder::Amf, &amf, Some(1), None).is_empty());
    assert!(encode_log_problems(Encoder::Amf, &amf, Some(1), Some("1002:7550")).is_empty());
    assert_eq!(
        encode_log_problems(Encoder::Amf, &amf, Some(1), Some("1002:13c0")),
        ["the adapter is 1002:7550, not 1002:13c0"]
    );
    assert_eq!(
        encode_log_problems(Encoder::Amf, &amf, Some(0), None),
        ["no \"Selecting d3d11va adapter 0\""]
    );
    // CI's stream copy.
    let copy = "Stream mapping:
  Stream #0:0 -> #0:0 (copy)
Output #0, mp4, to 'v-good.mp4':
  Stream #0:0: Video: h264 (High), 1 reference frame (avc1 / 0x31637661), yuv420p(tv, bt709, progressive, left), 480x270
";
    assert!(encode_log_problems(Encoder::Ipcm, copy, None, None).is_empty());
    // A mux copies the video and encodes four tracks with FFmpeg's own AAC.
    let mux = "  Stream #0:0 -> #0:0 (copy)
  Stream #1:0 -> #0:1 (pcm_f32le (native) -> aac (native))
  Stream #2:0 -> #0:2 (pcm_f32le (native) -> aac (native))
  Stream #3:0 -> #0:3 (pcm_f32le (native) -> aac (native))
  Stream #4:0 -> #0:4 (pcm_f32le (native) -> aac (native))
";
    assert!(mux_log_problems(mux).is_empty());
    assert_eq!(
        mux_log_problems(&mux.replace("aac (native)", "aac (aac_at)")),
        ["0 tracks to FFmpeg's aac, not 4"]
    );
    assert_eq!(
        version("ffmpeg version 8.0.1 Copyright (c) 2000-2025 the FFmpeg developers").as_deref(),
        Some("8.0.1")
    );
    assert_eq!(
        version("ffmpeg version n9.0.2-17-g2a571b6068 Copyright (c)").as_deref(),
        Some("n9.0.2-17-g2a571b6068")
    );
    assert_eq!(version("ffprobe version 8.0.1"), None);
}

/// A finding with `status`, as a report lists it.
fn finding(id: &'static str, status: Status, value: serde_json::Value) -> Finding {
    Finding {
        id,
        status,
        required: true,
        detail: String::new(),
        value,
        limit: serde_json::Value::Null,
        events: Vec::new(),
        events_total: 0,
    }
}

/// A clip's findings: `av.start_alignment` holding `ticks`, `av.offset` reading `medians`, and
/// every id in `failed` failing.
fn findings(ticks: i64, medians: &[f64], failed: &[&'static str]) -> Vec<Finding> {
    let mut out = vec![
        finding(
            "av.start_alignment",
            Status::Pass,
            json!({"extension_ticks": ticks, "hold_ms": ticks as f64 * 1_000.0 / 15_360.0}),
        ),
        finding(
            "av.offset",
            Status::Pass,
            json!({"tracks": medians.iter().map(|m| json!({"measured": true, "median_ms": m}))
                .collect::<Vec<_>>()}),
        ),
    ];
    for &id in failed {
        match out.iter_mut().find(|f| f.id == id) {
            Some(f) => f.status = Status::Fail,
            None => out.push(finding(id, Status::Fail, serde_json::Value::Null)),
        }
    }
    out
}

#[test]
fn clips_are_judged_by_research_16s_rules() {
    let recipe = |name: &str| {
        recipes(Encoder::VideoToolbox)
            .into_iter()
            .find(|r| r.name == name)
            .unwrap()
            .entry(Encoder::VideoToolbox)
    };
    let problems =
        |entry: &Entry, verdict, checks: &[Finding]| judge(entry, verdict, checks).problems;
    let good = recipe("good-1080p60");
    assert!(problems(&good, Verdict::Pass, &findings(328, &[0.0], &[])).is_empty());
    assert_eq!(
        problems(&good, Verdict::Fail, &findings(328, &[0.0], &["video.gop"])),
        ["a good clip, but the verdict is fail", "video.gop failed"]
    );
    // An unexpected failure names its first reason.
    let mut decode = findings(328, &[0.0], &["decode.clean"]);
    if let Some(f) = decode.iter_mut().find(|f| f.id == "decode.clean") {
        f.detail = "2 decode errors; the last: Invalid data found".to_owned();
    }
    assert_eq!(
        problems(&good, Verdict::Fail, &decode),
        [
            "a good clip, but the verdict is fail",
            "decode.clean failed: 2 decode errors; the last: Invalid data found"
        ]
    );
    // The first frame held one tick short.
    assert_eq!(
        problems(&good, Verdict::Pass, &findings(327, &[0.0], &[])).len(),
        1
    );
    // A bad clip fails all of its must_fail, may fail its may_fail, and nothing else.
    let bars = recipe("bars");
    assert!(
        problems(
            &bars,
            Verdict::Fail,
            &findings(328, &[0.0], &["content.bars"])
        )
        .is_empty()
    );
    assert!(
        problems(
            &bars,
            Verdict::Fail,
            &findings(328, &[0.0], &["content.bars", "content.bars_lines"])
        )
        .is_empty()
    );
    assert_eq!(
        problems(
            &bars,
            Verdict::Fail,
            &findings(328, &[0.0], &["content.bars_lines"])
        ),
        ["content.bars didn't fail"]
    );
    assert_eq!(
        problems(
            &bars,
            Verdict::Fail,
            &findings(328, &[0.0], &["content.bars", "av.offset"])
        ),
        ["av.offset failed"]
    );
    // A check that couldn't run is a problem whatever else holds.
    let mut errored = findings(328, &[0.0], &["content.bars"]);
    errored.push(Finding {
        detail: "the decoder didn't start".to_owned(),
        ..finding("decode.clean", Status::Error, serde_json::Value::Null)
    });
    assert_eq!(
        problems(&bars, Verdict::Error, &errored),
        ["decode.clean couldn't run: the decoder didn't start"]
    );
    // av50 reads +50 ± 1 ms on every track it measures.
    let av50 = recipe("av50");
    assert!(
        problems(
            &av50,
            Verdict::Fail,
            &findings(328, &[49.98, 50.4], &["av.offset"])
        )
        .is_empty()
    );
    assert_eq!(
        problems(
            &av50,
            Verdict::Fail,
            &findings(328, &[49.98, 51.5], &["av.offset"])
        ),
        ["av.offset reads +51.50 ms; want +50 ± 1 ms"]
    );
    assert_eq!(
        problems(&av50, Verdict::Fail, &findings(328, &[], &["av.offset"])),
        ["av.offset measured no track"]
    );
    // bframes needn't hold 328 ticks.
    let bframes = recipe("bframes");
    assert!(
        problems(
            &bframes,
            Verdict::Fail,
            &findings(0, &[0.0], &["video.no_reorder", "video.cfr"])
        )
        .is_empty()
    );
}

#[test]
fn the_pc_calibrates_and_manifests_round_trip() {
    assert_eq!(calibrated_limit(0.0), 4.0);
    assert_eq!(calibrated_limit(1.9), 4.0);
    assert_eq!(calibrated_limit(3.0), 6.0);
    // Never above the ceiling, whatever the good clips read, and the words say the same numbers.
    assert_eq!(calibrated_limit(4.0), LINES_CEILING_CODES);
    assert_eq!(calibrated_limit(14.7), LINES_CEILING_CODES);
    let words = format!("at least {LINES_FLOOR_CODES} and at most {LINES_CEILING_CODES} codes");
    assert!(CALIBRATION.contains(&words), "{CALIBRATION}");
    let manifest = Manifest {
        kairo_corpus: VERSION,
        pattern: 1,
        encoder: "ipcm".to_owned(),
        ffmpeg: "8.0.1".to_owned(),
        finishing: Vec::new(),
        presets: all_presets(),
        calibration: [(
            CALIBRATED.to_owned(),
            Calibration {
                limit_codes: Some(4.0),
                source: "fixed".to_owned(),
            },
        )]
        .into(),
        adapter: None,
        clips: recipes(Encoder::Ipcm)
            .iter()
            .map(|r| r.entry(Encoder::Ipcm))
            .collect(),
        missing: Vec::new(),
    };
    let text = serde_json::to_string(&manifest).unwrap();
    assert!(
        text.starts_with(r#"{"kairo_corpus":1,"pattern":1,"encoder":"ipcm""#),
        "{text}"
    );
    assert!(text.contains(r#"{"file":"good-1080p60.mp4","expect":"pass","profile":"test""#));
    assert!(text.contains(r#""file":"drop1.mp4","profile":"test","defect":"drop@150","must_fail":["cadence.drops_dups"]"#));
    assert_eq!(serde_json::from_str::<Manifest>(&text).unwrap(), manifest);
    assert!(serde_json::from_str::<Manifest>(&text.replace("\"pattern\"", "\"patern\"")).is_err());
}

/// Opt-in: CI's lossless corpus (README §9's W tier) built with Homebrew's FFmpeg and judged
/// through the CLI decoder: every clip behaves.
#[cfg(feature = "dev-tools")]
#[test]
#[ignore = "needs KAIRO_FFMPEG"]
fn the_ci_corpus_builds_and_behaves() {
    let ffmpeg = std::path::PathBuf::from(
        std::env::var_os("KAIRO_FFMPEG")
            .expect("set KAIRO_FFMPEG to an FFmpeg to spawn, e.g. /opt/homebrew/bin/ffmpeg"),
    );
    let root = std::env::temp_dir().join(format!("kairo-verify-corpus-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let dir = root.join("ipcm");
    let build = build::Build {
        encoder: Encoder::Ipcm,
        ffmpeg: &ffmpeg,
        hw_index: None,
        hw_device: None,
        presets: &Preset::ALL,
        finishing: false,
        out: &dir,
    };
    let mut lines = Vec::new();
    let manifest = build.run(&mut |line| lines.push(line.to_owned())).unwrap();
    assert_eq!(manifest.clips.len(), recipes(Encoder::Ipcm).len());
    // Only clips, expect files, logs and the manifest stay.
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            name == "logs"
                || name == MANIFEST
                || name.ends_with(".mp4")
                || name.ends_with(".expect.json"),
            "{name}"
        );
        assert!(!name.starts_with("v-") && !name.starts_with("a-"), "{name}");
    }
    let decoder = |clip: &std::path::Path| -> Box<dyn crate::decode::Decoder> {
        Box::new(crate::decode::cli::Cli::new(&ffmpeg, clip))
    };
    // With KAIRO_FFPROBE, ffprobe reads every clip as the parser does.
    let ffprobe = std::env::var_os("KAIRO_FFPROBE").map(std::path::PathBuf::from);
    let check = check::Check {
        dir: &dir,
        decoder: &decoder,
        ffprobe: ffprobe.as_deref(),
    };
    let report = check.run(&mut |line| lines.push(line.to_owned())).unwrap();
    assert!(report.pass && report.complete, "{}", report.to_text());
    if let Some(f) = &report.ffprobe {
        assert_eq!(f.agree, report.clips.len(), "{}", report.to_text());
    }
    assert!(dir.join(REPORT).exists());
    // A second build can't reuse the folder.
    assert_eq!(build.run(&mut |_| {}).map_err(|e| e.code), Err(2));
    // Two bad clips swapped: each is refused as not the clip the build made, and the earlier
    // judgement is gone (PR 5c's review).
    let (drop1, dup1) = (dir.join("drop1.mp4"), dir.join("dup1.mp4"));
    std::fs::rename(&drop1, dir.join("x.mp4")).unwrap();
    std::fs::rename(&dup1, &drop1).unwrap();
    std::fs::rename(dir.join("x.mp4"), &dup1).unwrap();
    let refused = check.run(&mut |_| {}).map_err(|e| (e.code, e.message));
    assert!(
        matches!(&refused, Err((3, m)) if m.contains("drop1.mp4 isn't the clip corpus build made")),
        "{refused:?}"
    );
    assert!(!dir.join(REPORT).exists());
    // A clip and its manifest entry left out: refused too.
    std::fs::rename(&drop1, dir.join("x.mp4")).unwrap();
    std::fs::rename(&dup1, &drop1).unwrap();
    std::fs::rename(dir.join("x.mp4"), &dup1).unwrap();
    let mut short = manifest.clone();
    short.clips.retain(|e| e.file != "judder.mp4");
    std::fs::write(dir.join(MANIFEST), serde_json::to_string(&short).unwrap()).unwrap();
    let refused = check.run(&mut |_| {}).map_err(|e| (e.code, e.message));
    assert!(
        matches!(&refused, Err((3, m)) if m.contains("judder.mp4: missing from the manifest")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_manifest_must_hold_this_builds_recipes() {
    // PR 5c's review: the judge took every rule from the manifest, so a corpus with a clip left
    // out, added or loosened passed.
    let manifest = |encoder: Encoder| Manifest {
        kairo_corpus: VERSION,
        pattern: 1,
        encoder: encoder.to_string(),
        ffmpeg: "8.0.1".to_owned(),
        finishing: Vec::new(),
        presets: all_presets(),
        adapter: None,
        calibration: BTreeMap::new(),
        clips: recipes(encoder).iter().map(|r| r.entry(encoder)).collect(),
        missing: Vec::new(),
    };
    let good = manifest(Encoder::Ipcm);
    let (encoder, entries) = expected(&good).unwrap();
    assert_eq!(encoder, Encoder::Ipcm);
    assert_eq!(entries.len(), recipes(Encoder::Ipcm).len());
    let refused = |change: &dyn Fn(&mut Manifest), says: &str| {
        let mut m = manifest(Encoder::Ipcm);
        change(&mut m);
        let error = expected(&m).unwrap_err();
        assert!(error.contains(says), "{error}");
    };
    refused(
        &|m| m.clips.clear(),
        "good-1080p60.mp4: missing from the manifest",
    );
    refused(
        &|m| m.clips.retain(|e| e.file != "judder.mp4"),
        "judder.mp4: missing from the manifest",
    );
    refused(
        &|m| m.clips[3].must_fail.clear(),
        "drop1.mp4: its manifest entry isn't this build's recipe",
    );
    refused(
        &|m| m.clips[6].av_offset_ms = None,
        "av50.mp4: its manifest entry isn't this build's recipe",
    );
    refused(
        &|m| m.clips[0].hold_ticks = None,
        "isn't this build's recipe",
    );
    refused(
        &|m| m.clips.push(m.clips[1].clone()),
        "good-1440p60.mp4: listed twice",
    );
    refused(
        &|m| {
            let mut extra = m.clips[1].clone();
            extra.file = "extra.mp4".to_owned();
            m.clips.push(extra);
        },
        "extra.mp4: not a clip of this corpus",
    );
    refused(&|m| m.pattern = 2, "pattern 2");
    refused(&|m| m.encoder = "libx264".to_owned(), "an unknown encoder");
    // Only the PC's bframes may be missing; then the Mac's clip stands in, by its rules.
    let mut pc = manifest(Encoder::Amf);
    pc.clips.retain(|e| e.file != "bframes.mp4");
    pc.missing.push(Missing {
        file: "bframes.mp4".to_owned(),
        why: "no B-frames".to_owned(),
    });
    let (_, entries) = expected(&pc).unwrap();
    assert!(entries.iter().any(|e| e.file == "bframes.mp4"));
    let mut mac = manifest(Encoder::VideoToolbox);
    mac.clips.retain(|e| e.file != "bframes.mp4");
    mac.missing = pc.missing.clone();
    assert!(expected(&mac).unwrap_err().contains("bframes.mp4: missing"));
    // Every clip of a manifest is its encoder's: one that names another, as `bframes` on
    // `h264_mf` once did, doesn't read.
    let amf = serde_json::to_string(&manifest(Encoder::Amf)).unwrap();
    assert!(serde_json::from_str::<Manifest>(&amf).is_ok());
    let mixed = amf.replace(
        r#"{"file":"bframes.mp4","#,
        r#"{"file":"bframes.mp4","encoder":"h264_mf","#,
    );
    let refused = serde_json::from_str::<Manifest>(&mixed).unwrap_err();
    assert!(refused.to_string().contains("encoder"), "{refused}");
}

#[cfg(feature = "dev-tools")]
#[test]
fn a_failed_session_stops_the_build_whichever_video_it_was_for() {
    use super::build::{BuildError, run_sessions};

    let videos = [Video::Good, Video::Bframes, Video::Gop2s];
    // The sessions of `videos` in turn, the one of `failing` ending with FFmpeg's error, and the
    // `bframes` file holding B-frames or not: which ran, and what came of them.
    let run = |encoder, failing: Option<Video>, b_frames: bool| {
        let mut ran = Vec::new();
        let result = run_sessions(
            encoder,
            &videos,
            &mut |video| {
                ran.push(video);
                if Some(video) == failing {
                    return Err(BuildError {
                        code: 3,
                        message: format!("{}: FFmpeg ended with exit code: 1", video.file()),
                    });
                }
                Ok(Some("abcd:1234".to_owned()))
            },
            &|| Ok(b_frames),
        );
        (ran, result)
    };
    // AMF crashing on `bframes` isn't a card without B-frames: no session follows it.
    for (i, &failing) in videos.iter().enumerate() {
        let (ran, result) = run(Encoder::Amf, Some(failing), true);
        assert_eq!(ran, videos[..=i]);
        let error = result.unwrap_err();
        assert_eq!(error.code, 3);
        assert!(error.message.starts_with(&failing.file()), "{error}");
    }
    let (ran, result) = run(Encoder::Amf, None, true);
    assert_eq!(ran, videos);
    assert_eq!(result, Ok((Some("abcd:1234".to_owned()), Vec::new())));
    // A session that succeeds without them: the clip is missing, and the rest is still made.
    let (ran, result) = run(Encoder::Amf, None, false);
    assert_eq!(ran, videos);
    let (adapter, missing) = result.unwrap();
    assert_eq!(adapter.as_deref(), Some("abcd:1234"));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].file, "bframes.mp4");
    assert!(
        missing[0].why.starts_with("this card makes no B-frames"),
        "{}",
        missing[0].why
    );
    // The Mac's clip is the one the PC borrows: without it there is no Mac corpus.
    let (ran, result) = run(Encoder::VideoToolbox, None, false);
    assert_eq!(ran, videos[..2]);
    assert_eq!(result.map_err(|e| e.code), Err(3));
}

#[test]
fn hashes_and_drop_counts_tell_clips_apart() {
    // FNV-1a 64's own test vectors.
    assert_eq!(fnv1a64(&mut &b""[..]).unwrap(), "cbf29ce484222325");
    assert_eq!(fnv1a64(&mut &b"a"[..]).unwrap(), "af63dc4c8601ec8c");
    assert_eq!(fnv1a64(&mut &b"foobar"[..]).unwrap(), "85944171f73967e8");
    // drop1 must count one skip and no repeat; a duplicated frame in its place doesn't pass.
    let entry = |name: &str| {
        recipes(Encoder::VideoToolbox)
            .into_iter()
            .find(|r| r.name == name)
            .unwrap()
            .entry(Encoder::VideoToolbox)
    };
    let counted = |skipped: u64, repeats: u64| {
        let mut checks = findings(328, &[0.0], &["cadence.drops_dups"]);
        if let Some(f) = checks.iter_mut().find(|f| f.id == "cadence.drops_dups") {
            f.value = json!({"skipped": skipped, "repeats": repeats});
        }
        checks
    };
    let drop1 = entry("drop1");
    assert!(
        judge(&drop1, Verdict::Fail, &counted(1, 0))
            .problems
            .is_empty()
    );
    assert_eq!(
        judge(&drop1, Verdict::Fail, &counted(0, 1)).problems,
        ["cadence.drops_dups counts Some(0) skipped and Some(1) repeated; want 1 and 0"]
    );
    let dup1 = entry("dup1");
    assert!(
        judge(&dup1, Verdict::Fail, &counted(0, 1))
            .problems
            .is_empty()
    );
    assert_eq!(
        judge(&dup1, Verdict::Fail, &counted(2, 1)).problems.len(),
        1
    );
}

#[test]
fn presets_choose_the_clips() {
    assert_eq!(
        parse_presets("1440p60,1080p60"),
        Ok(vec![Preset::P1080, Preset::P1440])
    );
    assert_eq!(parse_presets("1440p60"), Ok(vec![Preset::P1440]));
    for bad in [
        "",
        "720p60",
        "1080p60,",
        "1080p60,1080p60",
        "1080P60",
        " 1080p60",
    ] {
        assert!(parse_presets(bad).is_err(), "{bad:?}");
    }
    for encoder in [Encoder::Amf, Encoder::VideoToolbox, Encoder::Ipcm] {
        let all: Vec<&str> = recipes(encoder).iter().map(|r| r.name).collect();
        let names = |presets: &[Preset]| -> Vec<&str> {
            recipes_for(encoder, presets)
                .iter()
                .map(|r| r.name)
                .collect()
        };
        assert_eq!(names(&Preset::ALL), all, "{encoder}");
        // 1440p60 is High's good clip alone; 1080p60 is every other clip, all made from
        // good-1080p60's recipe.
        assert_eq!(names(&[Preset::P1440]), ["good-1440p60"], "{encoder}");
        let p1080 = names(&[Preset::P1080]);
        assert_eq!(p1080.len(), all.len() - 1, "{encoder}");
        assert!(!p1080.contains(&"good-1440p60"));
        assert_eq!(p1080[..2], ["good-1080p60", "good-hdr-1080p60"]);
    }
    // What a preset takes, encoder sessions, clips and good clips: kairo-harness's
    // corpus::budget holds these numbers, so change both together.
    let takes = |presets: &[Preset]| {
        let recipes = recipes_for(Encoder::Amf, presets);
        let mut videos: Vec<String> = recipes.iter().map(|r| r.video().name()).collect();
        videos.sort();
        videos.dedup();
        let good = recipes.iter().filter(|r| r.must_fail.is_empty()).count();
        (videos.len(), recipes.len(), good)
    };
    assert_eq!(takes(&[Preset::P1080]), (12, 27, 2));
    assert_eq!(takes(&[Preset::P1440]), (1, 1, 1));
}

#[test]
fn a_manifest_says_its_presets() {
    let manifest = |presets: Vec<Preset>| Manifest {
        kairo_corpus: VERSION,
        pattern: 1,
        encoder: "h264_amf".to_owned(),
        ffmpeg: "n9.0.2-17-g2a571b6068".to_owned(),
        finishing: Vec::new(),
        presets: presets.clone(),
        adapter: None,
        calibration: BTreeMap::new(),
        clips: recipes_for(Encoder::Amf, &presets)
            .iter()
            .map(|r| r.entry(Encoder::Amf))
            .collect(),
        missing: Vec::new(),
    };
    let high = manifest(vec![Preset::P1440]);
    let text = serde_json::to_string(&high).unwrap();
    assert!(
        text.contains(r#""finishing":[],"presets":["1440p60"],"#),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Manifest>(&text).unwrap(), high);
    let (_, entries) = expected(&high).unwrap();
    assert_eq!(
        entries.iter().map(|e| e.file.as_str()).collect::<Vec<_>>(),
        ["good-1440p60.mp4"]
    );
    // A manifest from before the field holds both presets, as every corpus did.
    let both = manifest(all_presets());
    let old = serde_json::to_string(&both)
        .unwrap()
        .replace(r#""presets":["1080p60","1440p60"],"#, "");
    assert_eq!(serde_json::from_str::<Manifest>(&old).unwrap(), both);
    assert_eq!(
        expected(&both).unwrap().1.len(),
        recipes(Encoder::Amf).len()
    );
    // A clip of another preset, no preset, or one twice: refused.
    let mut extra = manifest(vec![Preset::P1440]);
    extra.clips.push(
        recipes(Encoder::Amf)
            .into_iter()
            .find(|r| r.name == "drop1")
            .unwrap()
            .entry(Encoder::Amf),
    );
    assert!(
        expected(&extra)
            .unwrap_err()
            .contains("drop1.mp4: not a clip of this corpus")
    );
    let mut none = manifest(vec![Preset::P1440]);
    none.presets.clear();
    assert!(expected(&none).unwrap_err().starts_with("presets"));
    let mut twice = manifest(vec![Preset::P1440]);
    twice.presets.push(Preset::P1440);
    assert!(expected(&twice).unwrap_err().starts_with("presets"));
    // 1080p60 alone leaves good-1440p60 out and is still whole.
    let p1080 = manifest(vec![Preset::P1080]);
    let (_, entries) = expected(&p1080).unwrap();
    assert!(entries.iter().all(|e| e.file != "good-1440p60.mp4"));
    assert_eq!(entries.len(), recipes(Encoder::Amf).len() - 1);
}

#[cfg(feature = "dev-tools")]
#[test]
fn each_encoder_session_has_its_own_log() {
    use super::build::encode_log_name;
    // The names kairo-harness corpus reads AMF's sessions back from.
    assert_eq!(
        encode_log_name(Video::Good, Encoder::Amf),
        "logs/good-h264_amf.log"
    );
    assert_eq!(
        encode_log_name(Video::High, Encoder::Amf),
        "logs/high-h264_amf.log"
    );
    assert_eq!(
        encode_log_name(Video::Hdr(Curve::Natural), Encoder::Amf),
        "logs/hdr-natural-h264_amf.log"
    );
    assert_eq!(
        encode_log_name(Video::Bframes, Encoder::Amf),
        "logs/bframes-h264_amf.log"
    );
}

#[cfg(feature = "dev-tools")]
#[test]
fn the_report_names_each_clips_encoder_and_session() {
    let entry = |name: &str| {
        recipes(Encoder::Amf)
            .into_iter()
            .find(|r| r.name == name)
            .unwrap()
            .entry(Encoder::Amf)
    };
    let judged = |name: &str, copied| {
        let entry = entry(name);
        let report = synthetic_report(&entry.file, 48.0, None, Value::Null);
        let judged = check::judged(Encoder::Amf, &entry, copied, &report);
        assert_eq!(
            (judged.file.as_str(), judged.copied_in),
            (entry.file.as_str(), copied)
        );
        (judged.encoder, judged.session_log)
    };
    // A clip with its own video, one muxed from the good clip's with other sound, a box edit of
    // the good clip, and two whose names aren't their video's.
    for (name, log) in [
        ("bframes", "logs/bframes-h264_amf.log"),
        ("av50", "logs/good-h264_amf.log"),
        ("colr", "logs/good-h264_amf.log"),
        ("bars", "logs/corrupt-bars-h264_amf.log"),
        ("curve-swap", "logs/hdr-match-h264_amf.log"),
    ] {
        assert_eq!(
            judged(name, false),
            ("h264_amf".to_owned(), Some(log.to_owned())),
            "{name}"
        );
    }
    // The Mac's clip, copied in: VideoToolbox made it, and its log stayed on the Mac.
    assert_eq!(
        judged("bframes", true),
        ("h264_videotoolbox".to_owned(), None)
    );
}

/// A report of a clip `file` whose bars measured `bars_min_db`, its line error `line_codes`,
/// and its SPS fields `sps`.
#[cfg(feature = "dev-tools")]
fn synthetic_report(file: &str, bars_min_db: f64, line_codes: Option<f64>, sps: Value) -> Report {
    let mut checks = vec![
        finding("content.bars", Status::Pass, json!({"min_db": bars_min_db})),
        finding(
            "video.params",
            Status::Pass,
            json!({"profile": 100, "sps": sps}),
        ),
    ];
    if let Some(codes) = line_codes {
        checks.push(finding(
            "content.bars_lines",
            Status::Pass,
            json!({"max_codes": codes}),
        ));
    }
    Report {
        kairo_verify: 1,
        tool: "test",
        pattern: Some(1),
        profile: "test",
        gate: None,
        verdict: Verdict::Pass,
        error: None,
        file: crate::report::FileInfo {
            name: file.to_owned(),
            bytes: 0,
        },
        decoder: crate::report::Decoder {
            kind: "synthetic",
            ffmpeg: None,
        },
        summary: crate::report::Summary::default(),
        checks,
        timings_ms: crate::report::Timings::default(),
    }
}

/// Checks clips as `check_in_order` asks, recording each call and line, every clip reporting
/// the line error `codes` gives it, and failing above the limit it is checked with.
#[cfg(feature = "dev-tools")]
struct Recorder {
    codes: BTreeMap<&'static str, f64>,
    calls: Vec<(String, Option<f64>)>,
    lines: Vec<String>,
    fail_on: Option<&'static str>,
}

#[cfg(feature = "dev-tools")]
impl check::Checker for Recorder {
    fn check(&mut self, entry: &Entry, limit: Option<f64>) -> Result<Report, check::CheckError> {
        self.calls.push((entry.file.clone(), limit));
        if self.fail_on == Some(entry.file.as_str()) {
            return Err(check::CheckError {
                code: 3,
                message: format!("{}: the decoder stopped", entry.file),
            });
        }
        let codes = self.codes.get(entry.file.as_str()).copied();
        let mut report = synthetic_report(&entry.file, 48.0, codes, Value::Null);
        if codes.is_some_and(|c| c > limit.unwrap_or(LINES_FLOOR_CODES)) {
            report.verdict = Verdict::Fail;
            if let Some(lines) = report.checks.last_mut() {
                lines.status = Status::Fail;
            }
        }
        Ok(report)
    }

    fn say(&mut self, line: &str) {
        self.lines
            .push(format!("{line} (after {} checks)", self.calls.len()));
    }
}

#[cfg(feature = "dev-tools")]
#[test]
fn the_pc_calibrates_from_its_good_clips_first() {
    // README §7.4: the good clips first, the limit 2 × their worst but at least 4 and at most 8
    // codes, the good clips again under it if it moved, then the bad clips under it.
    let entries: Vec<Entry> = recipes(Encoder::Amf)
        .iter()
        .map(|r| r.entry(Encoder::Amf))
        .collect();
    let order: Vec<&Entry> = entries.iter().collect();
    let good: Vec<String> = entries
        .iter()
        .filter(|e| e.is_good())
        .map(|e| e.file.clone())
        .collect();
    let bad: Vec<String> = entries
        .iter()
        .filter(|e| !e.is_good())
        .map(|e| e.file.clone())
        .collect();
    let recorder = |codes: &[(&'static str, f64)]| Recorder {
        codes: codes.iter().copied().collect(),
        calls: Vec::new(),
        lines: Vec::new(),
        fail_on: None,
    };
    let run =
        |calibrates: bool, r: &mut Recorder| check::check_in_order(calibrates, &order, r).unwrap();
    // AMF's worst good clip reads 3 codes: the limit is 6.
    let mut r = recorder(&[
        ("good-1080p60.mp4", 2.0),
        ("good-1440p60.mp4", 3.0),
        ("good-hdr-1080p60.mp4", 1.0),
        // A bad clip's line error never sets the limit.
        ("bars-sparse.mp4", 14.3),
    ]);
    let (reports, lines) = run(true, &mut r);
    let mut want: Vec<(String, Option<f64>)> = good.iter().map(|f| (f.clone(), None)).collect();
    want.extend(good.iter().map(|f| (f.clone(), Some(6.0))));
    want.extend(bad.iter().map(|f| (f.clone(), Some(6.0))));
    assert_eq!(r.calls, want);
    assert_eq!(
        r.lines,
        ["  line errors: worst good clip 3.00 codes, so the limit is 6.00 (after 3 checks)"]
    );
    assert_eq!(
        (lines.limit_codes, lines.worst_good_codes),
        (6.0, Some(3.0))
    );
    assert_eq!(lines.source, CALIBRATION);
    // One report per clip, the good clips' the ones checked under the new limit.
    assert_eq!(reports.len(), entries.len());
    assert_eq!(reports[0].0, "good-1080p60.mp4");
    // Clean enough that 2 × worst stays under 4: one pass, and the bad clips get 4 codes.
    let mut r = recorder(&[("good-1080p60.mp4", 1.9), ("good-1440p60.mp4", 0.5)]);
    let (_, lines) = run(true, &mut r);
    let mut want: Vec<(String, Option<f64>)> = good.iter().map(|f| (f.clone(), None)).collect();
    want.extend(bad.iter().map(|f| (f.clone(), None)));
    assert_eq!(r.calls, want);
    assert_eq!(
        (lines.limit_codes, lines.worst_good_codes),
        (4.0, Some(1.9))
    );
    // Gridlines in every session are in the good clips too: the ceiling keeps them from raising
    // the limit out of their own reach, and the good clip above it fails by its own name.
    let mut r = recorder(&[
        ("good-1080p60.mp4", 14.0),
        ("good-1440p60.mp4", 2.4),
        ("good-hdr-1080p60.mp4", 2.5),
        ("bars-sparse.mp4", 38.0),
    ]);
    let (reports, lines) = run(true, &mut r);
    assert_eq!(
        (lines.limit_codes, lines.worst_good_codes),
        (LINES_CEILING_CODES, Some(14.0))
    );
    let fails: Vec<&str> = reports
        .iter()
        .filter(|(_, report)| report.verdict == Verdict::Fail)
        .map(|(file, _)| file.as_str())
        .collect();
    assert_eq!(fails, ["good-1080p60.mp4", "bars-sparse.mp4"]);
    let good_clip = check::judged(Encoder::Amf, order[0], false, &reports[0].1);
    assert_eq!(good_clip.file, "good-1080p60.mp4");
    assert_eq!(good_clip.failed, ["content.bars_lines"]);
    assert!(!good_clip.problems.is_empty());
    // The Mac and CI corpora keep 4 codes whatever their good clips read; the worst is kept.
    let mut r = recorder(&[("good-1080p60.mp4", 3.0)]);
    let (_, lines) = run(false, &mut r);
    assert!(r.calls.iter().all(|(_, limit)| limit.is_none()));
    assert_eq!(r.calls.len(), entries.len());
    assert!(r.lines.is_empty());
    assert_eq!(
        (lines.limit_codes, lines.worst_good_codes),
        (4.0, Some(3.0))
    );
    assert!(lines.source.starts_with("fixed"));
    // No good clip measured: the floor.
    let mut r = recorder(&[]);
    let (_, lines) = run(true, &mut r);
    assert_eq!((lines.limit_codes, lines.worst_good_codes), (4.0, None));
    // A clip that can't be checked stops the run.
    let mut r = recorder(&[("good-1080p60.mp4", 3.0)]);
    r.fail_on = Some("drop1.mp4");
    let stopped = check::check_in_order(true, &order, &mut r).map(|_| ());
    assert_eq!(stopped.map_err(|e| e.code), Err(3));
    assert_eq!(r.calls.last().map(|c| c.0.as_str()), Some("drop1.mp4"));
}

#[cfg(feature = "dev-tools")]
#[test]
fn the_good_clips_evidence() {
    let entries: Vec<Entry> = recipes_for(Encoder::Amf, &Preset::ALL)
        .iter()
        .map(|r| r.entry(Encoder::Amf))
        .collect();
    let good: Vec<&Entry> = entries.iter().filter(|e| e.is_good()).collect();
    let sps = json!({"profile_idc": 100, "level_idc": 42});
    let reports = vec![
        (
            "good-1080p60.mp4".to_owned(),
            synthetic_report("good-1080p60.mp4", 47.25, Some(2.5), sps.clone()),
        ),
        (
            "good-1440p60.mp4".to_owned(),
            synthetic_report("good-1440p60.mp4", 46.5, None, Value::Null),
        ),
        (
            "drop1.mp4".to_owned(),
            synthetic_report("drop1.mp4", 12.0, Some(9.0), Value::Null),
        ),
    ];
    let e = check::evidence(&good, &reports);
    // The floor is the good clips' lowest frame; a bad clip's bars never count.
    assert_eq!(e.psnr_floor_db, Some(46.5));
    assert_eq!(
        e.good
            .iter()
            .map(|g| (g.file.as_str(), g.bars_min_db, g.line_codes))
            .collect::<Vec<_>>(),
        [
            ("good-1080p60.mp4", Some(47.25), Some(2.5)),
            ("good-1440p60.mp4", Some(46.5), None),
        ]
    );
    assert_eq!(e.good[0].sps, sps);
    assert_eq!(e.good[1].sps, Value::Null);
    let text = serde_json::to_string(&e).unwrap();
    assert!(
        text.starts_with(r#"{"psnr_floor_db":46.5,"good":[{"file":"good-1080p60.mp4","bars_min_db":47.25,"line_codes":2.5,"sps":{"#),
        "{text}"
    );
}

#[cfg(feature = "dev-tools")]
#[test]
fn the_corpus_summary_names_presets_evidence_and_ffprobe() {
    let mut cross = ffprobe::CrossCheck::failed("bframes.mp4", String::new());
    cross.error = None;
    cross.differences = vec!["stream 0: the dts of 3 of 1800 packets differs".to_owned()];
    cross.differences_total = 2;
    let agreeing = ffprobe::CrossCheck {
        file: "good-1080p60.mp4".to_owned(),
        streams: 5,
        packets: 7432,
        differences: Vec::new(),
        differences_total: 0,
        error: None,
    };
    let report = check::CorpusReport {
        kairo_corpus_report: VERSION,
        tool: "kairo-verify 0.1.0",
        encoder: "h264_amf".to_owned(),
        ffmpeg: "n9.0.2-17-g2a571b6068".to_owned(),
        presets: vec![Preset::P1080],
        decoder: "linked",
        lines: check::Lines {
            limit_codes: 6.0,
            source: CALIBRATION.to_owned(),
            worst_good_codes: Some(3.0),
        },
        complete: true,
        pass: true,
        clips: Vec::new(),
        missing: Vec::new(),
        evidence: check::Evidence {
            psnr_floor_db: Some(46.5),
            good: Vec::new(),
        },
        ffprobe: Some(check::FfprobeReport {
            version: "n9.0.2-17-g2a571b6068".to_owned(),
            agree: 1,
            clips: vec![agreeing, cross],
        }),
    };
    let text = report.to_text();
    for want in [
        "corpus h264_amf (FFmpeg n9.0.2-17-g2a571b6068, decoder linked, presets 1080p60)\n",
        "; worst good clip 3.00\n",
        "  bars: the good clips' floor 46.50 dB\n",
        "  ffprobe n9.0.2-17-g2a571b6068: 1 of 2 clips read as the parser reads them (differences are warnings)\n",
        "    bframes.mp4: stream 0: the dts of 3 of 1800 packets differs (+1 more)\n",
    ] {
        assert!(text.contains(want), "{want:?} in {text}");
    }
    assert!(!text.contains("good-1080p60.mp4:"), "{text}");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["presets"], json!(["1080p60"]));
    assert_eq!(json["ffprobe"]["clips"][0]["packets"], 7432);
    assert!(json["ffprobe"]["clips"][0].get("error").is_none());
}
