// SPDX-License-Identifier: GPL-3.0-or-later
//! `corpus check --ffprobe`'s comparison on JSON written here in ffprobe 8.0.1's shape for the
//! test kit's clip: a match, each kind of difference, and output that doesn't read; and,
//! opt-in, a real ffprobe on real clips.

#![cfg(feature = "dev-tools")]

use serde_json::{Value, json};

use super::ffprobe::{self, CrossCheck, MAX_LISTED};
use crate::Clip;
use crate::testkit::{ColrSpec, Spec};

fn clip(spec: &Spec) -> Clip {
    Clip::read(&mut spec.build().as_slice()).unwrap()
}

/// The video's decode times in the test kit's good clip: frame 1 held 584 ticks, then 256 each.
fn video_dts(k: i64) -> i64 {
    if k == 0 { 0 } else { 584 + 256 * (k - 1) }
}

/// What ffprobe prints for `Spec::good()`, written from the clip's recipe rather than read by
/// the parser: 320×180 High level 3.1, BT.709 limited, at T = 15,360, 120 frames, IDRs at
/// frames 1 and 61, track 1 enabled; Mix (enabled), Game and Mic (mono), 95 AAC packets each at
/// 48 kHz, tracks 2 to 4.
fn good_json() -> Value {
    let mut packets = Vec::new();
    for k in 0..120_i64 {
        packets.push(
            json!({"stream_index": 0, "pts": video_dts(k), "dts": video_dts(k),
                            "flags": if k % 60 == 0 { "K__" } else { "___" }}),
        );
    }
    for stream in 1..=3 {
        for k in 0..95_i64 {
            packets.push(
                json!({"stream_index": stream, "pts": 1024 * k, "dts": 1024 * k,
                                "flags": "K__"}),
            );
        }
    }
    let audio = |index: u32, title: &str, channels: u32, default: u32| {
        json!({"index": index, "codec_name": "aac", "profile": "LC", "codec_type": "audio",
               "sample_rate": "48000", "channels": channels, "id": format!("0x{:x}", index + 1),
               "time_base": "1/48000", "duration_ts": 97_280, "nb_frames": "95",
               "disposition": {"default": default}, "tags": {"handler_name": title}})
    };
    json!({"packets": packets, "streams": [
        {"index": 0, "codec_name": "h264", "profile": "High", "codec_type": "video",
         "width": 320, "height": 180, "pix_fmt": "yuv420p", "level": 31, "color_range": "tv",
         "color_space": "bt709", "color_transfer": "bt709", "color_primaries": "bt709",
         "id": "0x1", "time_base": "1/15360", "duration_ts": 31_048, "nb_frames": "120",
         "disposition": {"default": 1}, "tags": {"handler_name": "Video"}},
        audio(1, "Mix", 2, 1),
        audio(2, "Game", 2, 0),
        audio(3, "Mic", 1, 0)
    ]})
}

fn compare(json: &Value) -> CrossCheck {
    ffprobe::compare("clip.mp4", &clip(&Spec::good()), &json.to_string())
}

/// The differences found after `change` to the good JSON.
fn differences(change: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut json = good_json();
    change(&mut json);
    let checked = compare(&json);
    assert_eq!(checked.error, None);
    assert_eq!(checked.differences_total, checked.differences.len());
    checked.differences
}

/// Stream `index`'s packets in the JSON.
fn packets_of(json: &mut Value, index: u64) -> Vec<&mut Value> {
    json["packets"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|p| p["stream_index"] == index)
        .collect()
}

#[test]
fn ffprobe_reads_the_test_kits_clip_as_the_parser_does() {
    let checked = compare(&good_json());
    assert!(checked.agrees(), "{checked:?}");
    assert_eq!((checked.streams, checked.packets), (4, 120 + 3 * 95));
}

#[test]
fn a_field_ffprobe_leaves_out_is_a_difference() {
    // Every field of the good clip's streams but `index`, which finds the stream, and audio's
    // `profile`, which isn't compared.
    let good = good_json();
    for (index, stream) in good["streams"].as_array().unwrap().iter().enumerate() {
        for (field, value) in stream.as_object().unwrap() {
            let found = differences(|j| {
                j["streams"][index].as_object_mut().unwrap().remove(field);
            });
            let (field, value) = match value {
                Value::Object(inner) => {
                    let (key, value) = inner.iter().next().unwrap();
                    (format!("{field}.{key}"), value)
                }
                _ => (field.clone(), value),
            };
            let ours = value.as_str().map_or(value.to_string(), str::to_owned);
            let want = match field.as_str() {
                "index" => format!("stream {index}: not in ffprobe's list"),
                "profile" if index > 0 => {
                    assert!(found.is_empty(), "{found:?}");
                    continue;
                }
                _ => format!("stream {index}: {field} is {ours} to the parser, ffprobe gives none"),
            };
            assert_eq!(found, [want], "stream {index}, {field}");
        }
    }
}

