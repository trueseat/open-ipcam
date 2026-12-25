//! Linux cameras through Video4Linux2.
//!
//! The few kernel structures needed are declared here, so that a cross build
//! needs neither kernel headers nor bindgen. Layouts follow
//! `linux/videodev2.h` with 64-bit time, which 32-bit kernels know since 5.6.
use super::{CameraH264, Control, Frame, Info, Source, Want};
use crate::settings::{CameraConfig, PixelFormat};
use std::{
    ffi::c_void,
    fs::File,
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
    time::{Duration, Instant},
};

const BUFFERS: u32 = 4;
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

const CAPTURE: u32 = 1;
const MEMORY_MMAP: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 1;
const CAP_STREAMING: u32 = 0x0400_0000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const BUF_FLAG_ERROR: u32 = 0x40;
const CTRL_DISABLED: u32 = 1;
const CTRL_READ_ONLY: u32 = 4;
const COLORSPACE_JPEG: u32 = 7;
const QUANTIZATION_FULL: u32 = 1;
const FRMSIZE_DISCRETE: u32 = 1;

const CID_FOCUS_AUTO: u32 = 0x009a_090c;
const CID_ZOOM_ABSOLUTE: u32 = 0x009a_090d;
const CID_JPEG_QUALITY: u32 = 0x009d_0903;
const CID_FORCE_KEYFRAME: u32 = 0x0099_09e5;
const CID_H264_I_PERIOD: u32 = 0x0099_0a66;

const fn fourcc(c: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*c)
}
const MJPG: u32 = fourcc(b"MJPG");
const JPEG: u32 = fourcc(b"JPEG");
const YUYV: u32 = fourcc(b"YUYV");
const NV12: u32 = fourcc(b"NV12");
const H264: u32 = fourcc(b"H264");

