// SPDX-License-Identifier: GPL-3.0-or-later
//! FOR TESTS ONLY, NEVER SHIPPED: a stand-in for AMD's encoder driver, `amfrt64.dll`.
//!
//! With it, FFmpeg's real `h264_amf` runs on a PC without an AMD card, such as GitHub's, and a test
//! can have a driver that is slow, refuses or hangs (`orders.rs`). Cargo calls it
//! `amf_stand_in.dll` and builds it only together with tests. `tools/ci/amf_stand_in.py` gives it
//! the name that FFmpeg looks for, in a folder of its own. So nothing that is released or deployed
//! has it, and all other tests find a PC without AMD's driver.
//!
//! **What it does.** It has the functions that FFmpeg 9.0.2 calls for H.264 (`amfenc.c`,
//! `amfenc_h264.c`, `hwcontext_amf.c`), and ends the program at any other. It writes real H.264
//! without any loss (`kairo_verify::ipcm`), so a decoder gives back exactly what the encoder got.
//! It reads each picture as late as it may, just before the packet goes out. So a picture that
//! somebody has drawn into too early comes out wrong.
//!
//! **What it can't show:** which options AMD's driver takes, how fast it is, how its pictures look,
//! and what it does when something fails. Only an AMD card can.
//!
//! The places of the functions, the names and the numbers are those of AMD's public headers for AMF
//! 1.5.3 (github.com/GPUOpen-LibrariesAndSDKs/AMF, `amf/public/include/core`, and
//! `VideoEncoderVCE.h` in `components`; MIT, Copyright (c) 2017-2026 Advanced Micro Devices, Inc.).
//! Nothing else is from there, and nothing is from FFmpeg.

#![cfg(windows)]

#[expect(dead_code, reason = "the tests' half")]
mod orders;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::fmt;
use std::mem::MaybeUninit;
use std::ops::Deref;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use kairo_verify::decode::Picture;
use kairo_verify::ipcm::Ipcm;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::core::{Interface, PCWSTR};

/// `AMF_RESULT` (Result.h).
type Answer = i32;
const OK: Answer = 0;
const FAIL: Answer = 1;
const NOT_FOUND: Answer = 11;
const ALREADY_INITIALIZED: Answer = 12;
const EOF: Answer = 23;
const REPEAT: Answer = 24;
const INPUT_FULL: Answer = 25;

/// Hangs or refuses, if a test has ordered that for the call of this name.
fn ordered(call: &str) -> Result<(), Answer> {
    orders::hang_if_told(call);
    let refused = orders::get(orders::REFUSES);
    match refused.split(' ').any(|refused| refused == call) {
        true => Err(FAIL),
        false => Ok(()),
    }
}

/// A call that a test can give orders for, and what it does otherwise.
fn call(name: &str, work: impl FnOnce() -> Result<(), Answer>) -> Answer {
    ordered(name).and_then(|()| work()).err().unwrap_or(OK)
}

/// The answer when the stand-in itself can't go on.
fn broken(why: impl fmt::Display) -> Answer {
    eprintln!("the stand-in for AMD's driver: {why}");
    FAIL
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of FFmpeg's names.
fn text(name: PCWSTR) -> String {
    // SAFETY: FFmpeg's names are constants, or numbered copies of them, and end with a zero.
    unsafe { name.to_string() }.unwrap_or_default()
}

/// `AMFVariantStruct` (Variant.h): what kind of value it is, and the value.
#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    kind: i32,
    value: [u64; 2],
}

const BOOL: i32 = 1;
const INT64: i32 = 2;
const SIZE: i32 = 5;
const RATE: i32 = 7;
const INTERFACE: i32 = 12;

impl Variant {
    fn new(kind: i32, value: u64) -> Variant {
        let value = [value, 0];
        Variant { kind, value }
    }

    /// The two halves of a size or a rate.
    fn pair(&self) -> (u32, u32) {
        (self.value[0] as u32, (self.value[0] >> 32) as u32)
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (one, two) = self.pair();
        match self.kind {
            BOOL => (one as u8 != 0).fmt(f),
            INT64 => (self.value[0] as i64).fmt(f),
            SIZE => write!(f, "{one}x{two}"),
            RATE => write!(f, "{one}/{two}"),
            other => write!(f, "a value of kind {other}"),
        }
    }
}

