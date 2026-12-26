// SPDX-License-Identifier: GPL-3.0-or-later
//! The picture's encoder: H.264 through FFmpeg, with AMD's encoder or Windows' own
//! (docs/research/15-implementation-cookbook.md §4.3 to §4.5).
//!
//! A session is a [`FramePool`] and a [`VideoEncoder`], made together by [`open_video`]. Each frame
//! has its tick as its time, in units of one picture (`kairo_core::timeline`), and so has the
//! packet that comes of it. There are no B-frames, so packets come in the order of the ticks, and
//! `pts` and `dts` are the same.
//!
//! **The encoder never hears of a gap.** On hold there are no ticks, and that is hours when the PC
//! sleeps. After an hour without pictures, Windows' encoder gave them a twelfth of their bits from
//! then on [measured on GitHub's machine]. So its own time only counts the pictures, and each packet
//! gets its tick back here.
//!
//! **Threads.** [`open_video`] runs on the encoder's own thread, and [`VideoEncoder`] never leaves
//! it: starting AMD's encoder takes a while and may hang, and Media Foundation has to be ended on
//! the thread that started it (`mf_utils.c`). That thread does nothing else with COM, holds no
//! [`GpuLock`], and passes the pool on to the video thread.
//!
//! **A driver that hangs.** No call into one can be ended, so whoever waits for this thread needs a
//! limit of their own:
//!
//! - [`open_video`]: FFmpeg starts AMD's encoder under a lock that the whole process shares
//!   (`avcodec_open2`). Once a start hangs, every later one hangs behind it, until the program is
//!   started again. Windows' encoder and AAC don't take that lock and still open. So after AMD's
//!   encoder hung there, go straight to [`Encoder::MediaFoundation`].
//! - [`VideoEncoder::encode`] and [`VideoEncoder::finish`]: once the graphics card is lost, they may
//!   never return, and the thread may keep a whole core busy, since FFmpeg asks AMD's driver for a
//!   packet again and again (`amfenc.c`).
//!
//! **FFmpeg's log** goes to the console, and a program with a window has none. FFmpeg's error codes
//! alone say little: for a PC without AMD's driver, "Unknown error occurred". So while a call of
//! ours runs, the errors that FFmpeg logs on that thread become part of our own error. For that it
//! needs a log function for the whole process, and there is only one of those. Ours hands every
//! line on to FFmpeg's own, so for everybody else in the process nothing changes, and no other
//! crate of Kairo's sets one.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::ptr;
use std::sync::{Arc, Once};

use ffmpeg_next as ffmpeg;
use ffmpeg_sys_next::{
    AV_CODEC_FLAG_FRAME_DURATION, AV_CODEC_FLAG_GLOBAL_HEADER, AV_INPUT_BUFFER_PADDING_SIZE,
    AV_LOG_ERROR, av_log_default_callback, av_log_format_line2, av_log_set_callback, av_mallocz,
    avcodec_parameters_from_context, va_list,
};
use kairo_gpu::Gpu;
use kairo_gpu::lock::GpuLock;

use crate::error::text;
use crate::hw::{self, Frame, FramePool, Ref};
use crate::options;
use crate::packet::{Params, Pkt, kept};
use crate::settings::{Encoder, Frames, VideoSettings};

/// Opens an encoder session, on the thread that will use it. It may never return, so wait for it
/// with a limit, and don't ask for AMD's encoder again after that (see this module's text).
///
/// `gpu` is the device that the pictures are on, or that AMD's encoder should use. Windows'
/// encoder in software needs none and ignores it.
pub fn open_video(
    gpu: &Gpu,
    lock: &Arc<GpuLock>,
    s: &VideoSettings,
) -> Result<(FramePool, VideoEncoder), String> {
    options::check(s)?;
    let device = match (s.encoder, s.frames) {
        (Encoder::MediaFoundation, Frames::Memory) => None,
        _ => Some(hw::device(gpu, lock)?),
    };
    let for_textures = device.as_ref().filter(|_| s.frames == Frames::Textures);
    let pool = FramePool::new(for_textures, s.size)?;
    let encoder = VideoEncoder::open(device.as_ref(), pool.textures(), s)?;
    Ok((pool, encoder))
}

/// An encoder session. It stays on its thread.
pub struct VideoEncoder {
    encoder: ffmpeg::encoder::video::Encoder,
    options: Vec<(String, String)>,
    params: Option<Params>,
    /// The pictures whose packets aren't out yet, in their order.
    inside: VecDeque<Inside>,
    /// How many pictures went in, and so the encoder's own time of the next one.
    sent: i64,
    /// The last tick that went in.
    last: Option<i64>,
    left_out: usize,
    state: State,
    its_thread: PhantomData<*const ()>,
}

/// A picture whose packet isn't out yet.
struct Inside {
    /// Its time as the encoder knows it.
    number: i64,
    tick: i64,
    /// What has to stay of it until then, only to be there.
    _picture: Option<Frame>,
}

/// How far a session is.
enum State {
    Running,
    Finished,
    Failed,
}