#[repr(C)]
#[derive(Clone, Copy)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct FmtDesc {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
union FormatUnion {
    pix: PixFormat,
    raw: [u8; 200],
    /// The kernel's union holds pointers, which sets its alignment.
    align: *const c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Format {
    kind: u32,
    fmt: FormatUnion,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
union BufferMemory {
    offset: u32,
    userptr: *mut c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    m: BufferMemory,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Fraction {
    numerator: u32,
    denominator: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct StreamParm {
    kind: u32,
    capability: u32,
    capturemode: u32,
    timeperframe: Fraction,
    rest: [u32; 46],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct QueryCtrl {
    id: u32,
    kind: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default: i32,
    flags: u32,
    reserved: [u32; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Ctrl {
    id: u32,
    value: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct FrmSizeEnum {
    index: u32,
    pixelformat: u32,
    kind: u32,
    /// Discrete: width, height. Stepwise: min, max, step of width then height.
    size: [u32; 6],
    reserved: [u32; 2],
}

const _: () = {
    let wide = size_of::<usize>() == 8;
    assert!(size_of::<Capability>() == 104);
    assert!(size_of::<FmtDesc>() == 64);
    assert!(size_of::<Format>() == if wide { 208 } else { 204 });
    assert!(size_of::<RequestBuffers>() == 20);
    assert!(size_of::<Buffer>() == if wide { 88 } else { 80 } || align_of::<i64>() == 4);
    assert!(std::mem::offset_of!(Buffer, timestamp) == 24 || align_of::<i64>() == 4);
    assert!(std::mem::offset_of!(Buffer, m) == 64 || align_of::<i64>() == 4);
    assert!(std::mem::offset_of!(Format, fmt) == size_of::<usize>());
    assert!(size_of::<StreamParm>() == 204);
    assert!(size_of::<QueryCtrl>() == 68);
    assert!(size_of::<Ctrl>() == 8);
    assert!(size_of::<FrmSizeEnum>() == 44);
};

const V: u32 = b'V' as u32;
const QUERYCAP: libc::Ioctl = libc::_IOR::<Capability>(V, 0);
const ENUM_FMT: libc::Ioctl = libc::_IOWR::<FmtDesc>(V, 2);
const S_FMT: libc::Ioctl = libc::_IOWR::<Format>(V, 5);
const REQBUFS: libc::Ioctl = libc::_IOWR::<RequestBuffers>(V, 8);
const QUERYBUF: libc::Ioctl = libc::_IOWR::<Buffer>(V, 9);
const QBUF: libc::Ioctl = libc::_IOWR::<Buffer>(V, 15);
const DQBUF: libc::Ioctl = libc::_IOWR::<Buffer>(V, 17);
const STREAMON: libc::Ioctl = libc::_IOW::<i32>(V, 18);
const STREAMOFF: libc::Ioctl = libc::_IOW::<i32>(V, 19);
const S_PARM: libc::Ioctl = libc::_IOWR::<StreamParm>(V, 22);
const G_CTRL: libc::Ioctl = libc::_IOWR::<Ctrl>(V, 27);
const S_CTRL: libc::Ioctl = libc::_IOWR::<Ctrl>(V, 28);
const QUERYCTRL: libc::Ioctl = libc::_IOWR::<QueryCtrl>(V, 36);
const ENUM_FRAMESIZES: libc::Ioctl = libc::_IOWR::<FrmSizeEnum>(V, 74);

/// From the C header: MIPS encodes the direction in another way.
#[cfg(any(target_arch = "mips", target_arch = "arm"))]
const _: () = {
    let mips = cfg!(target_arch = "mips");
    assert!(QUERYCAP as u32 == if mips { 0x4068_5600 } else { 0x8068_5600 });
    assert!(STREAMON as u32 == if mips { 0x8004_5612 } else { 0x4004_5612 });
    assert!(S_FMT as u32 == 0xc0cc_5605 && DQBUF as u32 == 0xc050_5611);
};

/// Types made only of integers (and unions of them), valid for any bit
/// pattern and matching the kernel structure of their ioctl.
///
/// # Safety
/// The implementor must be such a type.
unsafe trait Plain: Copy {
    fn zeroed() -> Self {
        // SAFETY: all-zero is valid for every implementor.
        unsafe { std::mem::zeroed() }
    }
}
macro_rules! plain { ($($t:ty),*) => { $(
    // SAFETY: repr(C) integers, checked against the header by the size asserts.
    unsafe impl Plain for $t {}
)* } }
plain!(Capability, FmtDesc, Format, RequestBuffers, Buffer, StreamParm, QueryCtrl, Ctrl, FrmSizeEnum, i32);

/// `request` must be the constant above that was built for `T`.
fn ioctl<T: Plain>(file: &File, request: libc::Ioctl, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `arg` is a live, exclusive reference to the structure whose
        // size is part of `request`; the kernel accesses nothing beyond it.
        if unsafe { libc::ioctl(file.as_raw_fd(), request, std::ptr::from_mut(arg)) } >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

struct Mapping {
    ptr: *const u8,
    len: usize,
}

impl Mapping {
    fn new(file: &File, offset: u32, len: usize) -> io::Result<Self> {
        // SAFETY: a fresh mapping at an address the kernel chooses.
        let p = unsafe {
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), offset.into())
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: p.cast(), len })
    }
    fn get(&self, used: usize) -> &[u8] {
        // SAFETY: mapped for `len` bytes until drop. Callers read only buffers
        // they have dequeued, which the driver does not write to.
        unsafe { std::slice::from_raw_parts(self.ptr, used.min(self.len)) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: exactly the region mapped in `new`.
        unsafe { libc::munmap(self.ptr.cast_mut().cast(), self.len) };
    }
}

fn open_node(path: &str) -> io::Result<File> {
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{path}: {e}"));
    let file = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(named)?;
    if !file.metadata()?.file_type().is_char_device() {
        return Err(io::Error::other(format!("{path} is not a camera")));
    }
    Ok(file)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b)).into_owned()
}

/// `None` unless the node captures video in the single-planar way.
fn capability(file: &File) -> Option<Capability> {
    let mut c = Capability::zeroed();
    ioctl(file, QUERYCAP, &mut c).ok()?;
    let caps = if c.capabilities & CAP_DEVICE_CAPS != 0 { c.device_caps } else { c.capabilities };
    (caps & CAP_VIDEO_CAPTURE != 0 && caps & CAP_STREAMING != 0).then_some(c)
}

fn formats(file: &File) -> Vec<u32> {
    (0..64)
        .map_while(|index| {
            let mut d = FmtDesc { index, kind: CAPTURE, ..FmtDesc::zeroed() };
            ioctl(file, ENUM_FMT, &mut d).ok().map(|()| d.pixelformat)
        })
        .collect()
}

/// Capture nodes with at least one format, in numeric order. UVC cameras also
/// have a metadata node, which has none.
fn nodes() -> Vec<(String, File, Capability, Vec<u32>)> {
    let mut numbers: Vec<u32> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_prefix("video")?.parse().ok())
        .collect();
    numbers.sort_unstable();
    numbers
        .into_iter()
        .filter_map(|n| {
            let path = format!("/dev/video{n}");
            let file = open_node(&path).ok()?;
            let cap = capability(&file)?;
            let f = formats(&file);
            (!f.is_empty()).then_some((path, file, cap, f))
        })
        .collect()
}

fn usable(f: u32) -> bool {
    [MJPG, JPEG, YUYV, NV12].contains(&f)
}

fn resolve(cfg: &CameraConfig) -> io::Result<String> {
    if cfg.device != "auto" {
        return Ok(cfg.device.clone());
    }
    nodes().into_iter().find(|n| n.3.iter().any(|f| usable(*f))).map(|n| n.0).ok_or_else(|| {
        // Distinguish a missing camera from missing permission.
        let denied = std::fs::read_dir("/dev").into_iter().flatten().flatten().find_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix("video")?.parse::<u32>().ok()?;
            open_node(&format!("/dev/{name}")).err().filter(|e| e.kind() == io::ErrorKind::PermissionDenied)
        });
        denied.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no camera found"))
    })
}

pub fn camera_h264(cfg: &CameraConfig) -> CameraH264 {
    let Ok(path) = resolve(cfg) else { return CameraH264::None };
    let Some((own, cap)) = open_node(&path).ok().and_then(|f| Some((formats(&f), capability(&f)?))) else {
        return CameraH264::None;
    };
    let main = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone().into());
    let separate = nodes().into_iter().find(|(p, _, c, f)| {
        std::path::Path::new(p) != main
            && c.bus_info == cap.bus_info
            && c.card == cap.card
            && f.contains(&H264)
    });
    match separate {
        Some(n) => CameraH264::Separate(n.0),
        None if own.contains(&H264) => CameraH264::Shared,
        None => CameraH264::None,
    }
}

fn query(file: &File, id: u32) -> Option<QueryCtrl> {
    let mut q = QueryCtrl { id, ..QueryCtrl::zeroed() };
    ioctl(file, QUERYCTRL, &mut q).ok()?;
    (q.flags & (CTRL_DISABLED | CTRL_READ_ONLY) == 0 && q.maximum > q.minimum).then_some(q)
}

fn control_node(cfg: &CameraConfig) -> io::Result<File> {
    open_node(&resolve(cfg)?)
}

pub fn controls(cfg: &CameraConfig) -> Vec<(Control, i32)> {
    let Ok(file) = control_node(cfg) else { return Vec::new() };
    let get = |id| {
        let q = query(&file, id)?;
        let mut c = Ctrl { id, value: 0 };
        ioctl(&file, G_CTRL, &mut c).ok()?;
        Some((q, c.value))
    };
    let zoom = get(CID_ZOOM_ABSOLUTE).map(|(q, v)| (Control::Zoom, zoom_to_percent(v, q.minimum, q.maximum)));
    let focus = get(CID_FOCUS_AUTO).map(|(_, v)| (Control::Autofocus, v));
    zoom.into_iter().chain(focus).collect()
}

pub fn set_control(cfg: &CameraConfig, control: Control, value: i32) -> io::Result<()> {
    let file = control_node(cfg)?;
    let id = match control {
        Control::Zoom => CID_ZOOM_ABSOLUTE,
        Control::Autofocus => CID_FOCUS_AUTO,
    };
    let q = query(&file, id).ok_or_else(|| io::Error::other("not supported by this camera"))?;
    let value = match control {
        Control::Zoom => {
            let v = zoom_from_percent(value, q.minimum, q.maximum);
            v - (v - q.minimum) % q.step.max(1)
        }
        Control::Autofocus => value,
    };
    ioctl(&file, S_CTRL, &mut Ctrl { id, value })
}

/// UVC gives zoom as a focal length, so the widest value is 1x and others are
/// proportional. Cameras counting from zero get 100..500 spread over the range.
fn zoom_from_percent(percent: i32, min: i32, max: i32) -> i32 {
    let (p, lo, hi) = (i64::from(percent.max(100)), i64::from(min), i64::from(max));
    let v = if lo > 0 { lo * p / 100 } else { lo + (p - 100) * (hi - lo) / 400 };
    v.clamp(lo, hi) as i32
}

fn zoom_to_percent(value: i32, min: i32, max: i32) -> i32 {
    let (v, lo, hi) = (i64::from(value), i64::from(min), i64::from(max));
    let p = if lo > 0 { v * 100 / lo } else { 100 + (v - lo) * 400 / (hi - lo).max(1) };
    p.clamp(100, 100_000) as i32
}

pub struct V4l2Source {
    info: Info,
    pixelformat: u32,
    stride: usize,
    full_range: bool,
    streaming: bool,
    /// Buffer lent out by the last `next`.
    held: Option<Buffer>,
    maps: Vec<Mapping>,
    file: File,
}

impl V4l2Source {
    pub fn open(cfg: &CameraConfig, want: Want) -> io::Result<Self> {
        let path = resolve(cfg)?;
        let file = open_node(&path)?;
        let cap =
            capability(&file).ok_or_else(|| io::Error::other(format!("{path} does not capture video")))?;
        let have = formats(&file);
        let pixelformat = choose(&have, cfg, want).ok_or_else(|| {
            let have: Vec<_> = have.iter().map(|f| name(*f)).collect();
            io::Error::other(format!("{path} has no suitable picture format, only {}", have.join(", ")))
        })?;

        let mut f = Format { kind: CAPTURE, ..Format::zeroed() };
        f.fmt.pix = PixFormat {
            width: cfg.width,
            height: cfg.height,
            pixelformat,
            field: 1,
            ..FormatUnion::zeroed_pix()
        };
        ioctl(&file, S_FMT, &mut f)
            .map_err(|e| io::Error::new(e.kind(), format!("{path}: cannot set the format: {e}")))?;
        // SAFETY: every member of the union is valid for any bit pattern.
        let pix = unsafe { f.fmt.pix };
        if pix.pixelformat != pixelformat || pix.width == 0 || pix.height == 0 {
            return Err(io::Error::other(format!("{path} refused the format {}", name(pixelformat))));
        }

        let mut p = StreamParm { kind: CAPTURE, ..StreamParm::zeroed() };
        p.timeperframe = Fraction { numerator: 1, denominator: cfg.fps };
        let fps = match ioctl(&file, S_PARM, &mut p) {
            Ok(()) if p.timeperframe.numerator > 0 && p.timeperframe.denominator > 0 => {
                p.timeperframe.denominator as f32 / p.timeperframe.numerator as f32
            }
            _ => cfg.fps as f32,
        };
        // Best effort; few cameras have these.
        let _ = ioctl(&file, S_CTRL, &mut Ctrl { id: CID_JPEG_QUALITY, value: cfg.quality.into() });
        if pixelformat == H264 {
            let _ = ioctl(&file, S_CTRL, &mut Ctrl { id: CID_H264_I_PERIOD, value: (cfg.fps * 2) as i32 });
        }
        Ok(Self {
            info: Info {
                name: format!("{} ({path})", text(&cap.card)),
                format: name(pixelformat),
                width: pix.width,
                height: pix.height,
                fps,
                jpeg: matches!(pixelformat, MJPG | JPEG),
            },
            pixelformat,
            stride: pix.bytesperline as usize,
            full_range: pix.quantization == QUANTIZATION_FULL
                || pix.quantization == 0 && pix.colorspace == COLORSPACE_JPEG,
            streaming: false,
            held: None,
            maps: Vec::new(),
            file,
        })
    }

