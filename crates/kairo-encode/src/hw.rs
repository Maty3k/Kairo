// SPDX-License-Identifier: GPL-3.0-or-later
//! The pictures on their way to the encoder, as FFmpeg's frames: NV12 textures on the graphics
//! card, or memory (docs/research/15-implementation-cookbook.md §4.2).
//!
//! **Who may draw.** The video thread owns the [`FramePool`] and draws into a [`Frame`] that only
//! it knows. [`Frame::again`] makes a second frame of the same picture, and from then on nobody
//! draws into it. The pool hands a picture out again once all its frames are gone and FFmpeg has
//! let go of it as well.
//!
//! **Who goes last.** The encoder, the device that FFmpeg makes from ours for AMF, and every
//! texture hold on to FFmpeg's device, on two threads, so any of them may be the last. That
//! device calls the [`GpuLock`]. So it has its own share of the lock, and gives it back as the
//! very last thing it does.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Arc;

use ffmpeg_next as ffmpeg;
use ffmpeg_sys_next::{
    AVBufferRef, AVHWDeviceContext, AVHWDeviceType, AVHWFramesContext, AVPixelFormat,
    av_buffer_get_ref_count, av_buffer_ref, av_buffer_unref, av_frame_get_buffer, av_frame_ref,
    av_hwdevice_ctx_alloc, av_hwdevice_ctx_init, av_hwframe_ctx_alloc, av_hwframe_ctx_init,
    av_hwframe_get_buffer,
};
use kairo_gpu::Gpu;
use kairo_gpu::lock::{GpuLock, enter_raw, leave_raw};
use kairo_gpu::nv12::Nv12;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, ID3D11Texture2D};
use windows::core::Interface;

use crate::video::{call, code};

/// The most pictures that one session has. The recorder holds up to six (docs/milestones/M3.md,
/// "Threads"): the video thread the one it draws and the last one, three are on their way, and the
/// encoder's thread keeps the last one for ticks that didn't fit. One more may wait in FFmpeg.
/// Textures are also in use until their packets are out: AMF works on up to four. The rest is for a
/// card's encoder through Windows, which doesn't say how many it keeps.
pub const MOST_PICTURES: usize = 16;

/// The start of FFmpeg's `AVD3D11VADeviceContext` (libavutil/hwcontext_d3d11va.h, 9.0.2).
/// `ffmpeg-sys-next` has it only where it finds Windows' headers, which the Mac's check lacks.
#[repr(C)]
struct D3d11Device {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: Option<unsafe extern "C" fn(*mut c_void)>,
    unlock: Option<unsafe extern "C" fn(*mut c_void)>,
    lock_ctx: *mut c_void,
}

/// The start of its `AVD3D11VAFramesContext`.
#[repr(C)]
struct D3d11Frames {
    texture: *mut c_void,
    bind_flags: u32,
}

/// A reference to one of the things that FFmpeg counts.
pub(crate) struct Ref(NonNull<AVBufferRef>);

// SAFETY: FFmpeg counts atomically (buffer.h). Ours lead to its device and to the textures' maker,
// which it uses and frees on any thread.
unsafe impl Send for Ref {}

impl Ref {
    /// Takes `raw` over, which is null if FFmpeg found no memory.
    ///
    /// # Safety
    ///
    /// `raw` is null or a reference that nobody else gives back.
    unsafe fn new(raw: *mut AVBufferRef) -> Result<Ref, String> {
        NonNull::new(raw)
            .map(Ref)
            .ok_or_else(|| "FFmpeg has no memory left".to_owned())
    }

    /// A second reference to the same thing, for a field of FFmpeg's, which gives it back.
    pub(crate) fn share(&self) -> Result<*mut AVBufferRef, String> {
        // SAFETY: ours, so it is still there. FFmpeg makes a new one, which nobody else has.
        let second = unsafe { Ref::new(av_buffer_ref(self.0.as_ptr()))? };
        let raw = second.0.as_ptr();
        std::mem::forget(second);
        Ok(raw)
    }

    /// What it refers to.
    fn thing<T>(&self) -> *mut T {
        // SAFETY: ours, so it is still there.
        unsafe { (*self.0.as_ptr()).data }.cast()
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        let mut raw = self.0.as_ptr();
        // SAFETY: ours to give back, and `raw` is a copy, which FFmpeg sets to null.
        unsafe { av_buffer_unref(&mut raw) };
    }
}