/// An object's functions, each at its place in AMD's table for C on Windows.
type Table = [*const (); 55];

const EMPTY: Table = [unused as *const (); 55];

extern "C" fn unused() -> ! {
    eprintln!("the stand-in for AMD's driver: FFmpeg calls a function that isn't there");
    std::process::abort()
}

/// `table` with these functions in it.
const fn with<const N: usize>(mut table: Table, own: [(usize, *const ()); N]) -> Table {
    let mut at = 0;
    while at < N {
        table[own[at].0] = own[at].1;
        at += 1;
    }
    table
}

/// What FFmpeg gets from AMF: a pointer to its functions, and behind that whatever the driver
/// needs.
#[repr(C)]
struct Object<T: Kind> {
    table: &'static Table,
    references: AtomicI32,
    properties: Mutex<BTreeMap<String, Variant>>,
    own: T,
}

/// Where FFmpeg wants to have an object.
type Out<T> = MaybeUninit<*const Object<T>>;

/// What kind of object it is.
trait Kind: Sized + 'static {
    const TABLE: &'static Table;

    /// What all objects can do (Interface.h and PropertyStorage.h).
    const COMMON: Table = with(
        EMPTY,
        [
            (0, acquire::<Self> as *const ()),
            (1, release::<Self> as *const ()),
            (2, query_interface::<Self> as *const ()),
            (3, set_property::<Self> as *const ()),
            (4, get_property::<Self> as *const ()),
        ],
    );

    /// Whether it knows this property, which FFmpeg sets.
    fn knows(_name: &str, _value: Variant) -> bool {
        true
    }

    /// The value of a property that nobody has set.
    fn makes(_this: &Object<Self>, _name: &str) -> Result<Variant, Answer> {
        Err(NOT_FOUND)
    }
}

impl<T: Kind> Object<T> {
    /// A new object with one reference, which FFmpeg gives back.
    fn give(own: T) -> *const Object<T> {
        orders::add(orders::ALIVE, 1);
        Box::into_raw(Box::new(Object {
            table: T::TABLE,
            references: AtomicI32::new(1),
            properties: Mutex::default(),
            own,
        }))
    }

    /// A property that is a number, or 0.
    fn number(&self, name: &str) -> i64 {
        let properties = lock(&self.properties);
        properties.get(name).map_or(0, |held| held.value[0] as i64)
    }
}

impl<T: Kind> Drop for Object<T> {
    fn drop(&mut self) {
        orders::add(orders::ALIVE, -1);
    }
}

unsafe extern "C" fn acquire<T: Kind>(this: *const Object<T>) -> i32 {
    // SAFETY: whoever calls it has a reference, so the object is there.
    unsafe { &*this }.references.fetch_add(1, Ordering::AcqRel) + 1
}

unsafe extern "C" fn release<T: Kind>(this: *const Object<T>) -> i32 {
    // SAFETY: whoever calls it has a reference, so the object is there.
    let left = unsafe { &*this }.references.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: that was the last reference, and `give` made the object in a box.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}

/// FFmpeg only asks for what the object already is.
unsafe extern "C" fn query_interface<T: Kind>(
    this: *const Object<T>,
    _id: *const c_void,
    out: &mut Out<T>,
) -> Answer {
    // SAFETY: whoever calls it has a reference, so the object is there.
    unsafe { acquire(this) };
    out.write(this);
    OK
}

extern "C" fn set_property<T: Kind>(this: &Object<T>, name: PCWSTR, value: Variant) -> Answer {
    let name = text(name);
    if !T::knows(&name, value) {
        return NOT_FOUND;
    }
    lock(&this.properties).insert(name, value);
    OK
}

