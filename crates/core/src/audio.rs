//! Audio container helpers.
use crate::media::AudioFormat;

/// 44-byte header for an endless WAV stream.
pub fn wav_header(_f: AudioFormat) -> [u8; 44] {
    todo!()
}
/// 7-byte ADTS header for one raw AAC-LC access unit.
pub fn adts_header(_f: AudioFormat, _payload_len: usize) -> Option<[u8; 7]> {
    todo!()
}
/// AudioSpecificConfig for AAC-LC.
pub fn aac_config(_f: AudioFormat) -> Option<[u8; 2]> {
    todo!()
}
/// Sound level of a s16le chunk in dBFS mapped to 0..100.
pub fn level(_pcm: &[u8]) -> f64 {
    todo!()
}