/// `gpu` as FFmpeg's device, which takes `lock` when it uses the graphics context.
pub(crate) fn device(gpu: &Gpu, lock: &Arc<GpuLock>) -> Result<Ref, String> {
    let device = new_device(gpu, lock)?;
    // Set by the tests that have a stand-in for AMD's driver (`tests/stand-in/orders.rs`).
    #[cfg(any(test, feature = "stand-in"))]
    if std::env::var_os("KAIRO_AMF_ANY_DEVICE").is_some_and(|any| any == "1") {
        pretend_video_support(gpu, &device);
    }
    ready(device)
}

/// FFmpeg's device, filled in but not ready yet.
fn new_device(gpu: &Gpu, lock: &Arc<GpuLock>) -> Result<Ref, String> {
    let kind = AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
    // SAFETY: a new one, which is ours.
    let device = unsafe { Ref::new(av_hwdevice_ctx_alloc(kind))? };
    let context: *mut AVHWDeviceContext = device.thing();
    // SAFETY: nobody else knows it yet, and for this kind `hwctx` is what `D3d11Device` describes.
    // FFmpeg gives the reference to our device back by itself (hwcontext_d3d11va.h), and the share
    // of the lock through `free`.
    unsafe {
        let d3d11: *mut D3d11Device = (*context).hwctx.cast();
        (*d3d11).device = gpu.device().clone().into_raw();
        (*d3d11).lock = Some(enter_raw);
        (*d3d11).unlock = Some(leave_raw);
        (*d3d11).lock_ctx = lock.as_ptr();
        (*context).user_opaque = Arc::into_raw(Arc::clone(lock)).cast_mut().cast();
        (*context).free = Some(give_lock_back);
    }
    Ok(device)
}

/// For tests only: lets FFmpeg take Windows' software renderer, which has no video support. Neither
/// textures nor AMD's encoder use that part of a device, so any object will do in its place, and
/// the rest is the same as on a card.
#[cfg(any(test, feature = "stand-in"))]
fn pretend_video_support(gpu: &Gpu, device: &Ref) {
    let context: *mut AVHWDeviceContext = device.thing();
    // SAFETY: as in `new_device`. FFmpeg only gives the two references back.
    unsafe {
        let d3d11: *mut D3d11Device = (*context).hwctx.cast();
        (*d3d11).video_device = gpu.device().clone().into_raw();
        (*d3d11).video_context = gpu.context().clone().into_raw();
    }
}

/// The last thing that FFmpeg's device does.
unsafe extern "C" fn give_lock_back(device: *mut AVHWDeviceContext) {
    // SAFETY: FFmpeg calls this once, after its own cleaning up (hwcontext.c), and `new_device`
    // put the share there.
    drop(unsafe { Arc::from_raw((*device).user_opaque.cast::<GpuLock>()) });
}

/// Lets FFmpeg get the rest from the filled-in `device`.
fn ready(device: Ref) -> Result<Ref, String> {
    call("a graphics device that can encode video", || {
        // SAFETY: `new_device` filled it in, and nobody has used it yet.
        code(unsafe { av_hwdevice_ctx_init(device.0.as_ptr()) })
    })?;
    Ok(device)
}

/// What makes NV12 textures of this size on `device`.
fn textures(device: &Ref, (width, height): (c_int, c_int)) -> Result<Ref, String> {
    // SAFETY: a new one, which is ours. It keeps its own reference to the device.
    let textures = unsafe { Ref::new(av_hwframe_ctx_alloc(device.0.as_ptr()))? };
    let context: *mut AVHWFramesContext = textures.thing();
    // SAFETY: nobody else knows it yet, and on a D3D11 device `hwctx` starts as `D3d11Frames`
    // says. `initial_pool_size` stays 0, so each picture gets a texture of its own when it is
    // asked for (hwcontext_d3d11va.c).
    unsafe {
        (*context).format = AVPixelFormat::AV_PIX_FMT_D3D11;
        (*context).sw_format = AVPixelFormat::AV_PIX_FMT_NV12;
        (*context).width = width;
        (*context).height = height;
        let d3d11: *mut D3d11Frames = (*context).hwctx.cast();
        // The converter draws into them.
        (*d3d11).bind_flags = D3D11_BIND_RENDER_TARGET.0 as u32;
    }
    call("NV12 textures for the encoder", || {
        // SAFETY: filled in above, and nobody has used it yet.
        code(unsafe { av_hwframe_ctx_init(textures.0.as_ptr()) })
    })?;
    Ok(textures)
}

/// One picture. The pool and every frame of it share it.
struct Picture(ffmpeg::frame::Video);