extern "C" fn get_property<T: Kind>(
    this: &Object<T>,
    name: PCWSTR,
    out: &mut MaybeUninit<Variant>,
) -> Answer {
    let name = text(name);
    let held = lock(&this.properties).get(&name).copied();
    match held.map_or_else(|| T::makes(this, &name), Ok) {
        Ok(value) => {
            out.write(value);
            OK
        }
        Err(answer) => answer,
    }
}

#[unsafe(no_mangle)]
extern "C" fn AMFQueryVersion(version: &mut MaybeUninit<u64>) -> Answer {
    // 1.5.3 (Version.h).
    version.write((1 << 48) | (5 << 32) | (3 << 16));
    OK
}

#[unsafe(no_mangle)]
extern "C" fn AMFInit(_version: u64, out: &mut MaybeUninit<&'static Factory>) -> Answer {
    call("AMFInit", || {
        out.write(FACTORY);
        Ok(())
    })
}

/// `AMFFactory` (Factory.h). There is only one, which nobody counts.
#[repr(C)]
struct Factory(&'static Table);

const FACTORY: &Factory = &Factory(&with(
    EMPTY,
    [
        (0, create_context as *const ()),
        (1, create_component as *const ()),
        (5, get_trace as *const ()),
    ],
));

/// If a test has it refused, FFmpeg 9.0.2 itself crashes (`amf_device_uninit`).
extern "C" fn create_context(_: &Factory, out: &mut Out<Context>) -> Answer {
    call("CreateContext", || {
        out.write(Object::give(Context::default()));
        Ok(())
    })
}

extern "C" fn create_component(
    _: &Factory,
    _: &Object<Context>,
    name: PCWSTR,
    out: &mut Out<Encoder>,
) -> Answer {
    call("CreateComponent", || {
        if text(name) != "AMFVideoEncoderVCE_AVC" {
            return Err(broken("it has only the encoder for H.264"));
        }
        orders::set(orders::OPTIONS, "");
        out.write(Object::give(Encoder::default()));
        Ok(())
    })
}

/// AMD's log. FFmpeg does without it.
extern "C" fn get_trace(_: &Factory, _: *mut c_void) -> Answer {
    FAIL
}

/// `AMFContext` (Context.h): the graphics device.
#[derive(Default)]
struct Context {
    has_device: AtomicBool,
}

impl Kind for Context {
    const TABLE: &'static Table = &with(
        Self::COMMON,
        [
            (13, end_context as *const ()),
            (18, init_dx11 as *const ()),
            (44, alloc_surface as *const ()),
            (49, surface_from_dx11 as *const ()),
        ],
    );
}

extern "C" fn end_context(_: &Object<Context>) -> Answer {
    OK
}

/// FFmpeg calls it with our device, and once more without one, in case there was none.
extern "C" fn init_dx11(this: &Object<Context>, device: *mut c_void, _version: i32) -> Answer {
    call("InitDX11", || {
        if this.own.has_device.swap(true, Ordering::AcqRel) {
            return Err(ALREADY_INITIALIZED);
        }
        orders::set(orders::DEVICE, &(device as usize).to_string());
        Ok(())
    })
}

/// A picture in memory, which FFmpeg then fills.
extern "C" fn alloc_surface(
    _: &Object<Context>,
    memory: i32,
    format: i32,
    width: i32,
    height: i32,
    out: &mut Out<Surface>,
) -> Answer {
    call("AllocSurface", || {
        // AMF_MEMORY_HOST (Data.h) and AMF_SURFACE_NV12 (Surface.h).
        if (memory, format) != (1, 1) {
            return Err(broken("it has only NV12 in ordinary memory"));
        }
        let (pitch, rows) = ((width as usize).next_multiple_of(256), height as usize);
        let mut bytes = vec![0; pitch * rows * 3 / 2];
        let planes = [0, pitch * rows].map(|at| Plane::new(&mut bytes[at..], pitch));
        out.write(Object::give(Surface::Memory { bytes, planes }));
        Ok(())
    })
}

