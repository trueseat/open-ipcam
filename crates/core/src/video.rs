//! Raw frames to JPEG, and JPEG helpers.
use crate::media::YuvImage;

/// Clockwise rotation in degrees: 0, 90, 180 or 270.
pub fn encode_jpeg(_img: &YuvImage<'_>, _quality: u8, _rotation: u32) -> Result<(Vec<u8>, u32, u32), String> {
    todo!()
}

/// Splits an Annex B buffer into NAL units without start codes.
pub fn split_annexb(_data: &[u8]) -> Vec<&[u8]> {
    todo!()
}

/// Width and height from the SOF marker.
pub fn jpeg_size(_data: &[u8]) -> Option<(u32, u32)> {
    todo!()
}

/// Webcam MJPEG often omits the Huffman tables; returns a complete JPEG.
pub fn fix_mjpeg(_data: &[u8]) -> Vec<u8> {
    todo!()
}
