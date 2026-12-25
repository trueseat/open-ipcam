//! Windows (Media Foundation) and macOS (AVFoundation) cameras through nokhwa.
use super::{Frame, Info, Source};
use crate::settings::{CameraConfig, PixelFormat};
use nokhwa::{
    Buffer, Camera,
    utils::{CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution},
};
use std::io;

pub struct NativeSource {
    info: Info,
    camera: Camera,
    frame: Option<Buffer>,
}

fn err(e: nokhwa::NokhwaError) -> io::Error {
    io::Error::other(e.to_string())
}

/// macOS asks the user once whether the program may use the camera.
fn permission() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if !nokhwa::nokhwa_check() {
        let (tx, rx) = std::sync::mpsc::channel();
        nokhwa::nokhwa_initialize(move |ok| {
            let _ = tx.send(ok);
        });
        if !rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or(false) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "allow camera access in System Settings, Privacy & Security, Camera",
            ));
        }
    }
    Ok(())
}

impl NativeSource {
    pub fn open(cfg: &CameraConfig) -> io::Result<Self> {
        permission()?;
        let index = match cfg.device.as_str() {
            "auto" => 0,
            d => d
                .parse()
                .map_err(|_| io::Error::other("the camera must be \"auto\", \"test\" or an index"))?,
        };
        let wanted: &[FrameFormat] = match cfg.format {
            PixelFormat::Auto => &[FrameFormat::MJPEG, FrameFormat::NV12, FrameFormat::YUYV],
            PixelFormat::Mjpeg => &[FrameFormat::MJPEG],
            PixelFormat::Yuyv => &[FrameFormat::YUYV],
            PixelFormat::Nv12 => &[FrameFormat::NV12],
        };
        let size = Resolution::new(cfg.width, cfg.height);
        let mut last = io::Error::other("no suitable picture format");
        for format in wanted {
            let only = [*format];
            let closest = RequestedFormatType::Closest(CameraFormat::new(size, *format, cfg.fps));
            match Camera::new(CameraIndex::Index(index), RequestedFormat::with_formats(closest, &only)) {
                Ok(camera) => {
                    let f = camera.camera_format();
                    let info = Info {
                        name: camera.info().human_name(),
                        format: match format {
                            FrameFormat::MJPEG => "MJPEG",
                            FrameFormat::NV12 => "NV12",
                            _ => "YUYV",
                        },
                        width: f.width(),
                        height: f.height(),
                        fps: f.frame_rate() as f32,
                        jpeg: *format == FrameFormat::MJPEG,
                    };
                    return Ok(Self { info, camera, frame: None });
                }
                Err(e) => last = err(e),
            }
        }
        Err(last)
    }
}

impl Source for NativeSource {
    fn info(&self) -> &Info {
        &self.info
    }
    fn next(&mut self) -> io::Result<Frame<'_>> {
        if !self.camera.is_stream_open() {
            self.camera.open_stream().map_err(err)?;
        }
        let frame = self.frame.insert(self.camera.frame().map_err(err)?);
        let data = frame.buffer();
        let height = self.info.height.max(1) as usize;
        Ok(match frame.source_frame_format() {
            FrameFormat::MJPEG => Frame::Jpeg(data),
            // The system may pad rows but does not say so.
            FrameFormat::NV12 => Frame::Nv12 { data, stride: data.len() * 2 / 3 / height, full_range: false },
            FrameFormat::YUYV => Frame::Yuyv { data, stride: data.len() / height, full_range: false },
            other => return Err(io::Error::other(format!("unexpected picture format {other}"))),
        })
    }
}

impl Drop for NativeSource {
    fn drop(&mut self) {
        let _ = self.camera.stop_stream();
    }
}

pub fn list() -> io::Result<Vec<String>> {
    permission()?;
    let api = nokhwa::native_api_backend().ok_or_else(|| io::Error::other("no camera system"))?;
    let cameras = nokhwa::query(api).map_err(err)?;
    Ok(cameras.iter().map(|c| format!("{}  {}", c.index(), c.human_name())).collect())
}