impl VideoEncoder {
    /// Opens the encoder that `s` asks for, for pictures from `textures`, or for ones in memory on
    /// `device`, if it needs one.
    fn open(
        device: Option<&Ref>,
        textures: Option<&Ref>,
        s: &VideoSettings,
    ) -> Result<VideoEncoder, String> {
        let name = match s.encoder {
            Encoder::Amf => "h264_amf",
            Encoder::MediaFoundation => "h264_mf",
        };
        let codec = ffmpeg::encoder::find_by_name(name)
            .ok_or_else(|| format!("this FFmpeg has no {name}"))?;
        let context = ffmpeg::codec::Context::new_with_codec(codec);
        let mut video = context.encoder().video().map_err(text)?;
        // At most 120.
        let hz = s.rate.hz() as i32;
        video.set_width(s.size.0);
        video.set_height(s.size.1);
        video.set_time_base((1, hz));
        video.set_frame_rate(Some((hz, 1)));
        video.set_format(match s.frames {
            Frames::Textures => ffmpeg::format::Pixel::D3D11,
            Frames::Memory => ffmpeg::format::Pixel::NV12,
        });
        // SAFETY: the encoder is ours and not open yet. FFmpeg gives the reference back itself.
        unsafe {
            let raw = video.as_mut_ptr();
            // The headers go into the file's own place for them, and a picture's length reaches
            // the encoder. The flags that are there by default stay.
            (*raw).flags |= (AV_CODEC_FLAG_GLOBAL_HEADER | AV_CODEC_FLAG_FRAME_DURATION) as c_int;
            // Textures bring their device along. Without them, AMF gets this one, or it would take
            // the first card that it finds.
            if let Some(textures) = textures {
                (*raw).hw_frames_ctx = textures.share()?;
            } else if let Some(device) = device {
                (*raw).hw_device_ctx = device.share()?;
            }
        }

        let list = options::list(s);
        options::set(&mut video, &list)?;
        options::read_back(&video, &list)?;
        let encoder = call(&format!("FFmpeg can't open {name}"), || {
            video.open_as(codec)
        })?;
        Ok(VideoEncoder {
            options: options::read_back(&encoder, &list)?,
            encoder,
            params: None,
            inside: VecDeque::new(),
            sent: 0,
            last: None,
            left_out: 0,
            state: State::Running,
            its_thread: PhantomData,
        })
    }

    /// Encodes `frame` at `tick`, which is higher than the last one, and adds the packets that
    /// are ready to `out`. The encoder keeps some pictures to itself first, so that may be none,
    /// or later more than one.
    ///
    /// It waits while AMD's encoder has too many pictures, and for as long as a driver hangs.
    ///
    /// A frame or a tick that doesn't belong here is an error and changes nothing. After any other
    /// error the session is over: this and [`VideoEncoder::finish`] only give errors from then on,
    /// so drop it. FFmpeg itself would go on. But it still counts a texture that AMD's driver
    /// refused as inside, and after four of those `finish` would never return (`amfenc.c`).
    pub fn encode(&mut self, frame: Frame, tick: i64, out: &mut Vec<Pkt>) -> Result<(), String> {
        match self.state {
            State::Running => {}
            State::Finished => return Err("a picture after the end".to_owned()),
            State::Failed => return Err(FAILED.to_owned()),
        }
        if let Some(last) = self.last.filter(|&last| tick <= last) {
            return Err(format!("a picture for tick {tick} after tick {last}"));
        }
        if !frame.is_for(&self.encoder) {
            return Err("a picture of another encoder session".to_owned());
        }
        let picture = frame.at(self.sent)?;

        // It stays like that unless all of this goes well.
        self.state = State::Failed;
        call("the encoder won't take a picture", || {
            self.encoder.send_frame(&picture)
        })?;
        self.last = Some(tick);
        self.inside.push_back(Inside {
            number: self.sent,
            tick,
            _picture: frame.until_its_packet(),
        });
        self.sent += 1;
        self.receive(out)?;
        self.state = State::Running;
        Ok(())
    }

    /// Ends the stream, and adds the packets that are still missing to `out`. If some never come,
    /// that is an error. Call it before the encoder goes, unless it has failed: AMF's pictures
    /// that are still inside when FFmpeg closes it are never freed (`amfenc.c`).
    pub fn finish(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
        match self.state {
            State::Running => {}
            State::Finished => return Ok(()),
            State::Failed => return Err(FAILED.to_owned()),
        }
        self.state = State::Failed;
        call("the encoder won't end", || self.encoder.send_eof())?;
        self.receive(out)?;
        let missing = self.inside.len();
        if missing > 0 {
            self.left_out += missing;
            return Err(format!(
                "the encoder left out {missing} of the last pictures"
            ));
        }
        self.state = State::Finished;
        Ok(())
    }

    /// How the stream is encoded, for its file. None before the first packet: Windows' encoders
    /// may give their headers that late.
    pub fn params(&self) -> Option<Params> {
        self.params.clone()
    }

    /// How many pictures went in and never came out, so that their ticks have no packet. One counts
    /// as soon as that is certain: at the next packet, or at the end. With AMD's encoder the next
    /// packet is an error instead, because FFmpeg has lost count by then (`amfenc.c`).
    pub fn left_out(&self) -> usize {
        self.left_out
    }

    /// The options, as they were read back from the open encoder.
    pub fn options(&self) -> Vec<(String, String)> {
        self.options.clone()
    }