    fn start(&mut self) -> io::Result<()> {
        let mut r =
            RequestBuffers { count: BUFFERS, kind: CAPTURE, memory: MEMORY_MMAP, ..RequestBuffers::zeroed() };
        ioctl(&self.file, REQBUFS, &mut r)?;
        if r.count == 0 {
            return Err(io::Error::other("the camera has no buffers"));
        }
        for index in 0..r.count {
            let mut b = Buffer { index, kind: CAPTURE, memory: MEMORY_MMAP, ..Buffer::zeroed() };
            ioctl(&self.file, QUERYBUF, &mut b)?;
            // SAFETY: plain integers; `offset` is what QUERYBUF fills for MMAP.
            let offset = unsafe { b.m.offset };
            self.maps.push(Mapping::new(&self.file, offset, b.length as usize)?);
            ioctl(&self.file, QBUF, &mut b)?;
        }
        ioctl(&self.file, STREAMON, &mut (CAPTURE as i32))?;
        self.streaming = true;
        Ok(())
    }

    fn poll(&self, timeout: Duration) -> io::Result<bool> {
        let mut p = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut p, 1, timeout.as_millis() as i32) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(e) };
        }
        if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::other("the camera went away"));
        }
        Ok(n > 0)
    }

    fn dequeue(&self) -> io::Result<Option<Buffer>> {
        let mut b = Buffer { kind: CAPTURE, memory: MEMORY_MMAP, ..Buffer::zeroed() };
        match ioctl(&self.file, DQBUF, &mut b) {
            Ok(()) if (b.index as usize) < self.maps.len() => Ok(Some(b)),
            Ok(()) => Err(io::Error::other("bad buffer index")),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl FormatUnion {
    fn zeroed_pix() -> PixFormat {
        // SAFETY: every member of the union is valid for any bit pattern.
        unsafe { Format::zeroed().fmt.pix }
    }
}

impl Source for V4l2Source {
    fn info(&self) -> &Info {
        &self.info
    }

    fn next(&mut self) -> io::Result<Frame<'_>> {
        if !self.streaming {
            self.start()?;
        }
        if let Some(mut b) = self.held.take() {
            ioctl(&self.file, QBUF, &mut b)?;
        }
        let deadline = Instant::now() + FRAME_TIMEOUT;
        let buffer = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the camera sends no pictures"));
            }
            if !self.poll(left)? {
                continue;
            }
            let Some(mut b) = self.dequeue()? else { continue };
            // Catch up after slow processing; H.264 must stay complete.
            if self.pixelformat != H264 {
                while let Some(mut newer) = self.dequeue()? {
                    std::mem::swap(&mut b, &mut newer);
                    ioctl(&self.file, QBUF, &mut newer)?;
                }
            }
            if b.flags & BUF_FLAG_ERROR == 0 && b.bytesused > 0 {
                break b;
            }
            ioctl(&self.file, QBUF, &mut b)?;
        };
        self.held = Some(buffer);
        let data = self.maps[buffer.index as usize].get(buffer.bytesused as usize);
        let (stride, full_range) = (self.stride, self.full_range);
        Ok(match self.pixelformat {
            MJPG | JPEG => Frame::Jpeg(data),
            YUYV => Frame::Yuyv { data, stride: stride.max(self.info.width as usize * 2), full_range },
            NV12 => Frame::Nv12 { data, stride: stride.max(self.info.width as usize), full_range },
            _ => Frame::H264(data),
        })
    }

    fn keyframe(&mut self) {
        let _ = ioctl(&self.file, S_CTRL, &mut Ctrl { id: CID_FORCE_KEYFRAME, value: 1 });
    }
}

