// SPDX-License-Identifier: GPL-3.0-or-later
//! AMD's encoder with a stand-in for its driver (`tests/stand-in/driver.rs`). All the rest is real,
//! above all FFmpeg's `h264_amf`. The stand-in loses nothing of a picture and reads it as late as it
//! may, so each picture that comes out has to be exactly the one that was drawn for its tick.
//!
//! `tools/ci/amf_stand_in.py` runs these tests, one at a time. Without it there is no stand-in, and
//! they would fail.

use std::time::Duration;

use orders::{
    A_LOST_CARD, ALIVE, DEVICE, FULL, HANGS, INSIDE, KEEPS, LEAVES_OUT, OLD, PLACES, REFUSES,
    StandIn, TAKES, UNEVEN,
};
use windows::core::Interface;

use super::*;

#[path = "../../../tests/stand-in/orders.rs"]
#[expect(dead_code, reason = "the driver's half")]
mod orders;

const TEXTURES: VideoSettings = VideoSettings {
    encoder: Encoder::Amf,
    frames: Frames::Textures,
    size: (320, 180),
    rate: FrameRate::Fps60,
    bit_rate: 36_000_000,
    peak: 50_000_000,
};
const MEMORY: VideoSettings = VideoSettings {
    frames: Frames::Memory,
    ..TEXTURES
};

/// Records a new picture for each tick, and holds what comes out against what went in.
fn check_session(s: VideoSettings, first: i64, ticks: i64) {
    let recording = record(s, first, ticks, 1, Load::None);
    recording.check();
    let worst = recording.check_pictures();
    assert!(worst > 50.0, "{worst} dB");
}

/// Encodes these ticks, whatever the pictures show.
fn encode(pool: &FramePool, encoder: &mut VideoEncoder, ticks: std::ops::Range<i64>) -> Vec<Pkt> {
    let mut out = Vec::new();
    for tick in ticks {
        let frame = pool.take().unwrap();
        encoder.encode(frame, tick, &mut out).unwrap();
    }
    out
}

/// A second and a bit, with a driver that gives packets at once, one that keeps a few pictures
/// first, and an old one.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn the_pictures_that_come_out_are_the_ones_that_went_in() {
    let _alone = alone();
    let amd = StandIn::new();
    for (rate, keeps, old) in [
        (FrameRate::Fps60, 0, 0),
        (FrameRate::Fps120, 3, 0),
        (FrameRate::Fps30, 1, 1),
    ] {
        amd.tell(KEEPS, keeps);
        amd.tell(OLD, old);
        for s in [TEXTURES, MEMORY] {
            let recording = record(
                VideoSettings { rate, ..s },
                1_000_003,
                rate.hz() + 10,
                3,
                Load::Scroll,
            );
            recording.check();
            let worst = recording.check_pictures();
            eprintln!(
                "{:?} at {}: the worst picture {worst:.1} dB; {} inside",
                s.frames,
                rate.hz(),
                recording.inside
            );
            assert!(worst > 50.0);
            assert_eq!((amd.says(INSIDE), amd.says(ALIVE)), (0, 0));
        }
    }
}

