//! RTP packetisation (RFC 3550, 6184, 3640, 3551) and RTCP sender reports.
use crate::media::H264Params;
use bytes::Bytes;

/// Largest RTP packet; leaves room for IP, UDP and a VPN tunnel.
const MAX_PACKET: usize = 1360;
const HEADER: usize = 12;
pub const MAX_PAYLOAD: usize = MAX_PACKET - HEADER;

/// One outgoing RTP stream.
pub struct Stream {
    pub ssrc: u32,
    pub seq: u16,
    pt: u8,
    clock: u32,
    offset: u32,
    packets: u32,
    octets: u32,
}

/// Media time to RTP units, wrapping.
fn units(pts_us: u64, clock: u32) -> u32 {
    let clock = clock as u64;
    ((pts_us / 1_000_000).wrapping_mul(clock)).wrapping_add(pts_us % 1_000_000 * clock / 1_000_000) as u32
}

impl Stream {
    pub fn new(pt: u8, clock: u32) -> Self {
        let r: [u8; 10] = super::random();
        let word = |i: usize| u32::from_be_bytes([r[i], r[i + 1], r[i + 2], r[i + 3]]);
        let seq = u16::from_be_bytes([r[8], r[9]]);
        Self { ssrc: word(0), seq, pt, clock, offset: word(4), packets: 0, octets: 0 }
    }

    pub fn started(&self) -> bool {
        self.packets > 0
    }

    pub fn timestamp(&self, pts_us: u64) -> u32 {
        units(pts_us, self.clock).wrapping_add(self.offset)
    }

    /// Appends one packet made of `parts` to `out`.
    pub fn packet(&mut self, out: &mut Vec<Vec<u8>>, ts: u32, marker: bool, parts: &[&[u8]]) {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let mut p = Vec::with_capacity(HEADER + len);
        p.extend_from_slice(&[0x80, (marker as u8) << 7 | self.pt]);
        p.extend_from_slice(&self.seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&self.ssrc.to_be_bytes());
        for part in parts {
            p.extend_from_slice(part);
        }
        self.seq = self.seq.wrapping_add(1);
        self.packets = self.packets.wrapping_add(1);
        self.octets = self.octets.wrapping_add(len as u32);
        out.push(p);
    }

    /// Sender report plus the CNAME that ties audio and video together.
    pub fn sender_report(&self, pts_us: u64, wall_us: u64, cname: &str) -> Vec<u8> {
        const UNIX_TO_NTP: u64 = 2_208_988_800;
        let mut p = vec![0x80, 200, 0, 6];
        let secs = (wall_us / 1_000_000 + UNIX_TO_NTP) as u32;
        let frac = ((wall_us % 1_000_000) << 32) / 1_000_000;
        for w in [self.ssrc, secs, frac as u32, self.timestamp(pts_us), self.packets, self.octets] {
            p.extend_from_slice(&w.to_be_bytes());
        }
        let cname = &cname.as_bytes()[..cname.len().min(64)];
        // The item list ends with at least one zero octet and is padded to a word.
        let words = (4 + 2 + cname.len()) / 4 + 1;
        let end = p.len() + 4 + words * 4;
        p.extend_from_slice(&[0x81, 202, 0, words as u8]);
        p.extend_from_slice(&self.ssrc.to_be_bytes());
        p.extend_from_slice(&[1, cname.len() as u8]);
        p.extend_from_slice(cname);
        p.resize(end, 0);
        p
    }
}

/// Smooths capture jitter out of audio timestamps: time advances by the number
/// of samples sent and only follows the capture clock after a real gap.
#[derive(Default)]
pub struct SampleClock {
    /// Expected time of the next sample.
    next_us: Option<u64>,
    /// Remainder in 1/rate microseconds, so that rounding never accumulates.
    rem: u64,
}

impl SampleClock {
    const MAX_DRIFT_US: u64 = 60_000;