extern "C" fn surface_from_dx11(
    _: &Object<Context>,
    texture: *mut c_void,
    out: &mut Out<Surface>,
    _observer: *mut c_void,
) -> Answer {
    call("CreateSurfaceFromDX11Native", || {
        // SAFETY: the texture of a picture that FFmpeg holds on to. The clone is our own reference.
        let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&texture) }.cloned();
        let texture = texture.ok_or_else(|| broken("a picture without its texture"))?;
        out.write(Object::give(Surface::Texture(texture)));
        Ok(())
    })
}

/// `AMFSurface` (Surface.h): a picture.
enum Surface {
    /// In memory, with the two planes that are in it.
    Memory {
        bytes: Vec<u8>,
        planes: [Plane; 2],
    },
    Texture(ID3D11Texture2D),
}

impl Kind for Surface {
    const TABLE: &'static Table = &with(
        Self::COMMON,
        [
            (19, set_pts as *const ()),
            (24, get_planes_count as *const ()),
            (25, get_plane_at as *const ()),
            (29, set_crop as *const ()),
        ],
    );
}

/// FFmpeg gets the time back from a property of its own.
extern "C" fn set_pts(_: &Object<Surface>, _pts: i64) {}

extern "C" fn set_crop(_: &Object<Surface>, _x: i32, _y: i32, _width: i32, _height: i32) -> Answer {
    OK
}

extern "C" fn get_planes_count(this: &Object<Surface>) -> usize {
    this.own.planes().len()
}

extern "C" fn get_plane_at(this: &Object<Surface>, at: usize) -> *const Plane {
    this.own.planes().get(at).map_or(ptr::null(), ptr::from_ref)
}

/// `AMFPlane` (Plane.h). It goes with its surface, and FFmpeg doesn't count it.
#[repr(C)]
struct Plane {
    table: &'static Table,
    start: *mut u8,
    pitch: usize,
}

impl Plane {
    fn new(bytes: &mut [u8], pitch: usize) -> Plane {
        const TABLE: &Table = &with(
            EMPTY,
            [(4, get_native as *const ()), (10, get_h_pitch as *const ())],
        );
        Plane {
            table: TABLE,
            start: bytes.as_mut_ptr(),
            pitch,
        }
    }
}

extern "C" fn get_native(this: &Plane) -> *mut u8 {
    this.start
}

extern "C" fn get_h_pitch(this: &Plane) -> i32 {
    this.pitch as i32
}

impl Surface {
    fn planes(&self) -> &[Plane] {
        match self {
            Surface::Memory { planes, .. } => planes,
            Surface::Texture(_) => &[],
        }
    }

    /// The picture, as it is now.
    fn picture(&self, size: (usize, usize)) -> Result<Picture, String> {
        match self {
            Surface::Memory { bytes, planes } => Ok(from_nv12(bytes, planes[0].pitch, size)),
            Surface::Texture(texture) => {
                read(texture, size).map_err(|why| format!("reading a texture: {why}"))
            }
        }
    }
}

/// Reads a picture from the graphics card.
fn read(texture: &ID3D11Texture2D, size: (usize, usize)) -> windows::core::Result<Picture> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: calls on objects that we hold, with variables that outlive them. The device protects
    // each call by itself (`Gpu`), and nobody else has the copy. Mapped, an NV12 texture is
    // `height` rows of Y and then half as many of U and V, each `RowPitch` bytes long.
    unsafe {
        texture.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let device = texture.GetDevice()?;
        let mut copy = None;
        device.CreateTexture2D(&desc, None, Some(&mut copy))?;
        let copy: ID3D11Texture2D = copy.ok_or_else(windows::core::Error::empty)?;
        let context = device.GetImmediateContext()?;
        context.CopyResource(&copy, texture);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let pitch = map.RowPitch as usize;
        let bytes = slice::from_raw_parts(map.pData.cast(), pitch * desc.Height as usize * 3 / 2);
        let picture = from_nv12(bytes, pitch, size);
        context.Unmap(&copy, 0);
        Ok(picture)
    }
}

