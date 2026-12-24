//! Media units exchanged between sources, the hub and the servers.
//! All `pts_us` values share one monotonic clock that starts near zero.
use bytes::Bytes;

#[derive(Debug, Clone)]
pub struct JpegFrame {
    pub data: Bytes,
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
}

/// One H.264 access unit. NAL units carry no start code or length prefix.
/// SPS/PPS travel in [`H264Params`], not here.
#[derive(Debug, Clone)]
pub struct H264Frame {
    pub nals: Vec<Bytes>,
    pub keyframe: bool,
    pub pts_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264Params {
    pub sps: Bytes,
    pub pps: Bytes,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Interleaved signed 16-bit little-endian PCM.
#[derive(Debug, Clone)]
pub struct PcmChunk {
    pub data: Bytes,
    pub pts_us: u64,
}

/// One raw AAC-LC access unit (no ADTS header).
#[derive(Debug, Clone)]
pub struct AacFrame {
    pub data: Bytes,
    pub pts_us: u64,
}

/// Borrowed 4:2:0 image as Android and V4L2 deliver it.
/// `uv_pixel_stride` is 1 for planar (I420) and 2 for semi-planar (NV12/NV21).
#[derive(Debug, Clone, Copy)]
pub struct YuvImage<'a> {
    pub width: u32,
    pub height: u32,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub y_stride: usize,
    pub uv_stride: usize,
    pub uv_pixel_stride: usize,
}