#[test]
fn a_clips_colour_is_colrs_before_the_sps_as_ffmpeg_9_has_it() {
    let nclx = |p, t, m, full| vec![ColrSpec::Nclx(p, t, m, full, 0)];
    let bt709 = Some((1, 1, 1));
    let ntsc = ["smpte170m", "smpte170m", "smpte170m", "tv"];
    // `colr`, the VUI's codes and full range, and what they give: primaries, transfer, matrix and
    // range, "" for none.
    for (colr, codes, full_range, want) in [
        // The corpus's `colr` clip: the container wins.
        (nclx(6, 6, 6, false), bt709, false, ntsc),
        // Its three codes go together: one that is specified brings the unspecified ones along.
        (nclx(9, 2, 2, false), bt709, false, ["bt2020", "", "", "tv"]),
        // None specified: the VUI's codes, but the range is still colr's.
        (
            nclx(2, 2, 2, true),
            bt709,
            false,
            ["bt709", "bt709", "bt709", "pc"],
        ),
        // No colr: all of it from the VUI.
        (vec![], bt709, true, ["bt709", "bt709", "bt709", "pc"]),
        (vec![], None, false, ["", "", "", "tv"]),
        // No codes in the VUI: colr's.
        (
            nclx(1, 1, 1, false),
            None,
            true,
            ["bt709", "bt709", "bt709", "tv"],
        ),
    ] {
        let mut spec = Spec::good();
        spec.colr = colr;
        let vui = spec.sps.vui.as_mut().unwrap();
        (vui.colour, vui.full_range) = (codes, full_range);
        let read = clip(&spec);
        let fields = [
            "color_primaries",
            "color_transfer",
            "color_space",
            "color_range",
        ];
        let given = || {
            fields
                .into_iter()
                .zip(want)
                .filter(|(_, value)| !value.is_empty())
        };
        let mut json = good_json();
        for field in fields {
            json["streams"][0].as_object_mut().unwrap().remove(field);
        }
        for (field, value) in given() {
            json["streams"][0][field] = json!(value);
        }
        let checked = ffprobe::compare("clip.mp4", &read, &json.to_string());
        assert!(checked.agrees(), "{want:?}: {checked:#?}");
        // And each of them is compared: another value in its place is a difference.
        for (field, value) in given() {
            let mut json = json.clone();
            json["streams"][0][field] = json!("other");
            let checked = ffprobe::compare("clip.mp4", &read, &json.to_string());
            let told = format!("stream 0: {field} is {value} to the parser, other to ffprobe");
            assert_eq!(checked.differences, [told], "{want:?}");
        }
    }
}

#[test]
fn each_stream_field_that_differs_is_named() {
    for (stream, field, value, want) in [
        (
            0,
            "width",
            json!(1920),
            "stream 0: width is 320 to the parser, 1920 to ffprobe",
        ),
        (
            0,
            "level",
            json!(40),
            "stream 0: level is 31 to the parser, 40 to ffprobe",
        ),
        (
            0,
            "profile",
            json!("Main"),
            "stream 0: profile is High to the parser, Main to ffprobe",
        ),
        (
            0,
            "pix_fmt",
            json!("yuv422p"),
            "stream 0: pix_fmt is yuv420p to the parser, yuv422p to ffprobe",
        ),
        (
            0,
            "color_primaries",
            json!("smpte170m"),
            "stream 0: color_primaries is bt709 to the parser, smpte170m to ffprobe",
        ),
        (
            0,
            "color_range",
            json!("pc"),
            "stream 0: color_range is tv to the parser, pc to ffprobe",
        ),
        (
            0,
            "time_base",
            json!("1/90000"),
            "stream 0: time_base is 1/15360 to the parser, 1/90000 to ffprobe",
        ),
        (
            0,
            "duration_ts",
            json!(31_049),
            "stream 0: duration_ts is 31048 to the parser, 31049 to ffprobe",
        ),
        (
            0,
            "codec_name",
            json!("hevc"),
            "stream 0: codec_name is h264 to the parser, hevc to ffprobe",
        ),
        (
            1,
            "nb_frames",
            json!("96"),
            "stream 1: nb_frames is 95 to the parser, 96 to ffprobe",
        ),
        (
            1,
            "id",
            json!("0x7"),
            "stream 1: id is 0x2 to the parser, 0x7 to ffprobe",
        ),
        (
            2,
            "sample_rate",
            json!("44100"),
            "stream 2: sample_rate is 48000 to the parser, 44100 to ffprobe",
        ),
        (
            3,
            "channels",
            json!(2),
            "stream 3: channels is 1 to the parser, 2 to ffprobe",
        ),
        (
            3,
            "codec_type",
            json!("video"),
            "stream 3: codec_type is audio to the parser, video to ffprobe",
        ),
    ] {
        let found = differences(|j| j["streams"][stream][field] = value.clone());
        assert_eq!(found, [want], "{field}");
    }
    let found = differences(|j| j["streams"][2]["disposition"]["default"] = json!(1));
    assert_eq!(
        found,
        ["stream 2: disposition.default is 0 to the parser, 1 to ffprobe"]
    );
    let found = differences(|j| j["streams"][2]["tags"]["handler_name"] = json!("Voice chat"));
    assert_eq!(
        found,
        ["stream 2: tags.handler_name is Game to the parser, Voice chat to ffprobe"]
    );
}