impl Drop for V4l2Source {
    fn drop(&mut self) {
        if self.streaming {
            let _ = ioctl(&self.file, STREAMOFF, &mut (CAPTURE as i32));
        }
    }
}

fn choose(have: &[u32], cfg: &CameraConfig, want: Want) -> Option<u32> {
    let order: &[u32] = match (want, cfg.format) {
        (Want::H264, _) => &[H264],
        (_, PixelFormat::Mjpeg) => &[MJPG, JPEG],
        (_, PixelFormat::Yuyv) => &[YUYV],
        (_, PixelFormat::Nv12) => &[NV12],
        // Turning MJPEG needs a decoder.
        (_, PixelFormat::Auto) if cfg.rotation != 0 && !cfg!(feature = "decode") => &[NV12, YUYV],
        (_, PixelFormat::Auto) => &[MJPG, JPEG, NV12, YUYV],
    };
    order.iter().copied().find(|f| have.contains(f))
}

fn name(f: u32) -> &'static str {
    match f {
        MJPG | JPEG => "MJPEG",
        YUYV => "YUYV",
        NV12 => "NV12",
        H264 => "H.264",
        _ => "other",
    }
}

pub fn list() -> Vec<String> {
    let mut out = Vec::new();
    for (path, file, cap, formats) in nodes() {
        out.push(format!("{path}  {}", text(&cap.card)));
        for f in formats.into_iter().filter(|f| usable(*f) || *f == H264) {
            let sizes: Vec<String> = (0..64)
                .map_while(|index| {
                    let mut s = FrmSizeEnum { index, pixelformat: f, ..FrmSizeEnum::zeroed() };
                    ioctl(&file, ENUM_FRAMESIZES, &mut s).ok()?;
                    let z = s.size;
                    (index == 0 || s.kind == FRMSIZE_DISCRETE).then(|| match s.kind {
                        FRMSIZE_DISCRETE => format!("{}x{}", z[0], z[1]),
                        _ => format!("{}x{} to {}x{}", z[0], z[3], z[1], z[4]),
                    })
                })
                .collect();
            out.push(format!("    {:6} {}", name(f), sizes.join(" ")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_round_trips() {
        assert_eq!(zoom_from_percent(250, 100, 500), 250);
        assert_eq!(zoom_from_percent(900, 100, 500), 500);
        assert_eq!(zoom_from_percent(100, 0, 60), 0);
        assert_eq!(zoom_from_percent(500, 0, 60), 60);
        assert_eq!(zoom_to_percent(30, 0, 60), 300);
        assert_eq!(zoom_to_percent(250, 100, 500), 250);
    }

    #[test]
    fn prefers_mjpeg() {
        let mut cfg = CameraConfig::default();
        assert_eq!(choose(&[YUYV, MJPG, H264], &cfg, Want::Picture), Some(MJPG));
        assert_eq!(choose(&[YUYV, MJPG, H264], &cfg, Want::H264), Some(H264));
        cfg.format = PixelFormat::Yuyv;
        assert_eq!(choose(&[YUYV, MJPG], &cfg, Want::Picture), Some(YUYV));
        assert_eq!(choose(&[H264], &cfg, Want::Picture), None);
    }

    /// Values printed by a C program including `linux/videodev2.h`.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn ioctl_numbers_match_the_header() {
        let all = [QUERYCAP, ENUM_FMT, S_FMT, REQBUFS, QUERYBUF, QBUF, DQBUF, STREAMON, STREAMOFF, S_PARM];
        let all = all.into_iter().chain([G_CTRL, S_CTRL, QUERYCTRL, ENUM_FRAMESIZES]).map(|n| n as u32);
        let header = [
            0x8068_5600,
            0xc040_5602,
            0xc0d0_5605,
            0xc014_5608,
            0xc058_5609,
            0xc058_560f,
            0xc058_5611,
            0x4004_5612,
            0x4004_5613,
            0xc0cc_5616,
            0xc008_561b,
            0xc008_561c,
            0xc044_5624,
            0xc02c_564a,
        ];
        assert_eq!(all.collect::<Vec<u32>>(), header);
    }

    #[test]
    fn a_file_is_not_a_camera() {
        assert!(open_node("/dev/null").is_ok_and(|f| capability(&f).is_none()));
        assert!(open_node("/etc/passwd").is_err());
    }
}
