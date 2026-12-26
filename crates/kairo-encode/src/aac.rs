// SPDX-License-Identifier: GPL-3.0-or-later
//! The sound's encoder: 1,024 frames at a time, as AAC at 48 kHz. It is FFmpeg's own, AAC-LC, until
//! SP7 says otherwise (docs/milestones/M3.md).
//!
//! **Times.** A packet's time is that of the first sample it decodes to. Packets overlap: each one
//! needs the one before it, so the encoder puts one in front whose time is 1,024 samples before the
//! first block's. FFmpeg sets it (`initial_padding`, `libavcodec/aacenc.c`), so nobody subtracts it
//! again. The encoder also looks ahead: a block's packet comes out when the second block after it
//! goes in.
//!
//! **Bad samples.** One NaN would make every later packet 43 ms early for good: FFmpeg refuses the
//! blocks it is in, but has counted them by then. A sample far above full scale would turn down the
//! 43 ms around it. So a sample that isn't a number becomes silence here, and the others are
//! clamped to full scale.

#![cfg(windows)]

use ffmpeg::format::sample::{Sample, Type};
use ffmpeg::{ChannelLayout, codec, encoder, frame};
use ffmpeg_next as ffmpeg;
use kairo_core::ring::AAC_FRAME;
use kairo_core::timeline::SAMPLE_RATE;

use crate::error::text;
use crate::packet::{Packet, Params, Pkt, kept};

/// What FFmpeg's encoder takes: 32-bit floats, one channel after the other.
const FORMAT: Sample = Sample::F32(Type::Planar);

/// The encoder of one sound track. Once FFmpeg has returned an error, its packets' times can't be
/// trusted any more: drop it and open another.
pub struct AacEncoder {
    encoder: encoder::Audio,
    /// The sample after the last block.
    next: Option<i64>,
}

impl AacEncoder {
    /// An encoder for one or two `channels`, at `bit_rate` bits a second.
    pub fn new(channels: usize, bit_rate: u32) -> Result<AacEncoder, String> {
        let layout = match channels {
            1 => ChannelLayout::MONO,
            2 => ChannelLayout::STEREO,
            _ => return Err(format!("sound has one or two channels, not {channels}")),
        };
        let failed = |e| format!("couldn't open the sound's encoder: {}", text(e));
        // By its name, since Windows' own encoder makes AAC too.
        let codec = encoder::find_by_name("aac").ok_or("this FFmpeg has no AAC encoder")?;
        let context = codec::Context::new_with_codec(codec);
        let mut encoder = context.encoder().audio().map_err(failed)?;
        encoder.set_rate(SAMPLE_RATE as i32);
        encoder.set_time_base((1, SAMPLE_RATE as i32));
        encoder.set_format(FORMAT);
        encoder.set_channel_layout(layout);
        encoder.set_bit_rate(bit_rate as usize);
        let encoder = encoder.open().map_err(failed)?;
        // FFmpeg lowers a rate that is too high for AAC, and only says so in its log.
        let rate = codec::Parameters::from(&encoder).bit_rate();
        if rate != i64::from(bit_rate) {
            return Err(format!(
                "the sound's encoder takes {rate} bits a second, not {bit_rate}"
            ));
        }
        Ok(AacEncoder {
            encoder,
            next: None,
        })
    }

    /// How the track is encoded, for the file.
    pub fn params(&self) -> Params {
        Params(codec::Parameters::from(&self.encoder))
    }

    /// Encodes `block`, 1,024 frames (interleaved) that start at sample `pts`, and adds the packets
    /// that are ready to `out`.
    ///
    /// Blocks follow each other, but whole ones may be missing. The encoder then gets silence at
    /// both ends of the hole. Without it, the hole would start with 21 ms of the sound that comes
    /// after it. A block of another size or at another time is refused, which changes nothing.
    pub fn encode(&mut self, block: &[f32], pts: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        let channels = usize::from(self.encoder.channels());
        if block.len() != AAC_FRAME as usize * channels {
            return Err(format!(
                "{} samples aren't a block of {channels} channels",
                block.len()
            ));
        }
        let next = self.next.unwrap_or(pts);
        let hole = pts - next;
        if hole < 0 || hole % AAC_FRAME != 0 {
            return Err(format!(
                "no block can start at sample {pts} when {next} is next"
            ));
        }
        let silence = vec![0.0; if hole > 0 { block.len() } else { 0 }];
        if hole > 0 {
            self.feed(&silence, next, out)?;
        }
        if hole > AAC_FRAME {
            self.feed(&silence, pts - AAC_FRAME, out)?;
        }
        self.feed(block, pts, out)
    }

    fn feed(&mut self, block: &[f32], pts: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        let failed = |e| format!("couldn't encode the sound: {}", text(e));
        let (layout, channels) = (self.encoder.channel_layout(), self.encoder.channels());
        let mut frame = frame::Audio::new(FORMAT, AAC_FRAME as usize, layout);
        frame.set_pts(Some(pts));
        for channel in 0..usize::from(channels) {
            let samples = block.iter().skip(channel).step_by(usize::from(channels));
            for (to, &from) in frame.plane_mut(channel).iter_mut().zip(samples) {
                *to = if from.is_finite() {
                    from.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
            }
        }
        self.encoder.send_frame(&frame).map_err(failed)?;
        self.next = Some(pts + AAC_FRAME);
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => out.push(kept(packet, AAC_FRAME)?),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(());
                }
                Err(e) => return Err(failed(e)),
            }
        }
    }
}

