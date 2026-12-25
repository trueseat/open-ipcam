//! Where pictures come from. All platform differences end here.
use crate::settings::CameraConfig;
use std::io;

#[cfg(any(windows, target_os = "macos"))]
mod native;
mod test;
#[cfg(target_os = "linux")]
mod v4l2;

/// One picture as the camera delivered it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum Frame<'a> {
    Jpeg(&'a [u8]),
    Yuyv {
        data: &'a [u8],
        stride: usize,
        full_range: bool,
    },
    Nv12 {
        data: &'a [u8],
        stride: usize,
        full_range: bool,
    },
    I420(&'a crate::image::I420),
    /// Annex B access unit.
    H264(&'a [u8]),
}

#[derive(Debug, Clone)]
pub struct Info {
    pub name: String,
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    /// The camera hands out finished JPEG pictures.
    pub jpeg: bool,
}

pub trait Source {
    fn info(&self) -> &Info;
    /// Waits for the next picture, skipping older ones. The camera may start
    /// only now. An error means the camera must be opened again.
    fn next(&mut self) -> io::Result<Frame<'_>>;
    /// Asks an encoding camera for a keyframe.
    fn keyframe(&mut self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// 100 = no zoom.
    Zoom,
    Autofocus,
}

/// Where the camera's own H.264 stream can be had.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraH264 {
    None,
    /// The same node, instead of JPEG.
    Shared,
    /// Another node of the same camera, at the same time as JPEG.
    Separate(String),
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Picture,
    H264,
}

pub fn open(cfg: &CameraConfig, want: Want) -> io::Result<Box<dyn Source>> {
    if cfg.device == "test" {
        return Ok(Box::new(test::TestSource::new(cfg)));
    }
    #[cfg(target_os = "linux")]
    return Ok(Box::new(v4l2::V4l2Source::open(cfg, want)?));
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = want;
        return Ok(Box::new(native::NativeSource::open(cfg)?));
    }
    #[allow(unreachable_code)]
    {
        let _ = want;
        Err(io::Error::other("no camera support on this system; use device = \"test\""))
    }
}

pub fn camera_h264(_cfg: &CameraConfig) -> CameraH264 {
    #[cfg(target_os = "linux")]
    if _cfg.device != "test" {
        return v4l2::camera_h264(_cfg);
    }
    CameraH264::None
}

/// Controls the camera has, with their current value.
pub fn controls(_cfg: &CameraConfig) -> Vec<(Control, i32)> {
    #[cfg(target_os = "linux")]
    if _cfg.device != "test" {
        return v4l2::controls(_cfg);
    }
    Vec::new()
}

pub fn set_control(_cfg: &CameraConfig, _control: Control, _value: i32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if _cfg.device != "test" {
        return v4l2::set_control(_cfg, _control, _value);
    }
    Err(io::Error::other("not supported by this camera"))
}

/// Human-readable list of cameras.
pub fn list() -> io::Result<Vec<String>> {
    #[cfg(target_os = "linux")]
    return Ok(v4l2::list());
    #[cfg(any(windows, target_os = "macos"))]
    return native::list();
    #[allow(unreachable_code)]
    Ok(Vec::new())
}