/// The picture in `bytes`: rows of Y, and below them half as many with U and V in turns.
fn from_nv12(bytes: &[u8], pitch: usize, (width, height): (usize, usize)) -> Picture {
    let (y, uv) = bytes.split_at(pitch * height);
    let colour = |at| {
        let rows = uv.chunks(pitch).take(height / 2);
        let bytes = rows.flat_map(|row| row[..width].iter().skip(at).step_by(2));
        bytes.copied().collect()
    };
    Picture {
        width,
        height,
        y: y.chunks(pitch)
            .flat_map(|row| &row[..width])
            .copied()
            .collect(),
        cb: colour(0),
        cr: colour(1),
    }
}

/// `AMFComponent` (Component.h): the encoder.
#[derive(Default)]
struct Encoder(Mutex<State>);

#[derive(Default)]
struct State {
    size: (usize, usize),
    /// The pictures that it has, and when it is done with each.
    inside: VecDeque<(Held, Instant)>,
    /// How many pictures it has taken, and how many packets it has given.
    taken: u64,
    given: u64,
    draining: bool,
}

/// A picture that the encoder holds on to.
struct Held(*const Object<Surface>);

impl Held {
    fn new(surface: &Object<Surface>) -> Held {
        orders::add(orders::INSIDE, 1);
        // SAFETY: the object is there.
        unsafe { acquire(surface) };
        Held(surface)
    }
}

impl Deref for Held {
    type Target = Object<Surface>;

    fn deref(&self) -> &Object<Surface> {
        // SAFETY: `new` took a reference, which is still ours.
        unsafe { &*self.0 }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        orders::add(orders::INSIDE, -1);
        // SAFETY: the reference that `new` took.
        unsafe { release(self.0) };
    }
}

impl Kind for Encoder {
    const TABLE: &'static Table = &with(
        Self::COMMON,
        [
            (17, init as *const ()),
            (19, terminate as *const ()),
            (20, drain as *const ()),
            (22, submit_input as *const ()),
            (23, query_output as *const ()),
            (26, get_caps as *const ()),
        ],
    );

    fn knows(name: &str, value: Variant) -> bool {
        let knows = name != "QueryTimeout" || orders::number(orders::OLD) == 0;
        if knows {
            orders::note(orders::OPTIONS, &format!("{name}={value}"));
        }
        knows
    }

    /// The stream's headers, in a buffer.
    fn makes(this: &Object<Encoder>, name: &str) -> Result<Variant, Answer> {
        if name != "ExtraData" {
            return Err(NOT_FOUND);
        }
        ordered(name)?;
        let buffer = Object::give(Buffer(this.stream()?.headers()));
        Ok(Variant::new(INTERFACE, buffer as u64))
    }
}

extern "C" fn init(this: &Object<Encoder>, _format: i32, width: i32, height: i32) -> Answer {
    call("Init", || {
        orders::note(orders::OPTIONS, "Init");
        lock(&this.own.0).size = (width as usize, height as usize);
        Ok(())
    })
}

extern "C" fn terminate(this: &Object<Encoder>) -> Answer {
    call("Terminate", || {
        lock(&this.own.0).inside.clear();
        Ok(())
    })
}

extern "C" fn drain(this: &Object<Encoder>) -> Answer {
    call("Drain", || {
        let mut state = lock(&this.own.0);
        state.has_room()?;
        state.draining = true;
        Ok(())
    })
}

extern "C" fn submit_input(this: &Object<Encoder>, surface: &Object<Surface>) -> Answer {
    call("SubmitInput", || {
        let mut state = lock(&this.own.0);
        state.has_room()?;
        state.taken += 1;
        if orders::number(orders::LEAVES_OUT) == 0 {
            // 0 to 100 percent, in an order that looks like chance.
            let more = orders::number(orders::UNEVEN) * (state.taken as i64 * 41 % 101) / 100;
            let time = Duration::from_micros((orders::number(orders::TAKES) + more) as u64);
            let now = Instant::now();
            let starts = state.inside.back().map_or(now, |last| last.1.max(now));
            state.inside.push_back((Held::new(surface), starts + time));
        }
        Ok(())
    })
}

impl State {
    fn has_room(&self) -> Result<(), Answer> {
        let places = match orders::number(orders::PLACES) {
            0 => 16,
            places => places as usize,
        };
        if self.inside.len() < places {
            return Ok(());
        }
        orders::add(orders::FULL, 1);
        Err(INPUT_FULL)
    }

