//! G.711 and the resampling to 8 kHz mono it needs.
use crate::media::AudioFormat;

pub const RATE: u32 = 8000;

pub fn ulaw(s: i16) -> u8 {
    let sign = if s < 0 { 0x80 } else { 0 };
    let m = (s as i32).abs().min(32_635) + 132;
    let exp = 31 - m.leading_zeros() - 7;
    !(sign | (exp as u8) << 4 | (m >> (exp + 3)) as u8 & 0x0f)
}

pub fn alaw(s: i16) -> u8 {
    let (sign, m) = if s >= 0 { (0x80, s as i32 >> 3) } else { (0, !(s as i32) >> 3) };
    let code = if m < 32 {
        (m >> 1) as u8
    } else {
        let exp = 31 - m.leading_zeros() - 4;
        (exp as u8) << 4 | (m >> exp) as u8 & 0x0f
    };
    (sign | code) ^ 0x55
}

/// Streaming windowed-sinc resampler from interleaved s16le to 8 kHz mono.
pub struct Resampler {
    channels: usize,
    rate: u32,
    phases: usize,
    taps: usize,
    /// `phases` rows of `taps` coefficients.
    table: Vec<f32>,
    hist: Vec<f32>,
    /// Position of the next output within the current input sample, in 1/8000.
    frac: u32,
}

impl Resampler {
    pub fn new(f: AudioFormat) -> Self {
        let (mut a, mut b) = (f.sample_rate, RATE);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        // Exact for every usual rate; odd ones get the nearest of 256 phases.
        let phases = (RATE / a.max(1)).clamp(1, 256) as usize;
        let ratio = (f.sample_rate as f32 / RATE as f32).clamp(1.0, 24.0);
        let half = (8.0 * ratio).ceil();
        let taps = 2 * half as usize;
        // A little below half the lower rate, for the transition band.
        let cutoff = 0.92 / ratio;
        let mut table = Vec::with_capacity(phases * taps);
        for p in 0..phases {
            let row = table.len();
            for t in 0..taps {
                let x = t as f32 - (half - 1.0) - p as f32 / phases as f32;
                let px = std::f32::consts::PI * x;
                let sinc = if x == 0.0 { cutoff } else { (px * cutoff).sin() / px };
                let window = 0.5 + 0.5 * (px / half).cos();
                table.push(if x.abs() < half { sinc * window } else { 0.0 });
            }
            let sum: f32 = table[row..].iter().sum();
            table[row..].iter_mut().for_each(|c| *c /= sum);
        }
        Self {
            channels: f.channels.max(1) as usize,
            rate: f.sample_rate.max(1),
            phases,
            taps,
            table,
            hist: vec![0.0; taps - 1],
            frac: 0,
        }
    }

    pub fn push(&mut self, pcm: &[u8], out: &mut Vec<i16>) {
        self.hist.extend(pcm.chunks_exact(2 * self.channels).map(|frame| {
            let sum: i32 = frame.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]) as i32).sum();
            sum as f32 / self.channels as f32
        }));
        let mut at = 0;
        while at + self.taps <= self.hist.len() {
            let phase = self.frac as usize * self.phases / RATE as usize;
            let row = &self.table[phase * self.taps..][..self.taps];
            let v: f32 = row.iter().zip(&self.hist[at..]).map(|(c, s)| c * s).sum();
            out.push(v.round() as i16);
            let next = self.frac as u64 + self.rate as u64;
            at += (next / RATE as u64) as usize;
            self.frac = (next % RATE as u64) as u32;
        }
        // At high rates a step may pass the end of the data by a few samples.
        if at <= self.hist.len() {
            self.hist.drain(..at);
        } else {
            self.hist.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_values() {
        for (s, u, a) in [
            (0, 0xff, 0xd5),
            (-1, 0x7f, 0x55),
            (1000, 0xce, 0xfa),
            (-1000, 0x4e, 0x7a),
            (i16::MAX, 0x80, 0xaa),
            (i16::MIN, 0x00, 0x2a),
        ] {
            assert_eq!((ulaw(s), alaw(s)), (u, a), "{s}");
        }
    }

    fn rms(freq: f32, rate: u32, channels: u16) -> (usize, f32) {
        let mut pcm = Vec::new();
        for i in 0..rate {
            let s = (10_000.0 * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin()) as i16;
            (0..channels).for_each(|_| pcm.extend_from_slice(&s.to_le_bytes()));
        }
        let mut r = Resampler::new(AudioFormat { sample_rate: rate, channels });
        let mut out = vec![];
        for c in pcm.chunks(channels as usize * 2 * 441) {
            r.push(c, &mut out);
        }
        let mid = &out[1000..7000];
        (out.len(), (mid.iter().map(|s| (*s as f32).powi(2)).sum::<f32>() / mid.len() as f32).sqrt())
    }

    #[test]
    fn resampler_keeps_speech_and_removes_aliases() {
        for (rate, ch) in [(48_000, 2), (44_100, 1), (16_000, 1), (8_000, 1), (11_025, 1), (7_999, 1)] {
            let (n, level) = rms(1000.0, rate, ch);
            assert!((7980..=8001).contains(&n), "{rate}: {n}");
            assert!((level - 7071.0).abs() < 150.0, "{rate}: {level}");
        }
        assert!(rms(6000.0, 48_000, 1).1 < 30.0);
        assert!(rms(6000.0, 44_100, 1).1 < 30.0);
    }

    #[test]
    fn odd_formats_do_not_panic() {
        for (sample_rate, channels) in [(1, 1), (0, 0), (u32::MAX, 7), (384_000, 2)] {
            let mut r = Resampler::new(AudioFormat { sample_rate, channels });
            let mut out = vec![];
            r.push(&[1; 1001], &mut out);
            r.push(&[1; 5001], &mut out);
        }
    }
}