impl Picture {
    /// A new texture.
    fn texture(textures: &Ref) -> Result<Picture, String> {
        let mut frame = ffmpeg::frame::Video::empty();
        call("a texture for the encoder", || {
            // SAFETY: both are ours, and the frame is empty.
            code(unsafe { av_hwframe_get_buffer(textures.0.as_ptr(), frame.as_mut_ptr(), 0) })
        })?;
        Ok(Picture(frame))
    }

    /// New memory, which is black.
    fn memory((width, height): (c_int, c_int)) -> Result<Picture, String> {
        let mut frame = ffmpeg::frame::Video::empty();
        // SAFETY: only hands the pointer out.
        let raw = unsafe { frame.as_mut_ptr() };
        // SAFETY: the frame is ours and has no memory yet.
        unsafe {
            (*raw).format = AVPixelFormat::AV_PIX_FMT_NV12 as c_int;
            (*raw).width = width;
            (*raw).height = height;
        }
        call("memory for a picture", || {
            // SAFETY: as above, with the size and format that FFmpeg asks for.
            code(unsafe { av_frame_get_buffer(raw, 0) })
        })?;
        let picture = Picture(frame);
        for (plane, black) in picture.planes().into_iter().zip([16, 128]) {
            // SAFETY: the plane is ours alone and this long. FFmpeg leaves it unwritten, and
            // nobody may read it like that, not even through a slice.
            unsafe { ptr::write_bytes(plane.start, black, plane.len) };
        }
        Ok(picture)
    }

    /// The planes of a picture in memory: Y, then U and V in turns.
    fn planes(&self) -> [Plane; 2] {
        // SAFETY: the frame is there. Its planes are as many rows of `linesize` bytes as we count
        // (frame.c), and the height is even.
        unsafe {
            let frame = self.0.as_ptr();
            let height = (*frame).height as usize;
            [(0, height), (1, height / 2)].map(|(plane, rows)| {
                let stride = (*frame).linesize[plane] as usize;
                Plane {
                    start: (*frame).data[plane],
                    stride,
                    len: stride * rows,
                }
            })
        }
    }

    /// Whether nobody but the pool has it. With no frame left, nobody can give it to FFmpeg
    /// again, so then it only matters whether FFmpeg still has it from before.
    fn is_free(this: &mut Arc<Picture>) -> bool {
        Arc::get_mut(this).is_some_and(|picture| {
            // SAFETY: every picture has its memory or its texture in the first buffer.
            unsafe { av_buffer_get_ref_count((*picture.0.as_ptr()).buf[0]) == 1 }
        })
    }
}

/// Where a plane is.
struct Plane {
    start: *mut u8,
    stride: usize,
    len: usize,
}

/// The pictures of one encoder session. It moves to the video thread, which then has it alone:
/// two threads can't share it.
pub struct FramePool {
    /// What makes the textures, unless the pictures are in memory.
    textures: Option<Ref>,
    size: (c_int, c_int),
    /// Every picture so far, the one that was handed out longest ago first.
    pictures: RefCell<Vec<Arc<Picture>>>,
}

impl FramePool {
    /// Textures on `device`, or without one pictures in memory.
    pub(crate) fn new(device: Option<&Ref>, (width, height): (u32, u32)) -> Result<Self, String> {
        let side = |side| c_int::try_from(side).map_err(|_| "a picture that is too big".to_owned());
        let size = (side(width)?, side(height)?);
        Ok(FramePool {
            textures: device.map(|device| textures(device, size)).transpose()?,
            size,
            pictures: RefCell::default(),
        })
    }

    /// What makes the textures, which the encoder has to know.
    pub(crate) fn textures(&self) -> Option<&Ref> {
        self.textures.as_ref()
    }

    /// A picture to draw into. What it shows until then is an older one. It never waits: once
    /// [`MOST_PICTURES`] are in use, which means that the encoder is far behind, it is an error.
    /// Then give the encoder the last picture again ([`Frame::again`]). Textures come back only
    /// with packets, and packets come only with ticks.
    pub fn take(&self) -> Result<Frame, String> {
        let mut pictures = self.pictures.borrow_mut();
        let picture = match pictures.iter_mut().position(Picture::is_free) {
            Some(at) => pictures.remove(at),
            None if pictures.len() == MOST_PICTURES => {
                return Err(format!(
                    "the encoder still has all {MOST_PICTURES} pictures"
                ));
            }
            None => Arc::new(match &self.textures {
                Some(textures) => Picture::texture(textures)?,
                None => Picture::memory(self.size)?,
            }),
        };
        pictures.push(Arc::clone(&picture));
        Ok(Frame {
            picture,
            alone: Cell::new(true),
        })
    }
}