/// What FFmpeg makes of `options::list`, down to the driver. Reading the options back doesn't show
/// this (`options.rs`).
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn the_driver_gets_every_option_and_our_device() {
    let _alone = alone();
    let amd = StandIn::new();
    let gpu = Gpu::software().unwrap();
    let open = |s: &VideoSettings| {
        drop(open_video(&gpu, &GpuLock::new(), s).unwrap());
        assert_eq!(amd.says(DEVICE), gpu.device().as_raw() as i64);
        amd.options()
    };
    // Usage 0 is transcoding, QualityPreset 0 balanced, RateControlMethod 2 a variable rate with a
    // peak, and the colours are BT.709's 1 (VideoEncoderVCE.h, ColorSpace.h).
    let high = VideoSettings {
        size: (2560, 1440),
        ..TEXTURES
    };
    let expected = "\
Usage=0
FrameSize=2560x1440
FrameRate=60/1
Profile=100
OutColorProfile=1
FullRangeColor=false
ColorBitDepth=8
OutColorTransferChar=1
OutColorPrimaries=1
RateControlPreanalysisEnable=0
HighMotionQualityBoostEnable=false
QualityPreset=0
RateControlMethod=2
VBVBufferSize=50000000
InitialVBVBufferFullness=42
TargetBitrate=36000000
PeakBitrate=50000000
EnablePreAnalysis=false
BPicturesPattern=0
MaxConsecutiveBPictures=0
EnableVBAQ=true
QueryTimeout=1
Init
FillerDataEnable=false
RateControlSkipFrameEnable=false
DeBlockingFilter=true
IDRPeriod=60
HeaderInsertionSpacing=60
CABACEnable=1
";
    assert_eq!(open(&high), expected);
    let frames = Frames::Memory;
    assert_eq!(open(&VideoSettings { frames, ..high }), expected);

    // How full the rate buffer is at the start, of 64 parts. FFmpeg's own number goes wrong above
    // 44.7 million bits.
    for (peak, full) in [(1_000_000, 48), (44_000_000, 48), (45_000_000, 47)] {
        let s = VideoSettings {
            bit_rate: peak / 2,
            peak,
            ..TEXTURES
        };
        let line = format!("\nInitialVBVBufferFullness={full}\n");
        assert!(open(&s).contains(&line), "{peak}: {}", amd.options());
    }
}

/// The recorder's two threads, with a driver that needs between nothing and 13 ms for a picture.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn no_picture_is_drawn_into_while_the_driver_still_needs_it() {
    let _alone = alone();
    let amd = StandIn::new();
    for (takes, uneven, keeps) in [(0, 3_000, 1), (1_000, 12_000, 3)] {
        amd.tell(TAKES, takes);
        amd.tell(UNEVEN, uneven);
        amd.tell(KEEPS, keeps);
        check_two_threads(TEXTURES, 120);
        check_two_threads(MEMORY, 120);
    }
}

#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn three_sessions_at_once_keep_to_themselves() {
    let _alone = alone();
    let amd = StandIn::new();
    amd.tell(KEEPS, 1);
    amd.tell(UNEVEN, 2_000);
    thread::scope(|scope| {
        for (first, s) in [(0, TEXTURES), (10_000, TEXTURES), (20_000, MEMORY)] {
            scope.spawn(move || check_session(s, first, 100));
        }
    });
    assert_eq!(amd.says(ALIVE), 0);
}

/// 40 ms for a picture, which is too slow for 60 a second. FFmpeg then waits for the driver, and
/// keeps a picture that finds no room there until it does. The video thread still gets pictures to
/// draw into.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_driver_that_is_too_slow_loses_no_picture() {
    let _alone = alone();
    let amd = StandIn::new();
    amd.tell(TAKES, 40_000);
    // At four textures FFmpeg waits by itself.
    check_session(TEXTURES, 0, 10);
    assert_eq!(amd.says(FULL), 0);
    check_session(MEMORY, 0, 45);
    assert!(amd.says(FULL) > 0);

    amd.tell(PLACES, 2);
    for old in [0, 1] {
        amd.tell(OLD, old);
        for s in [TEXTURES, MEMORY] {
            let before = amd.says(FULL);
            check_session(s, 0, 10);
            assert!(amd.says(FULL) > before);
        }
    }
}