    /// Adds every packet that is ready to `out`.
    fn receive(&mut self, out: &mut Vec<Pkt>) -> Result<(), String> {
        loop {
            let mut packet = ffmpeg::Packet::empty();
            let ready = call("the encoder failed", || {
                match self.encoder.receive_packet(&mut packet) {
                    Ok(()) => Ok(true),
                    Err(ffmpeg::Error::Eof) => Ok(false),
                    Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                        Ok(false)
                    }
                    Err(error) => Err(error),
                }
            })?;
            if !ready {
                return Ok(());
            }
            out.push(self.keep(packet)?);
        }
    }

    /// `packet` as the ring keeps it, at its tick, and the pictures up to it back to the pool.
    fn keep(&mut self, mut packet: ffmpeg::Packet) -> Result<Pkt, String> {
        if self.params.is_none() {
            self.params = Some(self.read_params(&packet)?);
        }
        let pts = packet.pts().ok_or("FFmpeg gave a packet without a time")?;
        let dts = packet.dts().unwrap_or(pts);
        let at = self.inside.iter().position(|one| one.number == pts);
        let Some(at) = at.filter(|_| pts == dts) else {
            // FFmpeg takes AMF's `dts` from the oldest picture that has no packet (`amfenc.c`), so
            // this is also what one looks like that AMD's encoder left out.
            return Err(format!("a packet out of order, for picture {pts} at {dts}"));
        };
        // Packets come in the order of the pictures, so the ones before it never will.
        self.left_out += at;
        let tick = self.inside.drain(..=at).next_back().map(|one| one.tick);
        packet.set_pts(tick);
        packet.set_dts(tick);
        kept(packet, 1)
    }

    /// How the stream is encoded, at its `first` packet.
    fn read_params(&self, first: &ffmpeg::Packet) -> Result<Params, String> {
        let mut params = ffmpeg::codec::Parameters::new();
        // SAFETY: only hands the pointer out.
        let raw = unsafe { params.as_mut_ptr() };
        call("the encoder's parameters", || {
            // SAFETY: both are ours, and FFmpeg copies what it needs.
            code(unsafe { avcodec_parameters_from_context(raw, self.encoder.as_ptr()) })
        })?;
        // SAFETY: ours, and filled in.
        if unsafe { (*raw).extradata_size } == 0 {
            // Some cards' encoders give Windows no headers besides the stream's (`mfenc.c`).
            let headers = headers(first.data().unwrap_or_default());
            if headers.is_empty() {
                return Err("the encoder's first packet has no headers".to_owned());
            }
            // SAFETY: FFmpeg frees it together with the parameters, so it is FFmpeg's memory. The
            // zeros that must follow the headers are there from the start.
            unsafe {
                let copy = av_mallocz(headers.len() + AV_INPUT_BUFFER_PADDING_SIZE as usize);
                if copy.is_null() {
                    return Err("FFmpeg has no memory left".to_owned());
                }
                ptr::copy_nonoverlapping(headers.as_ptr(), copy.cast(), headers.len());
                (*raw).extradata = copy.cast();
                (*raw).extradata_size = headers.len() as c_int;
            }
        }
        Ok(Params(params))
    }
}

/// What a session says to everything after its first error.
const FAILED: &str = "the encoder has failed before";

/// The parameter sets of an H.264 packet, SPS and PPS, as FFmpeg's `extradata` has them.
fn headers(packet: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    for nal in nals(packet) {
        if matches!(nal.first().map(|first| first & 0x1F), Some(7 | 8)) {
            headers.extend([0, 0, 0, 1]);
            headers.extend(nal);
        }
    }
    headers
}

/// The NAL units of an H.264 packet, each of which comes after the bytes 0, 0, 1 (H.264, Annex B).
fn nals(packet: &[u8]) -> Vec<&[u8]> {
    let codes = packet.windows(3).enumerate();
    let starts: Vec<usize> = codes
        .filter(|(_, bytes)| *bytes == [0, 0, 1])
        .map(|(at, _)| at + 3)
        .collect();
    let ends = starts.iter().skip(1).map(|next| next - 3);
    let pairs = starts.iter().zip(ends.chain([packet.len()]));
    pairs
        .map(|(&start, end)| {
            let mut nal = &packet[start..end];
            // Zeros after it belong to the next one's start.
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            nal
        })
        .collect()
}

/// What an FFmpeg function returned, as a result.
pub(crate) fn code(code: c_int) -> Result<(), ffmpeg::Error> {
    if code < 0 { Err(code.into()) } else { Ok(()) }
}

/// Calls FFmpeg. An error says `what` was asked for, FFmpeg's word for the error, and what it
/// logged about it on this thread.
pub(crate) fn call<T>(
    what: &str,
    into_ffmpeg: impl FnOnce() -> Result<T, ffmpeg::Error>,
) -> Result<T, String> {
    static LISTENING: Once = Once::new();
    // SAFETY: `listen` is there for good and may be called from any thread. FFmpeg swaps its log
    // function in one step (log.c).
    LISTENING.call_once(|| unsafe { av_log_set_callback(Some(listen)) });

    HEARD.set(Some(String::new()));
    let result = into_ffmpeg();
    let heard = HEARD.take().unwrap_or_default();
    result.map_err(|error| match heard.as_str() {
        "" => format!("{what}: {}", text(error)),
        heard => format!("{what}: {} ({heard})", text(error)),
    })
}

/// The most bytes of FFmpeg's log in one error.
const MOST_HEARD: usize = 300;

thread_local! {
    /// The errors that FFmpeg has logged during the call that this thread is making, if it is.
    static HEARD: Cell<Option<String>> = const { Cell::new(None) };
}

/// FFmpeg's log function: keeps an error for [`call`], and does what FFmpeg's own does.
unsafe extern "C" fn listen(of: *mut c_void, level: c_int, format: *const c_char, words: va_list) {
    // The other bits are a colour (log.h). A thread that is ending has no `HEARD` any more.
    if level & 0xFF <= AV_LOG_ERROR {
        let _ = HEARD.try_with(|heard| {
            let Some(mut errors) = heard.take() else {
                return;
            };
            // SAFETY: FFmpeg's own arguments.
            let line = unsafe { line(of, level, format, words) };
            // Nothing that looks like a path (CLAUDE.md, Privacy).
            let path = line.contains('\\') || line.contains(":/");
            if !path && !line.is_empty() && errors.len() + line.len() <= MOST_HEARD {
                if !errors.is_empty() {
                    errors.push_str("; ");
                }
                errors.push_str(&line);
            }
            heard.set(Some(errors));
        });
    }
    // SAFETY: FFmpeg's own arguments. On 64-bit Windows `words` is a plain pointer to them, so
    // `line` hasn't used them up.
    unsafe { av_log_default_callback(of, level, format, words) };
}

