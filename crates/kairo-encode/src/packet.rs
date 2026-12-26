// SPDX-License-Identifier: GPL-3.0-or-later
//! Encoded packets, and a track's parameters. The engine keeps both and passes them on; only this
//! crate looks inside.

#![cfg(windows)]

use std::sync::Arc;

use ffmpeg_next as ffmpeg;
use kairo_core::ring;

/// Bytes FFmpeg adds behind every packet's data (`AV_INPUT_BUFFER_PADDING_SIZE`).
#[cfg_attr(not(test), expect(dead_code, reason = "M3's PRs 4 and 5 use it"))]
const PADDING: usize = ffmpeg_sys_next::AV_INPUT_BUFFER_PADDING_SIZE as usize;

/// An encoded packet. A clone shares its bytes, so a clip can be taken out of the ring by adding
/// references.
#[derive(Clone)]
#[cfg_attr(not(test), expect(dead_code, reason = "M3's PR 5 reads it"))]
pub struct Packet(pub(crate) Arc<ffmpeg::Packet>);

/// How a track is encoded: what its file needs to know besides the packets.
#[derive(Clone)]
#[expect(dead_code, reason = "M3's PR 5 reads it")]
pub struct Params(pub(crate) ffmpeg::codec::Parameters);

/// A packet as the replay ring keeps it.
pub type Pkt = ring::Pkt<Packet>;

/// `packet`, `dur` long, as the ring keeps it.
#[cfg_attr(not(test), expect(dead_code, reason = "M3's PRs 4 and 5 use it"))]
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
    fn a_clone_shares_the_bytes() {
        let pkt = kept(packet(Some(0)), 1).ok().unwrap();
        let data = |p: &Packet| p.0.data().unwrap().as_ptr();
        assert_eq!(data(&pkt.payload), data(&pkt.payload.clone()));
    }
}