/// Every order in which the encoder, the pool, a frame and our share of the lock can go, with the
/// pool and the frame on this thread and on another one.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_finished_session_leaves_nothing_behind_in_whatever_order_it_goes() {
    let _alone = alone();
    let amd = StandIn::new();
    let gpu = Gpu::software().unwrap();
    for order in 0..24 {
        for elsewhere in [false, true] {
            let lock = GpuLock::new();
            let theirs = Arc::downgrade(&lock);
            let (pool, mut encoder) = open_video(&gpu, &lock, &TEXTURES).unwrap();
            let mut out = encode(&pool, &mut encoder, 0..3);
            encoder.finish(&mut out).unwrap();
            assert_eq!(out.len(), 3);

            let frame = pool.take().unwrap();
            let (mut encoder, mut lock) = (Some(encoder), Some(lock));
            let (mut pool, mut frame) = (Some(pool), Some(frame));
            let (mut left, mut order) = (vec![0, 1, 2, 3], order);
            while !left.is_empty() {
                let next = left.remove(order % left.len());
                order /= left.len() + 1;
                let (pool, frame) = match next {
                    0 => (None, None),
                    1 => (pool.take(), None),
                    2 => (None, frame.take()),
                    _ => {
                        lock.take();
                        (None, None)
                    }
                };
                if next == 0 {
                    encoder.take();
                }
                let gone = move || drop((pool, frame));
                match elsewhere {
                    true => thread::spawn(gone).join().unwrap(),
                    false => gone(),
                }
            }
            assert!(theirs.upgrade().is_none());
            assert_eq!((amd.says(INSIDE), amd.says(ALIVE)), (0, 0));
        }
    }
}

/// Textures that are still inside when the session goes are lost for good, which FFmpeg does
/// (`amfenc.c`). They keep the lock and the graphics device. Pictures in memory don't.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_session_that_doesn_t_finish_leaves_only_its_textures_behind() {
    let _alone = alone();
    let amd = StandIn::new();
    amd.tell(KEEPS, 2);
    let gpu = Gpu::software().unwrap();
    let left = |s: &VideoSettings, ticks, refused: bool| {
        let lock = GpuLock::new();
        let (pool, mut encoder) = open_video(&gpu, &lock, s).unwrap();
        encode(&pool, &mut encoder, 0..ticks);
        if refused {
            amd.tell(REFUSES, "SubmitInput");
            let answer = encoder.encode(pool.take().unwrap(), ticks, &mut Vec::new());
            assert!(answer.is_err());
            amd.take_back(REFUSES);
        }
        drop((pool, encoder));
        assert_eq!((amd.says(INSIDE), amd.says(ALIVE)), (0, 0));
        Arc::strong_count(&lock) > 1
    };
    for (ticks, refused) in [(0, false), (10, false), (10, true)] {
        assert_eq!(left(&TEXTURES, ticks, refused), ticks > 0);
        assert!(!left(&MEMORY, ticks, refused));
    }
}

#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_start_that_the_driver_refuses_is_an_error_that_says_where() {
    let _alone = alone();
    let amd = StandIn::new();
    let gpu = Gpu::software().unwrap();
    for (call, said) in [
        ("AMFInit", "AMFInit failed with error 1"),
        ("InitDX11", "AMF failed to initialise on the given D3D11"),
        ("CreateComponent", "CreateComponent(AMFVideoEncoderVCE_AVC)"),
        ("Init", "encoder->Init() failed with error 1"),
        (
            "ExtraData",
            "GetProperty(AMF_VIDEO_ENCODER_EXTRADATA) failed",
        ),
    ] {
        amd.tell(REFUSES, call);
        for s in [TEXTURES, MEMORY] {
            let lock = GpuLock::new();
            let error = open_video(&gpu, &lock, &s).err().unwrap();
            assert!(error.contains(said), "{call}: {error}");
            assert_eq!((Arc::strong_count(&lock), amd.says(ALIVE)), (1, 0));
        }
    }
    amd.take_back(REFUSES);
    check_session(TEXTURES, 0, 5);
}

/// FFmpeg alone would go on, and never come back from the end after four textures were refused
/// (`amfenc.c`).
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_picture_that_the_driver_refuses_ends_the_session() {
    let _alone = alone();
    let amd = StandIn::new();
    for refused in ["SubmitInput", A_LOST_CARD] {
        for s in [TEXTURES, MEMORY] {
            let (pool, mut encoder) = open(&s).unwrap();
            let mut out = encode(&pool, &mut encoder, 0..10);
            amd.tell(REFUSES, refused);
            let error = encoder.encode(pool.take().unwrap(), 10, &mut out);
            let error = error.unwrap_err();
            assert!(error.contains("SubmitInput() failed"), "{error}");

            // Even if the driver works again.
            amd.take_back(REFUSES);
            let had = out.len();
            for tick in 11..20 {
                let answer = encoder.encode(pool.take().unwrap(), tick, &mut out);
                assert_eq!(answer, Err(FAILED.to_owned()));
            }
            assert_eq!(encoder.finish(&mut out), Err(FAILED.to_owned()));
            assert_eq!(out.len(), had);
        }
    }
}