    /// The next picture, once the encoder is done with it.
    fn next(&mut self) -> Result<Held, Answer> {
        let keeps = match self.draining {
            true => 0,
            false => orders::number(orders::KEEPS) as usize,
        };
        let gives = self.inside.len() > keeps;
        let done = |(_, done): &mut (Held, Instant)| gives && *done <= Instant::now();
        match self.inside.pop_front_if(done) {
            Some((picture, _)) => Ok(picture),
            None if self.draining && self.inside.is_empty() => Err(EOF),
            None => Err(REPEAT),
        }
    }
}

extern "C" fn query_output(this: &Object<Encoder>, out: &mut Out<Buffer>) -> Answer {
    out.write(ptr::null());
    call("QueryOutput", || {
        let mut next = lock(&this.own.0).next();
        if matches!(next, Err(REPEAT)) {
            // An old driver doesn't have the property, and so doesn't wait.
            sleep(Duration::from_millis(this.number("QueryTimeout") as u64));
            next = lock(&this.own.0).next();
        }
        out.write(this.encode(&next?)?);
        Ok(())
    })
}

impl Object<Encoder> {
    /// The stream that the options ask for.
    fn stream(&self) -> Result<Ipcm, Answer> {
        let (width, height) = lock(&self.own.0).size;
        let rate = lock(&self.properties).get("FrameRate").map(Variant::pair);
        let (fps, _) = rate.ok_or_else(|| broken("no frame rate"))?;
        Ipcm::new(width, height, fps, self.number("IDRPeriod") as u32).map_err(broken)
    }

    /// The packet of a picture.
    fn encode(&self, picture: &Held) -> Result<*const Object<Buffer>, Answer> {
        let stream = self.stream()?;
        let (size, at) = {
            let mut state = lock(&self.own.0);
            state.given += 1;
            (state.size, state.given - 1)
        };
        let headers = at.is_multiple_of(self.number("HeaderInsertionSpacing").max(1) as u64);
        let mut bytes = if headers {
            stream.headers()
        } else {
            Vec::new()
        };
        let picture_now = picture.own.picture(size).map_err(broken)?;
        bytes.extend(stream.picture(at, &picture_now).map_err(broken)?);

        // The picture's properties go over to its packet. FFmpeg has the time and its own
        // reference to the picture in them.
        let mut properties = lock(&picture.properties).clone();
        // AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_ENUM: 0 is an IDR picture, 2 a P picture.
        let kind = Variant::new(INT64, if stream.is_idr(at) { 0 } else { 2 });
        properties.insert("OutputDataType".to_owned(), kind);
        let buffer = Object::give(Buffer(bytes));
        // SAFETY: it is new, and there until FFmpeg gives it back.
        *lock(unsafe { &(*buffer).properties }) = properties;
        Ok(buffer)
    }
}

/// `AMFCaps` (ComponentCaps.h): what the encoder can do.
struct Caps;

impl Kind for Caps {
    const TABLE: &'static Table = &Self::COMMON;

    /// Yes to B-frames: only then does FFmpeg tell the encoder that we want none.
    fn makes(_: &Object<Caps>, name: &str) -> Result<Variant, Answer> {
        match name {
            "BFrames" => Ok(Variant::new(BOOL, 1)),
            _ => Err(NOT_FOUND),
        }
    }
}

extern "C" fn get_caps(_: &Object<Encoder>, out: &mut Out<Caps>) -> Answer {
    out.write(Object::give(Caps));
    OK
}

/// `AMFBuffer` (Buffer.h): a packet, or the stream's headers.
struct Buffer(Vec<u8>);

impl Kind for Buffer {
    const TABLE: &'static Table = &with(
        Self::COMMON,
        [(24, get_size as *const ()), (25, get_bytes as *const ())],
    );
}

extern "C" fn get_size(this: &Object<Buffer>) -> usize {
    this.own.0.len()
}

extern "C" fn get_bytes(this: &Object<Buffer>) -> *const u8 {
    this.own.0.as_ptr()
}