/// A picture for one tick. It may go to another thread.
pub struct Frame {
    picture: Arc<Picture>,
    /// Whether this is the only frame of its picture, and always was.
    alone: Cell<bool>,
}

impl Frame {
    /// Where to draw the picture. An error once there is a second frame of it ([`Frame::again`]),
    /// which the encoder may be reading.
    pub fn nv12(&mut self) -> Result<Nv12<'_>, String> {
        if !self.alone.get() {
            return Err("a picture that the encoder may have can't be drawn into".to_owned());
        }
        // SAFETY: only hands the pointer out.
        let frame = unsafe { self.picture.0.as_ptr() };
        // SAFETY: the frame is there as long as `self`. For a D3D11 frame, the first two pointers
        // are a texture and a number (hwcontext_d3d11va.h).
        unsafe {
            if (*frame).format == AVPixelFormat::AV_PIX_FMT_D3D11 as c_int {
                let texture = (&raw const (*frame).data[0]).cast::<*mut c_void>();
                let texture = ID3D11Texture2D::from_raw_borrowed(&*texture);
                return Ok(Nv12::Texture {
                    texture: texture.ok_or("a picture without its texture")?,
                    slice: (*frame).data[1] as usize as u32,
                });
            }
        }
        let [y, uv] = self.picture.planes();
        // SAFETY: the pool gave the picture away only after everybody else had let go of it, there
        // has been no second frame since, and `encode` takes a frame for good. So while `self` is
        // borrowed, nobody else reads or writes the planes, which are separate and all written.
        unsafe {
            Ok(Nv12::Memory {
                y: slice::from_raw_parts_mut(y.start, y.len),
                y_stride: y.stride,
                uv: slice::from_raw_parts_mut(uv.start, uv.len),
                uv_stride: uv.stride,
            })
        }
    }

    /// The same picture for another tick. Nothing is copied, and nobody can draw into it any more.
    pub fn again(&self) -> Frame {
        self.alone.set(false);
        Frame {
            picture: Arc::clone(&self.picture),
            alone: Cell::new(false),
        }
    }

    /// The picture at `tick`, as a frame that FFmpeg may hold on to.
    pub(crate) fn at(&self, tick: i64) -> Result<ffmpeg::frame::Video, String> {
        let mut frame = ffmpeg::frame::Video::empty();
        call("a picture for the encoder", || {
            // SAFETY: both frames are there, and the new one is empty.
            code(unsafe { av_frame_ref(frame.as_mut_ptr(), self.picture.0.as_ptr()) })
        })?;
        // SAFETY: the new frame is ours alone.
        unsafe {
            (*frame.as_mut_ptr()).pts = tick;
            (*frame.as_mut_ptr()).duration = 1;
        }
        Ok(frame)
    }

    /// What has to stay here until the packet is out, once FFmpeg has the picture: a texture.
    /// FFmpeg lets go of it as soon as Windows has it (`mfenc.c`), while the card may still be
    /// reading it.
    ///
    /// A picture in memory doesn't have to: FFmpeg copies it, and holds on to it by itself if that
    /// has to wait. And it mustn't. AMD's encoder takes up to 16 copies (`InputQueueSize` in its
    /// VideoEncoderVCE.h) before FFmpeg waits for it, and that would be the whole pool.
    pub(crate) fn until_its_packet(self) -> Option<Frame> {
        let is_texture = self.picture.0.format() == ffmpeg::format::Pixel::D3D11;
        is_texture.then_some(self)
    }

    /// Whether `encoder` may have it: only if it comes from that session's pool. FFmpeg ends the
    /// whole program over another session's texture (`av_assert0` in amfenc.c), and reads as much
    /// of a picture in memory as the encoder's size says.
    pub(crate) fn is_for(&self, encoder: &ffmpeg::codec::Context) -> bool {
        // SAFETY: both are there, and nothing changes them meanwhile. A reference is null or has
        // what it refers to.
        unsafe {
            let (frame, encoder) = (self.picture.0.as_ptr(), encoder.as_ptr());
            let maker = |textures: *mut AVBufferRef| textures.as_ref().map(|t| t.data);
            (*frame).format == (*encoder).pix_fmt as c_int
                && (*frame).width == (*encoder).width
                && (*frame).height == (*encoder).height
                && maker((*frame).hw_frames_ctx) == maker((*encoder).hw_frames_ctx)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use ffmpeg_sys_next::av_hwframe_transfer_data;
    use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

    use super::*;

    const SIZE: (u32, u32) = (320, 180);

    /// Windows' software renderer as FFmpeg's device.
    fn software(lock: &Arc<GpuLock>) -> (Gpu, Ref) {
        let gpu = Gpu::software().unwrap();
        let device = new_device(&gpu, lock).unwrap();
        pretend_video_support(&gpu, &device);
        let device = ready(device).unwrap();
        let context: *mut AVHWDeviceContext = device.thing();
        // SAFETY: as in `new_device`. FFmpeg has filled in the graphics context, and would have put
        // a lock of its own where it found none.
        unsafe {
            let d3d11: *mut D3d11Device = (*context).hwctx.cast();
            assert_eq!((*d3d11).device_context, gpu.context().as_raw());
            assert_eq!((*d3d11).lock_ctx, lock.as_ptr());
        }
        (gpu, device)
    }

    fn texture(frame: &mut Frame) -> (ID3D11Texture2D, u32) {
        match frame.nv12() {
            Ok(Nv12::Texture { texture, slice }) => (texture.clone(), slice),
            _ => panic!("no texture"),
        }
    }

    #[test]
    fn a_device_without_video_support_is_an_error_and_gives_the_lock_back() {
        let (gpu, lock) = (Gpu::software().unwrap(), GpuLock::new());
        let error = device(&gpu, &lock).err().unwrap();
        assert!(error.starts_with("a graphics device that can encode video"));
        assert_eq!(Arc::strong_count(&lock), 1);
    }

    #[test]
    fn textures_are_nv12_and_can_be_drawn_into() {
        let (_gpu, device) = software(&GpuLock::new());
        let pool = FramePool::new(Some(&device), SIZE).unwrap();
        let (mut one, mut two) = (pool.take().unwrap(), pool.take().unwrap());
        let (first, second) = (texture(&mut one), texture(&mut two));
        assert_ne!(first.0, second.0);
        for (texture, slice) in [&first, &second] {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: only fills in `desc`.
            unsafe { texture.GetDesc(&mut desc) };
            assert_eq!((desc.Width, desc.Height), SIZE);
            // DXGI_FORMAT_NV12
            assert_eq!((desc.Format.0, desc.ArraySize, *slice), (103, 1, 0));
            assert_eq!(desc.BindFlags, D3D11_BIND_RENDER_TARGET.0 as u32);
        }

        drop(one);
        assert_eq!(texture(&mut pool.take().unwrap()), first);
    }

    /// What is drawn into the texture is what FFmpeg reads for that frame, and it takes our lock
    /// before it does.
    #[test]
    fn ffmpeg_reads_the_same_texture_and_waits_for_the_lock() {
        let lock = GpuLock::new();
        let (gpu, device) = software(&lock);
        let pool = FramePool::new(Some(&device), SIZE).unwrap();
        let mut frame = pool.take().unwrap();
        let (texture, slice) = texture(&mut frame);
        let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
        // Y, and below it U and V in turns.
        let picture: Vec<u8> = (0..width * height * 3 / 2)
            .map(|at| (at % 251) as u8)
            .collect();
        // SAFETY: the picture has the texture's size, with `width` bytes a row.
        unsafe {
            let (context, data) = (gpu.context(), picture.as_ptr().cast());
            context.UpdateSubresource(&texture, slice, None, data, SIZE.0, 0);
        }

        let (tell, done) = mpsc::channel();
        let guard = lock.enter();
        let reader = thread::spawn(move || {
            let (mut copy, from) = (ffmpeg::frame::Video::empty(), frame.at(0).unwrap());
            // SAFETY: both are there, and FFmpeg gives the empty one its memory.
            let read = unsafe { av_hwframe_transfer_data(copy.as_mut_ptr(), from.as_ptr(), 0) };
            tell.send((read, Picture(copy))).unwrap();
        });
        assert!(done.recv_timeout(Duration::from_millis(200)).is_err());
        drop(guard);
        let (read, copy) = done.recv_timeout(Duration::from_secs(10)).unwrap();
        reader.join().unwrap();
        assert_eq!(read, 0);

        let mut rows = picture.chunks(width);
        for plane in copy.planes() {
            // SAFETY: the plane is this long, and `copy` is ours.
            let bytes = unsafe { slice::from_raw_parts(plane.start, plane.len) };
            for row in bytes.chunks(plane.stride) {
                assert_eq!(&row[..width], rows.next().unwrap());
            }
        }
        assert_eq!(rows.next(), None);
    }

    /// The encoder may be the last to let go, on its own thread.
    #[test]
    fn the_lock_is_there_until_ffmpeg_has_let_go_of_everything() {
        let lock = GpuLock::new();
        let (gpu, device) = software(&lock);
        let pool = FramePool::new(Some(&device), SIZE).unwrap();
        let theirs = Arc::downgrade(&lock);
        drop((lock, gpu, device));

        let in_ffmpeg = pool.take().unwrap().at(0).unwrap();
        drop(pool);
        assert!(theirs.upgrade().is_some());
        thread::spawn(move || drop(in_ffmpeg)).join().unwrap();
        assert!(theirs.upgrade().is_none());
    }

    /// FFmpeg would end the program over the second pool's texture.
    #[test]
    fn an_encoder_may_have_its_own_session_s_pictures_only() {
        let (_gpu, device) = software(&GpuLock::new());
        let pool = |device| FramePool::new(device, SIZE).unwrap();
        let (ours, theirs, memory) = (pool(Some(&device)), pool(Some(&device)), pool(None));

        let mut encoder = ffmpeg::codec::Context::new();
        // SAFETY: a context of our own, which nothing uses yet. It gives the reference back.
        unsafe {
            let raw = encoder.as_mut_ptr();
            (*raw).pix_fmt = AVPixelFormat::AV_PIX_FMT_D3D11;
            (*raw).width = SIZE.0 as c_int;
            (*raw).height = SIZE.1 as c_int;
            (*raw).hw_frames_ctx = ours.textures().unwrap().share().unwrap();
        }
        assert!(ours.take().unwrap().is_for(&encoder));
        assert!(!theirs.take().unwrap().is_for(&encoder));
        assert!(!memory.take().unwrap().is_for(&encoder));
    }

    #[test]
    fn a_picture_comes_back_once_nobody_has_it() {
        let pool = FramePool::new(None, SIZE).unwrap();
        let mut frames: Vec<Frame> = (0..MOST_PICTURES).map(|_| pool.take().unwrap()).collect();
        assert!(pool.take().is_err());

        let start = |frame: &Frame| frame.picture.planes()[0].start;
        let frame = frames.remove(3);
        let was = start(&frame);
        let (again, in_ffmpeg) = (frame.again(), frame.at(0).unwrap());
        drop(frame);
        assert!(pool.take().is_err());
        drop(again);
        assert!(pool.take().is_err());
        drop(in_ffmpeg);
        assert_eq!(start(&pool.take().unwrap()), was);
        assert!(pool.take().is_ok());
    }

    #[test]
    fn only_a_texture_stays_until_its_packet_is_out() {
        let (_gpu, device) = software(&GpuLock::new());
        for (device, stays) in [(Some(&device), true), (None, false)] {
            let pool = FramePool::new(device, SIZE).unwrap();
            let start = |frame: &Frame| frame.picture.planes()[0].start;
            let frame = pool.take().unwrap();
            let was = start(&frame);
            let inside = frame.until_its_packet();
            assert_eq!(inside.is_some(), stays);
            assert_eq!(start(&pool.take().unwrap()) != was, stays);
            drop(inside);
            assert_eq!(start(&pool.take().unwrap()), was);
        }
    }

    #[test]
    fn a_picture_in_memory_is_black_until_it_is_drawn_and_can_t_be_drawn_twice() {
        let pool = FramePool::new(None, SIZE).unwrap();
        let mut frame = pool.take().unwrap();
        match frame.nv12().unwrap() {
            Nv12::Memory {
                y,
                y_stride,
                uv,
                uv_stride,
            } => {
                assert!(y_stride >= 320 && y.len() == y_stride * 180);
                assert!(uv_stride >= 320 && uv.len() == uv_stride * 90);
                assert!(y.iter().all(|&y| y == 16) && uv.iter().all(|&c| c == 128));
            }
            Nv12::Texture { .. } => panic!("a texture"),
        }
        let mut again = frame.again();
        assert!(frame.nv12().is_err() && again.nv12().is_err());
        // The other one may be with the encoder still.
        drop(again);
        assert!(frame.nv12().is_err());
    }

    /// The pool goes to the video thread, and its frames to the encoder's.
    #[test]
    fn pictures_may_cross_threads() {
        fn may<T: Send>() {}
        may::<FramePool>();
        may::<Frame>();
    }
}