/// A packet of silence for a track encoded with the same settings, which the ring puts where it has
/// no sound. It can stand between any two packets: the sound before it fades out within its 21 ms,
/// and the sound after it fades in.
pub fn silent_packet(channels: usize, bit_rate: u32) -> Result<Packet, String> {
    let mut encoder = AacEncoder::new(channels, bit_rate)?;
    let block = vec![0.0; AAC_FRAME as usize * channels];
    let mut packets = Vec::new();
    for n in 0..3 {
        encoder.encode(&block, n * AAC_FRAME, &mut packets)?;
    }
    // The second: FFmpeg puts its own name into the first (`put_bitstream_info`, `aacenc.c`).
    let packet = packets
        .pop()
        .ok_or("the sound's encoder made no packet of silence")?;
    Ok(packet.payload)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;
    use std::ops::Range;

    use super::*;

    const RATE: u32 = 160_000;
    /// The most a decoded sample may be off. The tones are further off when they are one sample too
    /// early or too late.
    const CLOSE: f32 = 0.01;

    /// A tone from sample 0 on, on each channel at a pitch of its own.
    fn tone(channel: usize, n: i64) -> f32 {
        let turns = [600.0, 1_000.0][channel] * n.max(0) as f64 / SAMPLE_RATE as f64;
        (0.25 * (TAU * turns).sin()) as f32
    }

    fn silence(_: usize, _: i64) -> f32 {
        0.0
    }

    /// The block of `sound` that starts at sample `pts`.
    fn block(channels: usize, pts: i64, sound: impl Fn(usize, i64) -> f32) -> Vec<f32> {
        let frames = pts..pts + AAC_FRAME;
        let samples = frames.flat_map(|n| (0..channels).map(move |c| (c, n)));
        samples.map(|(c, n)| sound(c, n)).collect()
    }

    /// The packets of these blocks of `sound`, by number, and the encoder that made them. Its first
    /// block is number −1, a silent one, since what FFmpeg does worst is the very first.
    fn encoded(
        channels: usize,
        blocks: impl IntoIterator<Item = i64>,
        sound: impl Fn(usize, i64) -> f32,
    ) -> (AacEncoder, Vec<Pkt>) {
        let mut encoder = AacEncoder::new(channels, RATE).unwrap();
        let mut packets = Vec::new();
        for pts in std::iter::once(-1).chain(blocks).map(|n| n * AAC_FRAME) {
            let block = block(channels, pts, &sound);
            encoder.encode(&block, pts, &mut packets).unwrap();
        }
        (encoder, packets)
    }

    /// What packets decode to, channel by channel, from sample −2,048 on.
    struct Sound(Vec<Vec<f32>>);

    impl Sound {
        fn of<'a>(encoder: &AacEncoder, packets: impl IntoIterator<Item = &'a Packet>) -> Sound {
            let context = codec::Context::from_parameters(encoder.params().0).unwrap();
            let id = context.id();
            // Or it leaves out the first packet by itself, which it doesn't do for a file.
            let mut options = ffmpeg::Dictionary::new();
            options.set("flags2", "+skip_manual");
            let decoder = context.decoder().open_as_with(id, options).unwrap();
            let mut decoder = decoder.audio().unwrap();
            let mut channels = vec![Vec::new(); decoder.channels().into()];
            let mut frame = frame::Audio::empty();
            for packet in packets {
                decoder.send_packet(&*packet.0).unwrap();
                decoder.receive_frame(&mut frame).unwrap();
                for (n, samples) in channels.iter_mut().enumerate() {
                    samples.extend_from_slice(frame.plane(n));
                }
            }
            Sound(channels)
        }

        fn at(&self, channel: usize, n: i64) -> f32 {
            self.0[channel][(n + 2 * AAC_FRAME) as usize]
        }

        /// The most a sample of these blocks is off `sound`.
        fn off(&self, blocks: Range<i64>, sound: impl Fn(usize, i64) -> f32) -> f32 {
            let samples = blocks.start * AAC_FRAME..blocks.end * AAC_FRAME;
            let all = samples.flat_map(|n| (0..self.0.len()).map(move |c| (c, n)));
            all.map(|(c, n)| (self.at(c, n) - sound(c, n)).abs())
                .fold(0.0, f32::max)
        }
    }

    fn payloads(packets: &[Pkt]) -> impl Iterator<Item = &Packet> {
        packets.iter().map(|p| &p.payload)
    }

    #[test]
    fn a_tone_comes_back_in_its_place_and_on_its_channel() {
        for channels in [1, 2] {
            let (encoder, packets) = encoded(channels, 0..20, tone);
            // One packet before the first block, and the last two blocks are still in the encoder.
            let got: Vec<_> = packets
                .iter()
                .map(|p| (p.pts, p.dts, p.dur, p.key))
                .collect();
            let due = (-2..18).map(|n| (n * 1_024, n * 1_024, 1_024, true));
            assert_eq!(got, due.collect::<Vec<_>>());
            let sound = Sound::of(&encoder, payloads(&packets));
            assert!(sound.off(2..18, tone) < CLOSE);
            assert!(sound.off(2..18, |c, n| tone(c, n + 1)) > CLOSE);
        }
    }

    /// The ring puts it where it has no packet. The sound before it ends within its 21 ms and what
    /// comes after it takes as long to start, both without a click: no step from one sample to the
    /// next is steeper than the tone's own.
    #[test]
    fn a_silent_packet_fits_between_any_two() {
        for channels in [1, 2] {
            let silent = silent_packet(channels, RATE).unwrap();
            let (encoder, packets) = encoded(channels, 0..40, tone);
            let with = packets.iter().map(|p| match p.pts / AAC_FRAME {
                10 | 20..23 => &silent,
                _ => &p.payload,
            });
            let sound = Sound::of(&encoder, with);
            for untouched in [2..10, 12..20, 24..38] {
                assert!(sound.off(untouched, tone) < CLOSE);
            }
            assert_eq!(sound.off(21..23, silence), 0.0);
            for (channel, steepest) in (0..channels).zip([0.020, 0.033]) {
                for seam in [10, 11, 20, 23] {
                    let samples = seam * AAC_FRAME..(seam + 1) * AAC_FRAME;
                    let steps = samples.map(|n| sound.at(channel, n) - sound.at(channel, n - 1));
                    let step = steps.fold(0.0, |most: f32, step| most.max(step.abs()));
                    assert!(step < 1.1 * steepest);
                    assert!(sound.off(seam..seam + 1, silence) < 1.2 * 0.25);
                }
            }
        }
    }

    /// Whole blocks are missing: the sound stops and starts again at the hole's edges, but for the
    /// noise that AAC puts around such a sudden end. The ring fills the places without a packet.
    #[test]
    fn a_hole_is_silent_from_edge_to_edge() {
        for (channels, missing) in [(1, 1), (2, 1), (2, 2), (2, 7)] {
            let silent = silent_packet(channels, RATE).unwrap();
            let hole = 10..10 + missing;
            let (encoder, packets) = encoded(channels, (0..10).chain(hole.end..30), tone);
            let mut held = packets.iter().peekable();
            let places = (-2..28).map(|n| match held.next_if(|p| p.pts == n * AAC_FRAME) {
                Some(p) => &p.payload,
                None => &silent,
            });
            let sound = Sound::of(&encoder, places.collect::<Vec<_>>());
            assert!(held.next().is_none(), "a packet off the track's grid");
            assert!(sound.off(2..9, tone).max(sound.off(hole.end + 2..28, tone)) < CLOSE);
            assert!(
                sound
                    .off(9..10, tone)
                    .max(sound.off(hole.end..hole.end + 1, tone))
                    < 0.05
            );
            assert!(sound.off(hole.clone(), silence) < 0.05);
            assert!(missing < 7 || sound.off(11..16, silence) == 0.0);
        }
    }

    #[test]
    fn a_bad_sample_costs_only_the_sound_around_it() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -4.0] {
            let sound = |c, n| {
                if (c, n) == (0, 5_000) {
                    bad
                } else {
                    tone(c, n)
                }
            };
            let (encoder, packets) = encoded(2, 0..20, sound);
            let times = packets.iter().map(|p| p.pts / AAC_FRAME);
            assert_eq!(times.collect::<Vec<_>>(), (-2..18).collect::<Vec<_>>());
            let sound = Sound::of(&encoder, payloads(&packets));
            assert!(sound.off(2..3, tone).max(sound.off(7..18, tone)) < CLOSE);
        }
    }

    #[test]
    fn a_wrong_block_is_refused_and_changes_nothing() {
        let (mut encoder, mut packets) = encoded(2, 0..10, tone);
        let next = 10 * AAC_FRAME;
        for (samples, pts) in [
            (1_024, next),
            (4_096, next),
            (2_048, next - AAC_FRAME),
            (2_048, next + 1),
        ] {
            let refused = encoder.encode(&vec![0.5; samples], pts, &mut packets);
            assert!(refused.is_err());
        }
        for pts in (10..20).map(|n| n * AAC_FRAME) {
            encoder
                .encode(&block(2, pts, tone), pts, &mut packets)
                .unwrap();
        }
        let (_, without) = encoded(2, 0..20, tone);
        let bytes = |packets: &[Pkt]| -> Vec<_> {
            let all = packets
                .iter()
                .map(|p| (p.pts, p.payload.0.data().map(<[u8]>::to_vec)));
            all.collect()
        };
        assert!(bytes(&packets) == bytes(&without));
    }

    #[test]
    fn an_encoder_that_cannot_do_as_asked_does_not_open() {
        for (channels, bit_rate) in [(0, RATE), (3, RATE), (2, 600_000), (1, 300_000), (2, 0)] {
            assert!(AacEncoder::new(channels, bit_rate).is_err());
        }
    }
}