    /// Time to stamp on `samples` samples captured at `pts_us`.
    pub fn stamp(&mut self, pts_us: u64, samples: usize, rate: u32) -> u64 {
        let at = match self.next_us {
            Some(n) if n.abs_diff(pts_us) <= Self::MAX_DRIFT_US => n,
            _ => {
                self.rem = 0;
                pts_us
            }
        };
        let rate = rate.max(1) as u64;
        let total = samples as u64 * 1_000_000 + self.rem;
        self.rem = total % rate;
        self.next_us = Some(at + total / rate);
        at
    }
}

/// One access unit. Parameter sets go in front of keyframes.
pub fn h264(s: &mut Stream, out: &mut Vec<Vec<u8>>, ts: u32, nals: &[Bytes], params: Option<&H264Params>) {
    // Only real NAL types: anything above 23 would be read as an aggregate.
    // Parameter sets and delimiters are ours to send.
    let nals: Vec<&Bytes> =
        nals.iter().filter(|n| n.first().is_some_and(|h| matches!(h & 0x1f, 1..=6 | 10..=23))).collect();
    if nals.is_empty() {
        return;
    }
    if let Some(p) = params {
        if 5 + p.sps.len() + p.pps.len() <= MAX_PAYLOAD {
            let nri = (p.sps[0] | p.pps[0]) & 0x60;
            let len = |b: &Bytes| (b.len() as u16).to_be_bytes();
            s.packet(out, ts, false, &[&[nri | 24], &len(&p.sps), &p.sps, &len(&p.pps), &p.pps]);
        } else {
            h264_nal(s, out, ts, &p.sps, false);
            h264_nal(s, out, ts, &p.pps, false);
        }
    }
    for (i, n) in nals.iter().enumerate() {
        h264_nal(s, out, ts, n, i + 1 == nals.len());
    }
}

fn h264_nal(s: &mut Stream, out: &mut Vec<Vec<u8>>, ts: u32, nal: &[u8], last: bool) {
    if nal.len() <= MAX_PAYLOAD {
        return s.packet(out, ts, last, &[nal]);
    }
    let (head, body) = (nal[0], &nal[1..]);
    let count = body.len().div_ceil(MAX_PAYLOAD - 2);
    for (i, chunk) in body.chunks(MAX_PAYLOAD - 2).enumerate() {
        let end = i + 1 == count;
        let fu = ((i == 0) as u8) << 7 | (end as u8) << 6 | head & 0x1f;
        s.packet(out, ts, last && end, &[&[head & 0xe0 | 28, fu], chunk]);
    }
}

