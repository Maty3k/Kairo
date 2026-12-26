// SPDX-License-Identifier: GPL-3.0-or-later
//! The SPS as fields (docs/research/16-verify-testbed/README.md §7.4): `h264::sps_syntax` reads
//! every element, the test kit's writer rebuilds the unit from them bit for bit, and the fields
//! survive JSON, so an encoder's SPS reported by the PC corpus becomes a parser test vector
//! without its bytes leaving the PC (M1:74, M1:195). `video.params` reports them.

use crate::expect::Expect;
use crate::h264::{
    self, BitstreamRestriction, ChromaSyntax, CpbSyntax, HrdSyntax, PocCycle, SpsSyntax,
    TimingSyntax, VideoSignal, VuiSyntax,
};
use crate::profile::{Plan, Profile};
use crate::testkit::{self, Spec, SpsSpec, VuiSpec};

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// Bytes to fields and back, through JSON as a report carries them; the checks' own reader
/// agrees with the rebuilt unit.
fn round_trip(nal: &[u8]) -> SpsSyntax {
    let syntax = h264::sps_syntax(nal).unwrap_or_else(|| panic!("{nal:02x?}"));
    let json = serde_json::to_string(&syntax).unwrap();
    let carried: SpsSyntax = serde_json::from_str(&json).unwrap();
    assert_eq!(carried, syntax);
    let rebuilt = testkit::sps_from_syntax(&carried);
    assert_eq!(rebuilt, nal, "{syntax:?}");
    assert_eq!(h264::parse_sps(&rebuilt), h264::parse_sps(nal));
    syntax
}

#[test]
fn videotoolboxs_sps_as_fields() {
    // README §9's golden vector: 720p from VideoToolbox, VUI 2/2/1, NAL header 0x27.
    let s = round_trip(&hex("2764001fac56805005ba6a04040204"));
    assert_eq!(
        (
            s.nal_ref_idc,
            s.profile_idc,
            s.constraint_flags,
            s.level_idc
        ),
        (1, 100, 0, 31)
    );
    let chroma = s.chroma.as_ref().unwrap();
    assert_eq!(
        (
            chroma.chroma_format_idc,
            chroma.bit_depth_luma_minus8,
            chroma.scaling_lists.is_some()
        ),
        (1, 0, false)
    );
    // log2_max_frame_num 5 and log2_max_pic_order_cnt_lsb 6, as parse_sps reads them.
    assert_eq!(
        (
            s.log2_max_frame_num_minus4,
            s.pic_order_cnt_type,
            s.log2_max_pic_order_cnt_lsb_minus4
        ),
        (1, 0, Some(2))
    );
    // 1280×720: 80 macroblocks by 45, no cropping.
    assert_eq!(
        (
            s.pic_width_in_mbs_minus1,
            s.pic_height_in_map_units_minus1,
            s.frame_crop
        ),
        (79, 44, None)
    );
    let vui = s.vui.as_ref().unwrap();
    assert_eq!(
        vui.video_signal.map(|v| v.colour_description),
        Some(Some([2, 2, 1]))
    );
    assert_eq!((vui.timing, vui.bitstream_restriction), (None, None));
    assert_eq!(s.trailing_zero_bytes, 0);
}