#[test]
fn streams_and_packets_that_differ_are_named() {
    // A stream left out.
    let found = differences(|j| {
        j["streams"].as_array_mut().unwrap().pop();
        j["packets"]
            .as_array_mut()
            .unwrap()
            .retain(|p| p["stream_index"] != 3);
    });
    assert_eq!(
        found,
        [
            "ffprobe lists 3 streams, the parser 4 tracks",
            "stream 3: not in ffprobe's list"
        ]
    );
    // A packet short: the rest still compared.
    let found = differences(|j| {
        let packets = j["packets"].as_array_mut().unwrap();
        let last = packets
            .iter()
            .rposition(|p| p["stream_index"] == 0)
            .unwrap();
        packets.remove(last);
    });
    assert_eq!(
        found,
        ["stream 0: ffprobe lists 119 packets, the parser 120"]
    );
    // A pts, a dts and a key flag, each counted over the stream with the first named.
    let found = differences(|j| {
        let mut video = packets_of(j, 0);
        video[5]["pts"] = json!(video_dts(5) + 1);
        video[7]["pts"] = json!(video_dts(7) + 1);
        video[9]["dts"] = json!(0);
        video[60]["flags"] = json!("___");
    });
    assert_eq!(
        found,
        [
            "stream 0: the pts of 2 of 120 packets differs, first packet 5: the parser's 1608, ffprobe's 1609",
            "stream 0: the dts of 1 of 120 packets differs, first packet 9: the parser's 2632, ffprobe's 0",
            "stream 0: the key flag of 1 of 120 packets differs, first packet 60: the parser's true, ffprobe's false",
        ]
    );
    // A packet without its timestamps.
    let found = differences(|j| {
        let mut mix = packets_of(j, 1);
        mix[3].as_object_mut().unwrap().remove("pts");
    });
    assert_eq!(
        found,
        [
            "stream 1: the pts of 1 of 95 packets differs, first packet 3: the parser's 3072, ffprobe's none"
        ]
    );
    // Packets the parser has no stream for, or with none at all.
    let found = differences(|j| {
        let packets = j["packets"].as_array_mut().unwrap();
        packets.push(json!({"stream_index": 7, "pts": 0, "dts": 0, "flags": "K__"}));
        packets.push(json!({"pts": 0, "dts": 0, "flags": "K__"}));
    });
    assert_eq!(
        found,
        [
            "ffprobe lists a packet without a stream",
            "ffprobe lists packets of stream 7, which the parser hasn't"
        ]
    );
}

#[test]
fn ffmpeg_shifts_dts_by_the_most_negative_composition_offset() {
    // B-frames written with negative composition offsets (movflags negative_cts_offsets): FFmpeg
    // moves the stream's dts down by the largest negative offset, so no pts precedes its dts.
    let mut read = clip(&Spec::good());
    let video = &mut read.movie.as_mut().unwrap().tracks[0];
    video.ctts = Some(vec![(1, 512), (1, -256), (118, 0)]);
    let offsets = |k: i64| match k {
        0 => 512,
        1 => -256,
        _ => 0,
    };
    let mut json = good_json();
    for (k, packet) in packets_of(&mut json, 0).into_iter().enumerate() {
        let k = k as i64;
        packet["pts"] = json!(video_dts(k) + offsets(k));
        packet["dts"] = json!(video_dts(k) - 256);
    }
    let checked = ffprobe::compare("bframes.mp4", &read, &json.to_string());
    assert!(checked.agrees(), "{checked:?}");
    // Without the shift every dts differs, which the message says.
    for packet in packets_of(&mut json, 0) {
        let dts = packet["dts"].as_i64().unwrap();
        packet["dts"] = json!(dts + 256);
    }
    let checked = ffprobe::compare("bframes.mp4", &read, &json.to_string());
    assert_eq!(
        checked.differences,
        [
            "stream 0: the dts of 120 of 120 packets differs, first packet 0: the parser's -256 (after the 256-tick shift), ffprobe's 0"
        ]
    );
}