/// AAC-hbr: 13-bit size, 3-bit index, one access unit per packet or fragments of it.
pub fn aac(s: &mut Stream, out: &mut Vec<Vec<u8>>, ts: u32, au: &[u8]) {
    if au.is_empty() || au.len() > 0x1fff {
        return;
    }
    let size = ((au.len() as u16) << 3).to_be_bytes();
    let count = au.len().div_ceil(MAX_PAYLOAD - 4);
    for (i, chunk) in au.chunks(MAX_PAYLOAD - 4).enumerate() {
        s.packet(out, ts, i + 1 == count, &[&[0, 16], &size, chunk]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream() -> Stream {
        Stream { seq: 0xffff, offset: 0, ..Stream::new(96, 90_000) }
    }
    fn marker(p: &[u8]) -> bool {
        p[1] & 0x80 != 0
    }

    #[test]
    fn header_and_timestamps() {
        let mut s = stream();
        let mut out = vec![];
        s.packet(&mut out, 7, true, &[b"ab", b"c"]);
        s.packet(&mut out, 7, false, &[b"d"]);
        assert_eq!(out[0][..8], [0x80, 0x80 | 96, 0xff, 0xff, 0, 0, 0, 7]);
        assert_eq!(&out[0][12..], b"abc");
        assert_eq!(out[1][2..4], [0, 0]);
        assert_eq!((s.packets, s.octets), (2, 4));
        assert_eq!(s.timestamp(1_500_000), 135_000);
        let _ = s.timestamp(u64::MAX);
    }

    #[test]
    fn h264_round_trip() {
        let params = H264Params {
            sps: b"\x67sps".as_slice().into(),
            pps: b"\x68pp".as_slice().into(),
            width: 1,
            height: 1,
        };
        let big: Vec<u8> = std::iter::once(0x65).chain((0..5000).map(|i| i as u8)).collect();
        // The in-band SPS, the aggregate and the empty unit must not get through.
        let nals: Vec<Bytes> = vec![
            b"\x67x".as_slice().into(),
            b"\x06sei".as_slice().into(),
            Bytes::new(),
            big.clone().into(),
            b"\x78bad".as_slice().into(),
        ];
        let mut out = vec![];
        h264(&mut stream(), &mut out, 1, &nals, Some(&params));
        assert_eq!(&out[0][12..], b"\x78\x00\x04\x67sps\x00\x03\x68pp");
        assert_eq!(&out[1][12..], b"\x06sei");
        let mut rebuilt = vec![out[2][12] & 0xe0 | out[2][13] & 0x1f];
        let fu = &out[2..];
        for (i, p) in fu.iter().enumerate() {
            assert!(p.len() <= MAX_PACKET);
            assert_eq!(p[12] & 0x1f, 28);
            assert_eq!(p[13] & 0x80 != 0, i == 0);
            assert_eq!(p[13] & 0x40 != 0, i + 1 == fu.len());
            rebuilt.extend_from_slice(&p[14..]);
        }
        assert_eq!(rebuilt, big);
        assert!(out.iter().enumerate().all(|(i, p)| marker(p) == (i + 1 == out.len())));
        // Exactly at the limit: no fragmentation.
        out.clear();
        h264(&mut stream(), &mut out, 1, &[vec![0x41; MAX_PAYLOAD].into()], None);
        assert_eq!(out.len(), 1);
        out.clear();
        h264(&mut stream(), &mut out, 1, &[vec![0x41; MAX_PAYLOAD + 1].into()], None);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn aac_headers() {
        let mut out = vec![];
        aac(&mut stream(), &mut out, 1, &[9; 300]);
        assert_eq!(out[0][12..17], [0, 16, 0x09, 0x60, 9]);
        assert!(marker(&out[0]));
        out.clear();
        aac(&mut stream(), &mut out, 1, &[9; 3000]);
        assert_eq!(out.len(), 3);
        assert!(!marker(&out[0]) && marker(&out[2]));
        out.clear();
        aac(&mut stream(), &mut out, 1, &[9; 9000]);
        assert!(out.is_empty());
    }

    #[test]
    fn sender_report_layout() {
        for cname in ["", "a", "ab", "abc", "abcd"] {
            let p = stream().sender_report(1_000_000, 1_500_000, cname);
            assert_eq!(p.len() % 4, 0);
            assert_eq!(p[8..16], [0x83, 0xaa, 0x7e, 0x81, 0x80, 0, 0, 0]);
            assert_eq!(p[16..20], 90_000u32.to_be_bytes());
            let words = u16::from_be_bytes([p[30], p[31]]) as usize;
            assert_eq!(p.len(), 28 + (words + 1) * 4);
            assert_eq!(p.last(), Some(&0));
        }
    }

    #[test]
    fn sample_clock_smooths_but_follows_gaps() {
        let mut c = SampleClock::default();
        assert_eq!(c.stamp(1000, 1024, 48_000), 1000);
        assert_eq!(c.stamp(30_000, 1024, 48_000), 22_333);
        assert_eq!(c.stamp(40_000, 1024, 48_000), 43_666);
        assert_eq!(c.stamp(65_000, 0, 48_000), 65_000);
        assert_eq!(c.stamp(900_000, 480, 48_000), 900_000);
    }
}