#[test]
fn every_unit_the_test_kit_writes_round_trips() {
    let full = SpsSpec {
        level: 42,
        scaling_lists: true,
        width: 1_920,
        height: 1_080,
        vui: Some(VuiSpec {
            aspect: Some((255, 4, 3)),
            full_range: true,
            colour: Some((9, 16, 9)),
            timing: Some((1, 120, true)),
            nal_hrd: true,
            reorder: Some(0),
            ..VuiSpec::default()
        }),
        ..SpsSpec::default()
    };
    let specs = [
        SpsSpec::default(),
        full,
        SpsSpec {
            frame_mbs_only: false,
            ..SpsSpec::default()
        },
        SpsSpec {
            profile: 77,
            ..SpsSpec::default()
        },
        SpsSpec {
            poc_type: 2,
            ..SpsSpec::default()
        },
        SpsSpec {
            vui: None,
            ..SpsSpec::default()
        },
        SpsSpec {
            vui: Some(VuiSpec {
                signal_type: false,
                aspect: Some((1, 0, 0)),
                ..VuiSpec::default()
            }),
            ..SpsSpec::default()
        },
        SpsSpec {
            vui: Some(VuiSpec {
                colour: None,
                reorder: Some(2),
                ..VuiSpec::default()
            }),
            ..SpsSpec::default()
        },
    ];
    for spec in &specs {
        let s = round_trip(&testkit::sps(spec));
        assert_eq!(s.profile_idc, spec.profile);
        assert_eq!(s.chroma.is_some(), spec.profile == 100);
        assert_eq!(s.vui.is_some(), spec.vui.is_some());
    }
    // 1080 rows: 68 macroblock rows, 4 chroma rows cropped at the bottom.
    let s = h264::sps_syntax(&testkit::sps(&specs[1])).unwrap();
    assert_eq!(s.frame_crop, Some([0, 0, 0, 4]));
    let vui = s.vui.unwrap();
    assert_eq!((vui.aspect_ratio_idc, vui.sar), (Some(255), Some([4, 3])));
    assert_eq!(
        vui.bitstream_restriction.map(|r| r.max_num_reorder_frames),
        Some(0)
    );
    // The test kit's HRD: one CPB, and its four lengths packed as 0x5A5A5.
    assert_eq!(
        vui.nal_hrd.map(|h| (h.cpbs.len(), h.time_offset_length)),
        Some((1, 5))
    );
}

#[test]
fn parts_the_test_kit_never_writes_round_trip_too() {
    // POC type 1, 4:4:4 with its 12 scaling lists, field coding, chroma siting, overscan, both
    // HRDs, picture structure and padding: none of them in SpsSpec.
    let s = SpsSyntax {
        nal_ref_idc: 3,
        profile_idc: 244,
        constraint_flags: 0b0001_0000,
        level_idc: 51,
        seq_parameter_set_id: 31,
        chroma: Some(ChromaSyntax {
            chroma_format_idc: 3,
            separate_colour_plane_flag: Some(false),
            bit_depth_luma_minus8: 2,
            bit_depth_chroma_minus8: 2,
            qpprime_y_zero_transform_bypass_flag: true,
            scaling_lists: Some((0..12).map(|i| (i % 3 == 0).then(|| vec![-8])).collect()),
        }),
        log2_max_frame_num_minus4: 12,
        pic_order_cnt_type: 1,
        log2_max_pic_order_cnt_lsb_minus4: None,
        poc_cycle: Some(PocCycle {
            delta_pic_order_always_zero_flag: false,
            offset_for_non_ref_pic: -3,
            offset_for_top_to_bottom_field: 1,
            offset_for_ref_frame: vec![2, -2, 7],
        }),
        max_num_ref_frames: 4,
        gaps_in_frame_num_value_allowed_flag: true,
        pic_width_in_mbs_minus1: 119,
        pic_height_in_map_units_minus1: 33,
        frame_mbs_only_flag: false,
        mb_adaptive_frame_field_flag: Some(true),
        direct_8x8_inference_flag: true,
        frame_crop: Some([1, 2, 3, 4]),
        vui: Some(VuiSyntax {
            aspect_ratio_idc: Some(1),
            sar: None,
            overscan_appropriate_flag: Some(true),
            video_signal: Some(VideoSignal {
                video_format: 5,
                video_full_range_flag: false,
                colour_description: None,
            }),
            chroma_sample_loc_type: Some([1, 2]),
            timing: Some(TimingSyntax {
                num_units_in_tick: 1_001,
                time_scale: 120_000,
                fixed_frame_rate_flag: false,
            }),
            nal_hrd: Some(HrdSyntax {
                bit_rate_scale: 4,
                cpb_size_scale: 3,
                cpbs: vec![
                    CpbSyntax {
                        bit_rate_value_minus1: 39_062,
                        cpb_size_value_minus1: 312_499,
                        cbr_flag: false,
                    },
                    CpbSyntax {
                        bit_rate_value_minus1: 1,
                        cpb_size_value_minus1: 2,
                        cbr_flag: true,
                    },
                ],
                initial_cpb_removal_delay_length_minus1: 23,
                cpb_removal_delay_length_minus1: 23,
                dpb_output_delay_length_minus1: 23,
                time_offset_length: 24,
            }),
            vcl_hrd: Some(HrdSyntax {
                bit_rate_scale: 0,
                cpb_size_scale: 0,
                cpbs: vec![CpbSyntax {
                    bit_rate_value_minus1: 0,
                    cpb_size_value_minus1: 0,
                    cbr_flag: false,
                }],
                initial_cpb_removal_delay_length_minus1: 0,
                cpb_removal_delay_length_minus1: 0,
                dpb_output_delay_length_minus1: 0,
                time_offset_length: 0,
            }),
            low_delay_hrd_flag: Some(false),
            pic_struct_present_flag: true,
            bitstream_restriction: Some(BitstreamRestriction {
                motion_vectors_over_pic_boundaries_flag: true,
                max_bytes_per_pic_denom: 2,
                max_bits_per_mb_denom: 1,
                log2_max_mv_length_horizontal: 15,
                log2_max_mv_length_vertical: 15,
                max_num_reorder_frames: 0,
                max_dec_frame_buffering: 4,
            }),
        }),
        trailing_zero_bytes: 2,
    };
    let nal = testkit::sps_from_syntax(&s);
    assert_eq!(nal[0], 0x67);
    assert_eq!(h264::sps_syntax(&nal).as_ref(), Some(&s));
    round_trip(&nal);
}