#[test]
fn the_list_stops_at_twenty_but_counts_on() {
    let checked = compare(&{
        let mut json = good_json();
        for stream in 1..=3 {
            let s = &mut json["streams"][stream];
            for (field, value) in [
                ("sample_rate", json!("44100")),
                ("channels", json!(6)),
                ("time_base", json!("1/44100")),
                ("nb_frames", json!("1")),
                ("duration_ts", json!(1)),
                ("id", json!("0x9")),
                ("codec_name", json!("mp3")),
                ("codec_type", json!("data")),
            ] {
                s[field] = value;
            }
        }
        json["streams"][0]["width"] = json!(1);
        json
    });
    assert_eq!(checked.differences_total, 25);
    assert_eq!(checked.differences.len(), MAX_LISTED);
    assert!(!checked.agrees());
}

#[test]
fn output_that_doesnt_read_is_reported_not_compared() {
    let read = clip(&Spec::good());
    for (output, says) in [
        ("", "ffprobe's output isn't JSON"),
        ("{\"streams\": [", "ffprobe's output isn't JSON"),
        (
            "{\"streams\": []}",
            "ffprobe's JSON lists no streams or packets",
        ),
        ("[1, 2]", "ffprobe's JSON lists no streams or packets"),
    ] {
        let checked = ffprobe::compare("clip.mp4", &read, output);
        let error = checked.error.clone().unwrap_or_default();
        assert!(error.starts_with(says), "{output:?}: {error}");
        assert!(!checked.agrees());
        assert_eq!(checked.differences_total, 0);
        assert_eq!(checked.file, "clip.mp4");
    }
    let failed = CrossCheck::failed("clip.mp4", "ffprobe ended with exit status: 1".to_owned());
    let json = serde_json::to_value(&failed).unwrap();
    assert_eq!(json["error"], "ffprobe ended with exit status: 1");
}

#[test]
fn ffprobe_is_asked_for_the_file_alone() {
    assert_eq!(
        ffprobe::args("take:2.mp4").join(" "),
        format!(
            "-v error -hide_banner -protocol_whitelist file -ignore_editlist 1 -show_entries {} -of json file:take:2.mp4",
            ffprobe::ENTRIES
        )
    );
    // No section that names a folder: format holds the file's path.
    assert!(!ffprobe::ENTRIES.contains("format"));
    assert_eq!(
        ffprobe::parse_version("ffprobe version n9.0.2-17-g2a571b6068 Copyright (c) 2007-2025"),
        Some("n9.0.2-17-g2a571b6068".to_owned())
    );
    assert_eq!(ffprobe::parse_version("ffmpeg version 8.0.1"), None);
    // ffprobe's messages keep no path.
    let line = ffprobe::sanitize(
        "file:/Users/someone/corpus/x.mp4: Invalid data found in C:\\kairo\\logs\\x.mp4",
        &[],
    );
    assert_eq!(line, "… Invalid data found in …");
}

/// Opt-in: a real ffprobe (`KAIRO_FFPROBE`) reads every clip in `KAIRO_CLIPS`, a folder, as the
/// parser does. On the Mac: FFmpeg 9's ffprobe on the VideoToolbox corpus, which holds B-frames,
/// an edit list, moov last, a second default track and a `colr` the VUI contradicts, whose colour
/// an older ffprobe such as 8.0.1 reads differently.
#[test]
#[ignore = "needs KAIRO_FFPROBE and KAIRO_CLIPS"]
fn a_real_ffprobe_reads_real_clips_as_the_parser_does() {
    let ffprobe = std::path::PathBuf::from(
        std::env::var_os("KAIRO_FFPROBE").expect("set KAIRO_FFPROBE to an ffprobe to spawn"),
    );
    let folder = std::path::PathBuf::from(
        std::env::var_os("KAIRO_CLIPS").expect("set KAIRO_CLIPS to a folder of clips"),
    );
    let mut names: Vec<std::path::PathBuf> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "mp4"))
        .collect();
    names.sort();
    assert!(!names.is_empty());
    let mut disagree = Vec::new();
    for path in &names {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let read = Clip::read(&mut std::fs::File::open(path).unwrap()).unwrap();
        let json = ffprobe::probe(&ffprobe, path).unwrap();
        let checked = ffprobe::compare(&name, &read, &json);
        if !checked.agrees() {
            disagree.push(checked);
        }
    }
    assert!(disagree.is_empty(), "{disagree:#?}");
}
