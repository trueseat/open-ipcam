//! Audio container helpers.
use crate::media::AudioFormat;

/// 44-byte header for an endless WAV stream.
pub fn wav_header(f: AudioFormat) -> [u8; 44] {
    let block = f.channels.saturating_mul(2);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    // The largest size tells players to read until the stream ends.
    h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&f.channels.to_le_bytes());
    h[24..28].copy_from_slice(&f.sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&f.sample_rate.saturating_mul(block.into()).to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    h
}

const AAC_RATES: [u32; 13] =
    [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// MPEG-4 sampling frequency index and channel configuration.
fn aac_ids(f: AudioFormat) -> Option<(u8, u8)> {
    let rate = AAC_RATES.iter().position(|&r| r == f.sample_rate)? as u8;
    let channels = match f.channels {
        n @ 1..=6 => n as u8,
        8 => 7,
        _ => return None,
    };
    Some((rate, channels))
}

/// 7-byte ADTS header for one raw AAC-LC access unit. `None` if ADTS cannot
/// express the format or the length.
pub fn adts_header(f: AudioFormat, payload_len: usize) -> Option<[u8; 7]> {
    let (rate, ch) = aac_ids(f)?;
    let len = payload_len.checked_add(7).filter(|&l| l < 1 << 13)?;
    Some([
        0xff,
        0xf1,
        (1 << 6) | (rate << 2) | (ch >> 2),
        ((ch & 3) << 6) | (len >> 11) as u8,
        (len >> 3) as u8,
        ((len & 7) << 5) as u8 | 0x1f,
        0xfc,
    ])
}

/// AudioSpecificConfig for AAC-LC. `None` for rates or channel counts AAC lacks.
pub fn aac_config(f: AudioFormat) -> Option<[u8; 2]> {
    let (rate, ch) = aac_ids(f)?;
    Some([(2 << 3) | (rate >> 1), (rate << 7) | (ch << 3)])
}

/// Sound level of a s16le chunk in dBFS mapped to 0..100: `100 + dBFS`, so one
/// step is 1 dB, a full-scale square wave is 100 and digital silence is 0.
pub fn level(pcm: &[u8]) -> f64 {
    let mut sum = 0f64;
    let mut n = 0u32;
    for s in pcm.chunks_exact(2) {
        let v = f64::from(i16::from_le_bytes([s[0], s[1]]));
        sum += v * v;
        n += 1;
    }
    if sum == 0.0 {
        return 0.0;
    }
    let rms = (sum / f64::from(n)).sqrt() / 32768.0;
    (100.0 + 20.0 * rms.log10()).clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: AudioFormat = AudioFormat { sample_rate: 44100, channels: 2 };

    #[test]
    fn wav() {
        let h = wav_header(F);
        assert_eq!(&h[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 176400);
        assert_eq!(h[32], 4);
    }

    #[test]
    fn aac() {
        assert_eq!(aac_config(F), Some([0x12, 0x10]));
        let h = adts_header(F, 100).unwrap();
        assert_eq!((h[0], h[1], h[2]), (0xff, 0xf1, 0x50));
        let len = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        assert_eq!(len, 107);
        assert!(adts_header(F, 8185).is_none() && adts_header(F, 8184).is_some());
        assert!(adts_header(F, usize::MAX).is_none());
        assert!(aac_config(AudioFormat { sample_rate: 12345, channels: 1 }).is_none());
        assert!(aac_config(AudioFormat { sample_rate: 8000, channels: 0 }).is_none());
    }

    #[test]
    fn levels() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0; 64]), 0.0);
        let full: Vec<u8> = std::iter::repeat_n(i16::MIN.to_le_bytes(), 50).flatten().collect();
        assert!((level(&full) - 100.0).abs() < 0.01);
        let tenth: Vec<u8> = std::iter::repeat_n(3277i16.to_le_bytes(), 50).flatten().collect();
        assert!((level(&tenth) - 80.0).abs() < 0.1);
    }
}