#[test]
fn damaged_units_are_refused_never_a_panic() {
    let nal = testkit::sps(&SpsSpec {
        scaling_lists: true,
        vui: Some(VuiSpec {
            nal_hrd: true,
            reorder: Some(1),
            timing: Some((1, 60, true)),
            ..VuiSpec::default()
        }),
        ..SpsSpec::default()
    });
    assert!(h264::sps_syntax(&nal).is_some());
    for end in 0..nal.len() {
        assert_eq!(h264::sps_syntax(&nal[..end]), None, "cut at {end}");
    }
    // Zero bytes after the stop bit are counted, so the unit rebuilds as it came; anything else
    // after it is refused, as are another unit type and a set forbidden bit.
    let mut padded = nal.clone();
    padded.extend([0, 0]);
    assert_eq!(round_trip(&padded).trailing_zero_bytes, 2);
    let mut junk = nal.clone();
    junk.push(0x01);
    assert_eq!(h264::sps_syntax(&junk), None);
    let mut pps = nal.clone();
    pps[0] = 0x68;
    assert_eq!(h264::sps_syntax(&pps), None);
    let mut forbidden = nal.clone();
    forbidden[0] |= 0x80;
    assert_eq!(h264::sps_syntax(&forbidden), None);
    // A scaling list's delta out of range, as parse_sps refuses it.
    let wild = testkit::sps(&SpsSpec {
        scaling_lists: true,
        first_delta: 200,
        ..SpsSpec::default()
    });
    assert_eq!(
        (h264::sps_syntax(&wild), h264::parse_sps(&wild)),
        (None, None)
    );
}

#[test]
fn video_params_reports_the_sps_as_fields() {
    let spec = Spec::with(|s| {
        s.sps.vui = Some(VuiSpec {
            timing: Some((1, 120, true)),
            ..VuiSpec::default()
        });
    });
    let text = r#"{"kairo_expect":1,"size":[320,180],"fps":60,"seconds":2,"tracks":[
        {"title":"Mix","channels":2,"default":true},{"title":"Game","channels":2,"default":false},
        {"title":"Mic","channels":1,"default":false}]}"#;
    let plan = Plan::new(Profile::Engine, false, Some(Expect::parse(text).unwrap())).unwrap();
    let report = crate::check(&mut spec.build().as_slice(), "clip.mp4", &plan);
    let params = report
        .checks
        .iter()
        .find(|f| f.id == "video.params")
        .unwrap();
    let reported: SpsSyntax = serde_json::from_value(params.value["sps"].clone()).unwrap();
    assert_eq!(Some(reported), h264::sps_syntax(&testkit::sps(&spec.sps)));
    // The fields, never the bytes: no value in the report is the unit's hex.
    let unit: String = testkit::sps(&spec.sps)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(!report.to_json().contains(&unit));
}