#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_picture_that_the_driver_leaves_out_is_an_error() {
    let _alone = alone();
    let amd = StandIn::new();
    for s in [TEXTURES, MEMORY] {
        // In the middle: FFmpeg gives the next packet the wrong `dts`.
        let (pool, mut encoder) = open(&s).unwrap();
        let mut out = encode(&pool, &mut encoder, 0..5);
        amd.tell(LEAVES_OUT, 1);
        out.extend(encode(&pool, &mut encoder, 5..6));
        amd.take_back(LEAVES_OUT);
        let error = encoder.encode(pool.take().unwrap(), 6, &mut out);
        assert!(error.unwrap_err().contains("for picture 6 at 5"));
        assert!(out.iter().map(|pkt| pkt.pts).eq(0..5));

        // The last one.
        let (pool, mut encoder) = open(&s).unwrap();
        let mut out = encode(&pool, &mut encoder, 0..5);
        amd.tell(LEAVES_OUT, 1);
        out.extend(encode(&pool, &mut encoder, 5..6));
        amd.take_back(LEAVES_OUT);
        assert!(encoder.finish(&mut out).is_err());
        assert_eq!(encoder.left_out(), 1);
        assert!(out.iter().map(|pkt| pkt.pts).eq(0..5));
    }
}

/// The next session works while one hangs, and that one goes on where it was once the driver does.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_session_that_hangs_in_the_middle_holds_up_no_other_one() {
    let _alone = alone();
    let amd = StandIn::new();
    for s in [TEXTURES, MEMORY] {
        for call in ["SubmitInput", "QueryOutput", "Drain", "Terminate"] {
            amd.tell(HANGS, call);
            let hung = thread::spawn(move || check_session(s, 0, 10));
            assert!(amd.hangs(), "{call}");
            check_session(s, 100, 10);
            assert!(!hung.is_finished(), "{call}");
            assert!(amd.let_go());
            hung.join().unwrap();
        }
    }
}

/// As `video.rs` says at its top: AMD's encoder doesn't start again in this process, but Windows'
/// own does.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_start_that_hangs_holds_up_every_later_one_but_not_windows_own() {
    let _alone = alone();
    let amd = StandIn::new();
    amd.tell(HANGS, "Init");
    let hung = thread::spawn(|| check_session(TEXTURES, 0, 5));
    assert!(amd.hangs());
    let later = thread::spawn(|| check_session(TEXTURES, 0, 5));
    record(SMALL, 0, 5, 5, Load::None).check();
    // Much longer than the later one needs.
    thread::sleep(Duration::from_millis(500));
    assert!(!hung.is_finished() && !later.is_finished());
    assert!(amd.let_go());
    hung.join().unwrap();
    later.join().unwrap();
}

/// As `video.rs` says at its top of a lost card: FFmpeg asks for a packet again and again, in
/// `encode` and in `finish`. Only the driver can end that.
#[test]
#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]
fn a_driver_that_only_gives_errors_for_packets_is_asked_for_good() {
    let _alone = alone();
    let amd = StandIn::new();
    for old in [0, 1] {
        amd.tell(OLD, old);
        // Three pictures don't make `encode` wait yet.
        for (s, ticks) in [(TEXTURES, 3), (TEXTURES, 10), (MEMORY, 10), (MEMORY, 20)] {
            amd.tell(REFUSES, "QueryOutput");
            let waits = thread::spawn(move || check_session(s, 0, ticks));
            thread::sleep(Duration::from_millis(300));
            assert!(!waits.is_finished(), "{ticks} of {:?}", s.frames);
            amd.take_back(REFUSES);
            waits.join().unwrap();
        }
    }
}