/// One line of FFmpeg's log, without the name and address of who wrote it.
///
/// # Safety
///
/// The arguments are the ones that FFmpeg gave its log function.
unsafe fn line(of: *mut c_void, level: c_int, format: *const c_char, words: va_list) -> String {
    let (mut line, mut prefix) = ([0; MOST_HEARD], 0);
    let len = line.len() as c_int;
    // SAFETY: as the caller promises. FFmpeg writes no more than `len` bytes and ends them with a
    // zero.
    let line = unsafe {
        av_log_format_line2(
            of,
            level,
            format,
            words,
            line.as_mut_ptr(),
            len,
            &mut prefix,
        );
        CStr::from_ptr(line.as_ptr())
    };
    line.to_string_lossy().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
    use std::thread;

    use ffmpeg_sys_next::{
        AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic, av_log,
    };
    use kairo_core::testsig::{Load, Options, Patches, Pattern, Scene, Size};
    use kairo_core::timeline::FrameRate;
    use kairo_gpu::nv12::Nv12;
    use kairo_verify::analyze::{self, Geometry, bars};
    use kairo_verify::decode::{Planes, synthetic};
    use kairo_verify::h264::{ParamSets, Pps, Sps, nal_type, parse_slice_header};

    use super::*;
    use crate::hw::MOST_PICTURES;

    mod stand_in;

    /// Windows' encoder in software, which needs no graphics card.
    const SOFTWARE: VideoSettings = VideoSettings {
        encoder: Encoder::MediaFoundation,
        frames: Frames::Memory,
        size: (1920, 1080),
        rate: FrameRate::Fps60,
        bit_rate: 12_000_000,
        peak: 20_000_000,
    };
    const SMALL: VideoSettings = VideoSettings {
        size: (1280, 720),
        bit_rate: 8_000_000,
        peak: 12_000_000,
        ..SOFTWARE
    };
    /// The same with the card's own encoder, which GitHub's machine doesn't have.
    const CARD: VideoSettings = VideoSettings {
        frames: Frames::Textures,
        ..SMALL
    };

    /// One test with an encoder at a time. Media Foundation is the whole process's, and FFmpeg ends
    /// it once too often when it finds no encoder (`mf_utils.c`, then `mfenc.c`).
    fn alone() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(s: &VideoSettings) -> Result<(FramePool, VideoEncoder), String> {
        open_video(&Gpu::software().unwrap(), &GpuLock::new(), s)
    }

    /// Draws the harness's test picture number `number`.
    fn draw(frame: &mut Frame, s: &VideoSettings, number: u64, load: Load) {
        let options = Options {
            pattern: Pattern::Full,
            nominal_fps: s.rate.hz() as u32,
            run_tag: 7,
            load,
            patches: Patches::Sdr,
        };
        let size = Size::new(s.size.0, s.size.1).unwrap();
        let picture = synthetic::render(&Scene::new(size, number, &options).unwrap()).unwrap();
        let colours = picture.cb.iter().zip(&picture.cr);
        let colours = colours.flat_map(|(&cb, &cr)| [cb, cr]).collect();
        fill(frame, picture.width, picture.y, colours);
    }

    /// Fills `frame` with these planes, which have `width` bytes a row: Y, then U and V in turns.
    fn fill(frame: &mut Frame, width: usize, y: Vec<u8>, uv: Vec<u8>) {
        match frame.nv12().unwrap() {
            Nv12::Memory {
                y: to_y,
                y_stride,
                uv: to_uv,
                uv_stride,
            } => {
                for (to, stride, from) in [(to_y, y_stride, y), (to_uv, uv_stride, uv)] {
                    for (to, from) in to.chunks_mut(stride).zip(from.chunks(width)) {
                        to[..width].copy_from_slice(from);
                    }
                }
            }
            Nv12::Texture { texture, slice } => {
                let both = [y, uv].concat();
                // SAFETY: the planes have the texture's size, with `width` bytes a row, and the
                // device protects each call by itself (`Gpu`).
                unsafe {
                    let context = texture.GetDevice().unwrap().GetImmediateContext().unwrap();
                    let (from, row) = (both.as_ptr().cast(), width as u32);
                    context.UpdateSubresource(texture, slice, None, from, row, 0);
                }
            }
        }
    }

    /// What a session gave.
    struct Recording {
        s: VideoSettings,
        first: i64,
        /// The number of the picture that each tick shows.
        shown: Vec<u64>,
        pkts: Vec<Pkt>,
        params: Params,
        /// The most pictures that were inside after one went in.
        inside: usize,
    }

    /// Records `ticks` ticks from `first` on. The picture changes every `every` ticks, and shows
    /// the number of the tick it came at.
    fn record(s: VideoSettings, first: i64, ticks: i64, every: i64, load: Load) -> Recording {
        record_beside(s, first, ticks, every, load, |_| {})
    }

    /// The same, and calls `other` after each tick, with how many there were before it.
    fn record_beside(
        s: VideoSettings,
        first: i64,
        ticks: i64,
        every: i64,
        load: Load,
        other: impl Fn(i64),
    ) -> Recording {
        let (pool, mut encoder) = open(&s).unwrap();
        assert!(encoder.params().is_none());
        let (mut shown, mut pkts, mut inside) = (Vec::new(), Vec::new(), 0);
        let (mut picture, mut number) = (pool.take().unwrap(), 0);
        for at in 0..ticks {
            if at % every == 0 {
                (picture, number) = (pool.take().unwrap(), (first + at) as u64);
                draw(&mut picture, &s, number, load);
            }
            encoder
                .encode(picture.again(), first + at, &mut pkts)
                .unwrap();
            shown.push(number);
            inside = inside.max(encoder.inside.len());
            assert_eq!(encoder.params().is_some(), !pkts.is_empty());
            other(at);
        }
        encoder.finish(&mut pkts).unwrap();
        assert_eq!((encoder.inside.len(), encoder.left_out()), (0, 0));
        let params = encoder.params().unwrap();
        Recording {
            s,
            first,
            shown,
            pkts,
            params,
            inside,
        }
    }

    impl Recording {
        /// Holds the packets against what the ring and the file need of them: one for each tick,
        /// a keyframe every second that starts anew, and no B-frames.
        fn check(&self) {
            assert_eq!(self.pkts.len(), self.shown.len());
            let mut sets = ParamSets::default();
            let (sps, _) = self.headers(&mut sets);
            assert_eq!((sps.width, sps.height), self.s.size);
            // High
            assert_eq!(sps.profile_idc, 100);

            for (at, pkt) in (0..).zip(&self.pkts) {
                assert_eq!((pkt.pts, pkt.dts), (self.first + at, self.first + at));
                assert_eq!(pkt.dur, 1);
                let key = at % self.s.rate.hz() == 0;
                assert_eq!(pkt.key, key, "packet {at}");
                let data = pkt.payload.0.data().unwrap();
                // Headers in the stream itself have to be the file's.
                let own = headers(data);
                assert!(own.is_empty() || own == headers(self.extradata()));
                let slices: Vec<&[u8]> = nals(data)
                    .into_iter()
                    .filter(|nal| matches!(nal_type(nal), Some(1 | 5)))
                    .collect();
                assert!(!slices.is_empty(), "packet {at}");
                for slice in slices {
                    // 5 is an IDR picture, with which a clip can start. P is 0, and I is 2.
                    assert_eq!(nal_type(slice), Some(if key { 5 } else { 1 }));
                    let header = parse_slice_header(slice, &sets).unwrap();
                    assert_eq!(header.slice_type, if key { 2 } else { 0 }, "packet {at}");
                }
            }
        }

        fn extradata(&self) -> &[u8] {
            // SAFETY: the parameters are there, and `extradata` is that long.
            unsafe {
                let params = &*self.params.0.as_ptr();
                let size = params.extradata_size as usize;
                std::slice::from_raw_parts(params.extradata, size)
            }
        }

        /// Reads the headers in `params` into `sets`, and holds the other things in there against
        /// what the file needs.
        fn headers(&self, sets: &mut ParamSets) -> (Sps, Pps) {
            let (mut sps, mut pps) = (None, None);
            for nal in nals(self.extradata()) {
                match nal_type(nal) {
                    Some(7) => sps = sets.add_sps(nal).cloned(),
                    Some(8) => pps = sets.add_pps(nal).copied(),
                    other => panic!("a NAL of type {other:?} in the headers"),
                }
            }

            // SAFETY: the parameters are there.
            let params = unsafe { &*self.params.0.as_ptr() };
            let size = (params.width as u32, params.height as u32);
            assert_eq!(size, self.s.size);
            let (primaries, trc, space) = (
                AVColorPrimaries::AVCOL_PRI_BT709,
                AVColorTransferCharacteristic::AVCOL_TRC_BT709,
                AVColorSpace::AVCOL_SPC_BT709,
            );
            assert_eq!(params.color_range, AVColorRange::AVCOL_RANGE_MPEG);
            assert_eq!(params.color_primaries, primaries);
            assert_eq!((params.color_trc, params.color_space), (trc, space));
            (sps.unwrap(), pps.unwrap())
        }

        /// Decodes everything, and gives the picture of each tick to `look`, with the tick and the
        /// number of the picture that it should be.
        fn decode(&self, mut look: impl FnMut(i64, u64, &Planes<'_>)) {
            let mut wanted = (self.first..).zip(&self.shown);
            let params = self.params.clone().0;
            let context = ffmpeg::codec::Context::from_parameters(params).unwrap();
            let mut decoder = context.decoder().video().unwrap();
            let mut picture = ffmpeg::frame::Video::empty();
            let (width, height) = (self.s.size.0 as usize, self.s.size.1 as usize);
            let packets = self.pkts.iter().map(|pkt| Some(&*pkt.payload.0));
            for packet in packets.chain([None]) {
                match packet {
                    Some(packet) => decoder.send_packet(packet).unwrap(),
                    None => decoder.send_eof().unwrap(),
                }
                while decoder.receive_frame(&mut picture).is_ok() {
                    assert_eq!(picture.format(), ffmpeg::format::Pixel::YUV420P);
                    let plane = |at| (picture.data(at), picture.stride(at));
                    let ((y, y_stride), (cb, stride), (cr, _)) = (plane(0), plane(1), plane(2));
                    let planes =
                        Planes::new((width, height), (y, y_stride), (cb, cr, stride)).unwrap();
                    let (tick, &drawn) = wanted.next().unwrap();
                    assert_eq!(picture.pts(), Some(tick));
                    look(tick, drawn, &planes);
                }
            }
            assert_eq!(wanted.next(), None);
        }

        /// Decodes everything: every picture has to show the tick it was drawn for, in the right
        /// colours. The worst one's likeness to what was drawn, in dB.
        fn check_pictures(&self) -> f64 {
            let (width, height) = self.s.size;
            let geometry = Geometry::new(width, height).unwrap();
            let bands = bars::Bands::new(width as usize, height as usize).unwrap();
            let mut worst = f64::INFINITY;
            self.decode(|tick, drawn, planes| {
                let code = analyze::read(&geometry, planes).code.unwrap();
                assert_eq!(u64::from(code.frame24), drawn % (1 << 24), "tick {tick}");
                let judged = bars::judge(&bands, &bands.sums(planes).unwrap(), drawn);
                let score = judged.score.min();
                assert!(score > judged.best_other.1, "tick {tick}");
                worst = worst.min(score);
            });
            worst
        }
    }

    /// The whole way with the harness's test picture.
    #[test]
    fn the_pictures_that_come_out_are_the_ones_that_went_in() {
        let _alone = alone();
        for (size, rate, bit_rate) in [
            ((1920, 1080), FrameRate::Fps60, 12_000_000),
            ((1366, 768), FrameRate::Fps60, 8_000_000),
            ((1280, 720), FrameRate::Fps120, 8_000_000),
            ((1280, 720), FrameRate::Fps30, 5_000_000),
        ] {
            let s = VideoSettings {
                size,
                rate,
                bit_rate,
                peak: bit_rate * 3 / 2,
                ..SOFTWARE
            };
            // Any tick may be the first one of a session, such as after a new start.
            let recording = record(s, 1_000_003, rate.hz() * 2 + 10, 5, Load::Scroll);
            recording.check();
            let worst = recording.check_pictures();
            let (_, pps) = recording.headers(&mut ParamSets::default());
            let with_headers = |pkt: &&Pkt| !headers(pkt.payload.0.data().unwrap()).is_empty();
            eprintln!(
                "{size:?} at {}: the worst picture {worst:.1} dB; {} inside; CABAC: {}; \
                 headers in {} packets",
                rate.hz(),
                recording.inside,
                pps.cabac,
                recording.pkts.iter().filter(with_headers).count(),
            );
            assert!(worst > 30.0);
        }
    }

    /// With far too few bits for a picture of new noise each time, it looks worse, but none is
    /// missing.
    #[test]
    fn every_tick_has_its_packet_at_a_rate_that_is_too_low() {
        let _alone = alone();
        let s = VideoSettings {
            bit_rate: 500_000,
            peak: 750_000,
            ..SOFTWARE
        };
        record(s, 0, 70, 2, Load::Churn).check();
    }

    #[test]
    fn the_options_are_the_ones_that_the_encoder_holds() {
        let _alone = alone();
        let (_pool, encoder) = open(&SOFTWARE).unwrap();
        let options = encoder.options();
        eprintln!("{options:?}");
        assert_eq!(options.len(), options::list(&SOFTWARE).len());
        for (name, value) in [("rate_control", "pc_vbr"), ("g", "60"), ("bf", "0")] {
            assert!(options.contains(&(name.to_owned(), value.to_owned())));
        }
    }

    /// The engine tries the encoders one after the other on the same thread, until one opens
    /// (docs/milestones/M3.md). On a PC without a card that can encode, it is the last one.
    #[test]
    fn a_pc_without_an_encoder_gets_errors_and_then_windows_own() {
        let _alone = alone();
        for (encoder, frames) in [
            (Encoder::Amf, Frames::Textures),
            (Encoder::Amf, Frames::Memory),
            (Encoder::MediaFoundation, Frames::Textures),
        ] {
            let s = VideoSettings {
                encoder,
                frames,
                ..SOFTWARE
            };
            let error = open(&s).err().unwrap();
            eprintln!("{encoder:?} with {frames:?}: {error}");
            // Past the device, as far as FFmpeg goes without one.
            if let Err(error) = VideoEncoder::open(None, None, &s) {
                eprintln!("and without a device: {error}");
                assert!(error.starts_with("FFmpeg can't open h264_"));
            } else {
                eprintln!("this PC has {encoder:?} for {frames:?}");
            }
        }
        for _ in 0..2 {
            record(SOFTWARE, 0, 5, 5, Load::None).check();
        }
    }

    /// After an encoder hung, its thread stays behind and a new session opens
    /// (docs/milestones/M3.md, PR 14), which looks for the card's encoder first. For each such
    /// attempt that finds none, FFmpeg ends Media Foundation once too often.
    #[test]
    fn a_session_goes_on_while_others_come_and_go() {
        let _alone = alone();
        let recording = record_beside(SMALL, 0, 240, 1, Load::Scroll, |at| {
            if at % 30 == 29 {
                let other = thread::spawn(|| {
                    drop(VideoEncoder::open(None, None, &CARD));
                    record(SMALL, 0, 5, 5, Load::None).check();
                });
                other.join().unwrap();
            }
        });
        recording.check();
        assert!(recording.check_pictures() > 30.0);
    }

    /// One after the other, each on a thread of its own, as the recorder has them. Some end as they
    /// should, some are given up in the middle, and some ask for a card's encoder that isn't there.
    /// None may leave its share of the lock behind.
    #[test]
    fn many_sessions_one_after_the_other() {
        let _alone = alone();
        let (gpu, lock) = (Gpu::software().unwrap(), GpuLock::new());
        let session = |ends: bool| {
            let (pool, mut encoder) = open_video(&gpu, &lock, &SMALL).unwrap();
            let mut out = Vec::new();
            for tick in 0..12 {
                encoder
                    .encode(pool.take().unwrap(), tick, &mut out)
                    .unwrap();
            }
            if ends {
                encoder.finish(&mut out).unwrap();
                assert!(out.iter().map(|pkt| pkt.pts).eq(0..12));
            }
        };
        for at in 0..40 {
            thread::scope(|scope| {
                let thread = scope.spawn(|| match at % 4 {
                    2 => {
                        drop(VideoEncoder::open(None, None, &CARD));
                        drop(open_video(&gpu, &lock, &CARD));
                    }
                    kind => session(kind != 1),
                });
                thread.join().unwrap();
            });
        }
        assert_eq!(Arc::strong_count(&lock), 1);
    }

    /// AMD's encoder takes up to 16 pictures in memory before FFmpeg waits for it. If the pool had
    /// to wait for their packets as well, one short pause would leave it with nothing to give.
    #[test]
    fn pictures_in_memory_are_free_again_before_their_packets_come() {
        let _alone = alone();
        let (pool, mut encoder) = open(&SMALL).unwrap();
        let mut out = Vec::new();
        for tick in 0..10 {
            encoder
                .encode(pool.take().unwrap(), tick, &mut out)
                .unwrap();
        }
        assert!(!encoder.inside.is_empty());
        let all: Vec<Frame> = (0..MOST_PICTURES).map_while(|_| pool.take().ok()).collect();
        assert_eq!(all.len(), MOST_PICTURES);
    }

    #[test]
    fn what_one_thread_draws_while_another_one_encodes_comes_out_right() {
        let _alone = alone();
        check_two_threads(SMALL, 360);
    }

    /// The recorder's two threads (docs/milestones/M3.md): one draws and never waits for the other,
    /// which encodes, and shows the last picture again for each tick that found no place. Each
    /// picture is one grey all over, so whatever is drawn into one that is still in use shows.
    fn check_two_threads(s: VideoSettings, last_tick: i64) {
        fn grey(number: u64) -> u8 {
            16 + (number * 29 % 220) as u8
        }
        let (send, frames) = mpsc::sync_channel::<(i64, Frame)>(3);
        let (give, take) = mpsc::channel();
        let encoder = thread::spawn(move || {
            let (pool, mut encoder) = open(&s).unwrap();
            give.send(pool).unwrap();
            let (mut pkts, mut last) = (Vec::new(), None::<Frame>);
            let mut next = 0;
            for (tick, frame) in frames {
                for missing in next..tick {
                    let again = last.as_ref().unwrap().again();
                    encoder.encode(again, missing, &mut pkts).unwrap();
                }
                encoder.encode(frame.again(), tick, &mut pkts).unwrap();
                (next, last) = (tick + 1, Some(frame));
            }
            encoder.finish(&mut pkts).unwrap();
            (pkts, encoder.params().unwrap())
        });

        let pool: FramePool = take.recv().unwrap();
        let (mut shown, mut last) = (Vec::new(), 0);
        let (width, pixels) = (s.size.0 as usize, (s.size.0 * s.size.1) as usize);
        for tick in 0..=last_tick {
            let mut frame = pool.take().unwrap();
            let y = vec![grey(tick as u64); pixels];
            fill(&mut frame, width, y, vec![128; pixels / 2]);
            // Drawing is much quicker than encoding. So half of the pictures wait for their place
            // here, or hardly any would get one.
            let went_in = match tick % 4 {
                0 | 1 => send.send((tick, frame)).is_ok(),
                _ => send.try_send((tick, frame)).is_ok(),
            };
            if went_in {
                last = tick as u64;
            }
            shown.push(last);
        }
        drop(send);
        let (pkts, params) = encoder.join().unwrap();

        let again = shown.windows(2).filter(|two| two[0] == two[1]).count();
        eprintln!(
            "{again} of {} ticks show the last picture again",
            shown.len()
        );
        assert!(again > 0);
        let recording = Recording {
            s,
            first: 0,
            shown,
            pkts,
            params,
            inside: 0,
        };
        recording.check();
        recording.decode(|tick, drawn, planes| {
            for at in 0..planes.height() {
                let row = planes.y_row(at);
                assert!(
                    row.iter().all(|y| y.abs_diff(grey(drawn)) <= 2),
                    "tick {tick}, row {at}"
                );
            }
        });
    }

    /// FFmpeg would go on after an error, and with AMD's encoder it might never come back.
    #[test]
    fn after_an_error_a_session_only_gives_errors() {
        let _alone = alone();
        let failed = Err(FAILED.to_owned());
        // FFmpeg takes no picture after the end, and no packet belongs to a tick that is unknown.
        let refuses = |encoder: &mut VideoEncoder| encoder.encoder.send_eof().unwrap();
        let forgets = |encoder: &mut VideoEncoder| encoder.inside.clear();
        for fail in [refuses, forgets] {
            for at_the_end in [false, true] {
                let (pool, mut encoder) = open(&SMALL).unwrap();
                let mut out = Vec::new();
                for tick in 0..10 {
                    encoder
                        .encode(pool.take().unwrap(), tick, &mut out)
                        .unwrap();
                }
                fail(&mut encoder);
                let first = if at_the_end {
                    encoder.finish(&mut out)
                } else {
                    encoder.encode(pool.take().unwrap(), 10, &mut out)
                };
                eprintln!("{first:?}");
                assert!(first.is_err() && first != failed);

                let had = out.len();
                for tick in 11..14 {
                    let answer = encoder.encode(pool.take().unwrap(), tick, &mut out);
                    assert_eq!(answer, failed);
                    assert_eq!(encoder.finish(&mut out), failed);
                }
                assert_eq!(out.len(), had);
            }
        }
        record(SMALL, 0, 5, 5, Load::None).check();
    }

    /// On hold nothing is encoded, and that is hours when the PC sleeps. Then come as many bits as
    /// before.
    #[test]
    fn after_a_night_without_pictures_they_look_as_good_as_before() {
        const NIGHT: i64 = 8 * 3_600;
        let _alone = alone();
        let s = VideoSettings {
            bit_rate: 25_000_000,
            peak: 40_000_000,
            ..SMALL
        };
        let hz = s.rate.hz();
        let (pool, mut encoder) = open(&s).unwrap();
        let pictures: Vec<Frame> = (0..10)
            .map(|number| {
                let mut picture = pool.take().unwrap();
                draw(&mut picture, &s, number, Load::Scroll);
                picture
            })
            .collect();
        let ticks = || (0..4 * hz).chain((NIGHT + 4) * hz..(NIGHT + 8) * hz);
        let mut out = Vec::new();
        for (tick, picture) in ticks().zip(pictures.iter().cycle()) {
            encoder.encode(picture.again(), tick, &mut out).unwrap();
        }
        encoder.finish(&mut out).unwrap();
        assert!(out.iter().map(|pkt| pkt.pts).eq(ticks()));

        let seconds: Vec<usize> = out
            .chunks(hz as usize)
            .map(|pkts| pkts.iter().map(|pkt| pkt.bytes * 8).sum())
            .collect();
        eprintln!("bits a second, with a night after the fourth: {seconds:?}");
        let (before, after) = seconds.split_at(4);
        for bits in after {
            assert!(before.iter().all(|had| bits * 4 > had * 3));
        }
    }

    /// As if FFmpeg had taken pictures of which no packet ever comes.
    #[test]
    fn a_picture_that_the_encoder_leaves_out_is_counted_and_an_error_if_it_was_the_last() {
        let _alone = alone();
        for last_too in [false, true] {
            let swallow = |encoder: &mut VideoEncoder, tick| {
                encoder.inside.push_back(Inside {
                    number: encoder.sent,
                    tick,
                    _picture: None,
                });
                encoder.sent += 1;
            };
            let (pool, mut encoder) = open(&SMALL).unwrap();
            let mut out = Vec::new();
            for tick in 0..20 {
                if tick == 5 || tick == 6 {
                    swallow(&mut encoder, tick);
                } else {
                    encoder
                        .encode(pool.take().unwrap(), tick, &mut out)
                        .unwrap();
                }
            }
            assert_eq!(encoder.left_out(), 2);
            if last_too {
                swallow(&mut encoder, 20);
            }
            assert_eq!(encoder.finish(&mut out).is_err(), last_too);
            assert_eq!(encoder.left_out(), if last_too { 3 } else { 2 });
            assert!(out.iter().map(|pkt| pkt.pts).eq((0..5).chain(7..20)));
        }
    }

    #[test]
    fn a_picture_that_doesn_t_belong_is_an_error_and_the_end_can_come_twice() {
        let _alone = alone();
        let (pool, mut encoder) = open(&SOFTWARE).unwrap();
        let other = FramePool::new(None, SMALL.size).unwrap();
        let mut out = Vec::new();
        let mut encode = |encoder: &mut VideoEncoder, pool: &FramePool, tick| {
            encoder.encode(pool.take().unwrap(), tick, &mut out)
        };
        assert!(encode(&mut encoder, &other, 4).is_err());
        assert_eq!(encode(&mut encoder, &pool, 5), Ok(()));
        assert!(encode(&mut encoder, &pool, 5).is_err());
        assert!(encode(&mut encoder, &pool, 4).is_err());
        // Ticks may be left out.
        assert_eq!(encode(&mut encoder, &pool, 9), Ok(()));

        assert_eq!(encoder.finish(&mut out), Ok(()));
        assert_eq!(encoder.finish(&mut out), Ok(()));
        let pts: Vec<i64> = out.iter().map(|pkt| pkt.pts).collect();
        assert_eq!(pts, [5, 9]);
        let late = encoder.encode(pool.take().unwrap(), 10, &mut out);
        assert!(late.is_err());

        // Frames that outlive their encoder and their pool.
        let frame = pool.take().unwrap();
        drop((pool, encoder));
        drop(frame);
    }

    #[test]
    fn a_session_without_a_picture_ends_too() {
        let _alone = alone();
        let (_pool, mut encoder) = open(&SOFTWARE).unwrap();
        let mut out = Vec::new();
        assert_eq!(encoder.finish(&mut out), Ok(()));
        assert!(out.is_empty() && encoder.params().is_none());
    }

    #[test]
    fn a_session_that_no_encoder_should_have_isn_t_opened() {
        let odd = VideoSettings {
            size: (1365, 768),
            ..SOFTWARE
        };
        let peak = VideoSettings {
            peak: options::MOST_PEAK + 1,
            ..SOFTWARE
        };
        assert!(open(&odd).is_err() && open(&peak).is_err());
    }

    #[test]
    fn headers_are_found_in_the_first_packet() {
        // A delimiter, an SPS, a PPS after a start code with more zeros, and an IDR picture.
        let packet = [
            &[0, 0, 0, 1, 0x09, 0x10][..],
            &[0, 0, 0, 1, 0x67, 100, 0, 0, 3, 1],
            &[0, 0, 0, 0, 1, 0x68, 0xEE],
            &[0, 0, 1, 0x65, 0x88, 0x80],
        ]
        .concat();
        let nals = nals(&packet);
        assert_eq!(nals.len(), 4);
        assert_eq!(nals[3], [0x65, 0x88, 0x80]);
        let expected = [
            &[0, 0, 0, 1, 0x67, 100, 0, 0, 3, 1][..],
            &[0, 0, 0, 1, 0x68, 0xEE],
        ]
        .concat();
        assert_eq!(headers(&packet), expected);
        assert!(headers(&[0, 0, 1, 0x41, 0x9A]).is_empty());
        assert!(headers(&[]).is_empty());
    }

    /// Logs `line` as FFmpeg does.
    fn log(level: c_int, line: &CStr) {
        // SAFETY: a format that takes one text, and the text.
        unsafe { av_log(ptr::null_mut(), level, c"%s\n".as_ptr(), line.as_ptr()) };
    }

    #[test]
    fn an_error_says_what_ffmpeg_logged_during_that_call() {
        let failing = |lines: &[(c_int, &CStr)]| {
            call("it failed", || {
                lines.iter().for_each(|(level, line)| log(*level, line));
                code(ffmpeg_sys_next::AVERROR_UNKNOWN)
            })
        };
        let error = |words: &str| Err(format!("it failed: Unknown error occurred{words}"));

        assert_eq!(failing(&[]), error(""));
        let (first, second) = ((AV_LOG_ERROR, c"no driver"), (AV_LOG_ERROR, c"no card"));
        assert_eq!(failing(&[first, second]), error(" (no driver; no card)"));
        let path = (AV_LOG_ERROR, c"C:\\Users\\somebody\\x.dll is missing");
        let warning = (AV_LOG_ERROR + 8, c"a warning");
        assert_eq!(failing(&[path, warning]), error(""));

        // Neither what was logged before, nor on another thread.
        log(AV_LOG_ERROR, c"somebody else's");
        let elsewhere = call("it failed", || {
            thread::spawn(|| log(AV_LOG_ERROR, c"another thread's"))
                .join()
                .unwrap();
            code(ffmpeg_sys_next::AVERROR_UNKNOWN)
        });
        assert_eq!(elsewhere, error(""));
        // And an error's words don't stay for the next one.
        assert_eq!(failing(&[]), error(""));
    }

    #[test]
    fn a_long_log_doesn_t_make_a_long_error() {
        let long = std::ffi::CString::new("x".repeat(200)).unwrap();
        let error = call("it failed", || {
            (0..3).for_each(|_| log(AV_LOG_ERROR, &long));
            code(ffmpeg_sys_next::AVERROR_UNKNOWN)
        });
        assert!(error.unwrap_err().len() < MOST_HEARD + 100);
    }
}
