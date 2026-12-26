// SPDX-License-Identifier: GPL-3.0-or-later
//! Encoded packets, and a track's parameters. The engine keeps both and passes them on; only this
//! crate looks inside.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::sync::Arc;

use ffmpeg_next as ffmpeg;
use ffmpeg_sys_next::{
    AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic, av_mallocz,
};
use kairo_core::ring;

/// Bytes FFmpeg adds behind every packet's data (`AV_INPUT_BUFFER_PADDING_SIZE`).
const PADDING: usize = ffmpeg_sys_next::AV_INPUT_BUFFER_PADDING_SIZE as usize;

/// An encoded packet. A clone shares its bytes, so a clip can be taken out of the ring by adding
/// references.
#[derive(Clone)]
pub struct Packet(pub(crate) Arc<ffmpeg::Packet>);

/// How a track is encoded: what its file needs to know besides the packets.
#[derive(Clone)]
pub struct Params(pub(crate) ffmpeg::codec::Parameters);

/// A packet as the replay ring keeps it.
pub type Pkt = ring::Pkt<Packet>;

/// A picture that no encoder here made, for tests that bring their own: H.264 with start codes.
pub fn picture(h264: &[u8], tick: i64, key: bool) -> Result<Pkt, String> {
    let mut packet = ffmpeg::Packet::copy(h264);
    packet.set_pts(Some(tick));
    if key {
        packet.set_flags(ffmpeg::packet::Flags::KEY);
    }
    kept(packet, 1)
}

impl Params {
    /// The parameters of such pictures: their size, the stream's headers (SPS and PPS with start
    /// codes), and the colours that Kairo's encoders give: BT.709 in limited range.
    pub fn h264(headers: &[u8], width: u32, height: u32) -> Result<Params, String> {
        let wrong = |_| "the picture's size or headers are too large";
        let (width, height) = (
            width.try_into().map_err(wrong)?,
            height.try_into().map_err(wrong)?,
        );
        let size = headers.len().try_into().map_err(wrong)?;
        let none = || "no memory for the picture's parameters".to_owned();
        let mut params = ffmpeg::codec::Parameters::new();
        // SAFETY: the pointer is only compared here, not followed.
        if unsafe { params.as_ptr() }.is_null() {
            return Err(none());
        }
        params.set_medium(ffmpeg::media::Type::Video);
        params.set_id(ffmpeg::codec::Id::H264);
        // SAFETY: the parameters are there, as was just seen, and nobody else has them. The headers
        // go into memory of their size, with the zeros behind them that FFmpeg wants. FFmpeg frees
        // it with the parameters.
        unsafe {
            let p = &mut *params.as_mut_ptr();
            p.extradata = av_mallocz(headers.len() + PADDING).cast();
            if p.extradata.is_null() {
                return Err(none());
            }
            p.extradata
                .copy_from_nonoverlapping(headers.as_ptr(), headers.len());
            p.extradata_size = size;
            (p.width, p.height) = (width, height);
            p.color_primaries = AVColorPrimaries::AVCOL_PRI_BT709;
            p.color_trc = AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            p.color_space = AVColorSpace::AVCOL_SPC_BT709;
            p.color_range = AVColorRange::AVCOL_RANGE_MPEG;
        }
        Ok(Params(params))
    }
}

/// `packet`, `dur` long, as the ring keeps it.
pub(crate) fn kept(packet: ffmpeg::Packet, dur: i64) -> Result<Pkt, String> {
    let pts = packet.pts().ok_or("FFmpeg gave a packet without a time")?;
    Ok(Pkt {
        pts,
        dts: packet.dts().unwrap_or(pts),
        dur,
        key: packet.is_key(),
        bytes: packet.size() + PADDING,
        payload: Packet(Arc::new(packet)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pts: Option<i64>) -> ffmpeg::Packet {
        let mut packet = ffmpeg::Packet::copy(&[1, 2, 3]);
        packet.set_pts(pts);
        packet.set_flags(ffmpeg::packet::Flags::KEY);
        packet
    }

    #[test]
    fn the_ring_gets_a_packet_with_its_time_and_the_memory_it_holds() {
        let pkt = kept(packet(Some(120)), 1).ok().unwrap();
        assert_eq!((pkt.pts, pkt.dts, pkt.dur, pkt.key), (120, 120, 1, true));
        assert_eq!(pkt.bytes, 3 + 64);
        assert!(kept(packet(None), 1).is_err());
    }

    #[test]
    fn a_picture_from_elsewhere_has_what_a_file_needs() {
        let pkt = picture(&[0, 0, 0, 1, 0x65], 7, true).ok().unwrap();
        assert_eq!((pkt.pts, pkt.dur, pkt.key, pkt.bytes), (7, 1, true, 5 + 64));
        assert!(!picture(&[0, 0, 0, 1, 0x41], 8, false).ok().unwrap().key);

        let params = Params::h264(&[1, 2, 3], 64, 48).ok().unwrap();
        // SAFETY: the parameters live until the end of the test, and so do their headers.
        let (size, headers) = unsafe {
            let p = &*params.0.as_ptr();
            let headers = std::slice::from_raw_parts(p.extradata, p.extradata_size as usize);
            ((p.width, p.height), headers)
        };
        assert_eq!((size, headers), ((64, 48), &[1, 2, 3][..]));
        assert!(Params::h264(&[], u32::MAX, 48).is_err());
    }

    #[test]
    fn a_clone_shares_the_bytes() {
        let pkt = kept(packet(Some(0)), 1).ok().unwrap();
        let data = |p: &Packet| p.0.data().unwrap().as_ptr();
        assert_eq!(data(&pkt.payload), data(&pkt.payload.clone()));
    }
}
