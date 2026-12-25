//! RTP/JPEG (RFC 2435). The format carries only quantisation tables, so a frame
//! must be baseline 4:2:0 or 4:2:2 with the standard Huffman tables.
use super::rtp::{MAX_PAYLOAD, Stream};

/// The parts of a JPEG that travel over RTP.
#[derive(Debug)]
pub struct Scan<'a> {
    kind: u8,
    width8: u8,
    height8: u8,
    restart: u16,
    /// Luma and chroma tables in zigzag order.
    quant: [&'a [u8]; 2],
    data: &'a [u8],
}

// Typical tables from ITU-T T.81 annex K: 16 code length counts, then symbols.
const DC_LUMA: &[u8] =
    &[0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA: &[u8] =
    &[0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
#[rustfmt::skip]
const AC_LUMA: &[u8] = &[
    0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d,
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71,
    0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72,
    0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
    0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
    0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
    0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
#[rustfmt::skip]
const AC_CHROMA: &[u8] = &[
    0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77,
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
    0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1,
    0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36,
    0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
    0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a,
    0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a,
    0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
    0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// `Err` says why the frame cannot be sent as RTP/JPEG.
pub fn parse(jpeg: &[u8]) -> Result<Scan<'_>, &'static str> {
    const SHORT: &str = "truncated JPEG";
    if !jpeg.starts_with(&[0xff, 0xd8]) {
        return Err("not a JPEG");
    }
    let mut at = 2;
    let mut tables: [Option<&[u8]>; 4] = [None; 4];
    // Kind, width/8, height/8, luma table, chroma table.
    let mut frame: Option<(u8, u8, u8, usize, usize)> = None;
    let mut restart = 0;
    loop {
        if *jpeg.get(at).ok_or(SHORT)? != 0xff {
            return Err("marker expected");
        }
        let marker = *jpeg.get(at + 1).ok_or(SHORT)?;
        if marker == 0xff {
            at += 1;
            continue;
        }
        let len =
            u16::from_be_bytes([*jpeg.get(at + 2).ok_or(SHORT)?, *jpeg.get(at + 3).ok_or(SHORT)?]) as usize;
        let seg = jpeg.get(at + 4..at + 2 + len).ok_or(SHORT)?;
        at += 2 + len;
        match marker {
            0xdb => {
                for t in seg.chunks(65) {
                    if t.len() != 65 || t[0] > 3 {
                        return Err("unsupported quantisation table");
                    }
                    tables[t[0] as usize] = Some(&t[1..]);
                }
            }
            0xc4 => {
                let mut seg = seg;
                while !seg.is_empty() {
                    let counts = seg.get(1..17).ok_or(SHORT)?;
                    let end = 17 + counts.iter().map(|c| *c as usize).sum::<usize>();
                    let standard = match seg[0] {
                        0x00 => DC_LUMA,
                        0x01 => DC_CHROMA,
                        0x10 => AC_LUMA,
                        0x11 => AC_CHROMA,
                        _ => return Err("non-standard Huffman table"),
                    };
                    if seg.get(1..end).ok_or(SHORT)? != standard {
                        return Err("non-standard Huffman table");
                    }
                    seg = &seg[end..];
                }
            }
            0xc0 => {
                let &[8, h1, h2, w1, w2, 3, _, luma, q0, _, 0x11, q1, _, 0x11, q2] = seg else {
                    return Err("not 8-bit 4:2:0 or 4:2:2");
                };
                let kind = match luma {
                    0x21 => 0,
                    0x22 => 1,
                    _ => return Err("not 8-bit 4:2:0 or 4:2:2"),
                };
                if q1 != q2 || q0 > 3 || q1 > 3 {
                    return Err("unsupported quantisation tables");
                }
                let blocks = |a, b| match u16::from_be_bytes([a, b]).div_ceil(8) {
                    0 => Err("no size"),
                    n => u8::try_from(n).map_err(|_| "larger than 2040 pixels"),
                };
                frame = Some((kind, blocks(w1, w2)?, blocks(h1, h2)?, q0 as usize, q1 as usize));
            }
            0xc1..=0xcf => return Err("not a baseline JPEG"),
            0xdd => restart = u16::from_be_bytes(seg.try_into().map_err(|_| "bad restart interval")?),
            0xda => {
                let &[3, _, 0x00, _, 0x11, _, 0x11, 0, 63, 0] = seg else {
                    return Err("unsupported scan");
                };
                let (kind, width8, height8, q0, q1) = frame.ok_or("scan before frame header")?;
                let quant = [tables[q0].ok_or("missing table")?, tables[q1].ok_or("missing table")?];
                let rest = &jpeg[at..];
                let end = rest
                    .windows(2)
                    .position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff | 0xd0..=0xd7))
                    .unwrap_or(rest.len());
                if end == 0 || end >= 1 << 24 || rest.get(end + 1).is_some_and(|m| *m != 0xd9) {
                    return Err("unsupported scan data");
                }
                return Ok(Scan { kind, width8, height8, restart, quant, data: &rest[..end] });
            }
            _ => {}
        }
    }
}

pub fn packetise(s: &mut Stream, out: &mut Vec<Vec<u8>>, ts: u32, scan: &Scan<'_>) {
    let mut at = 0;
    while at < scan.data.len() {
        let mut head = Vec::with_capacity(8 + 4 + 4 + 128);
        head.extend_from_slice(&(at as u32).to_be_bytes());
        // Types 64 and up announce a restart header; Q 255 means in-band tables.
        let kind = if scan.restart > 0 { scan.kind + 64 } else { scan.kind };
        head.extend_from_slice(&[kind, 255, scan.width8, scan.height8]);
        if scan.restart > 0 {
            head.extend_from_slice(&scan.restart.to_be_bytes());
            head.extend_from_slice(&[0xff, 0xff]);
        }
        if at == 0 {
            head.extend_from_slice(&[0, 0, 0, 128]);
            head.extend_from_slice(scan.quant[0]);
            head.extend_from_slice(scan.quant[1]);
        }
        let end = (at + MAX_PAYLOAD - head.len()).min(scan.data.len());
        s.packet(out, ts, end == scan.data.len(), &[&head, &scan.data[at..end]]);
        at = end;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Structurally valid frame; the scan is not real image data.
    pub fn sample(restart: bool, scan_len: usize) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xdb, 0, 132, 0];
        j.extend([1; 64]);
        j.push(1);
        j.extend([2; 64]);
        j.extend([0xff, 0xc0, 0, 17, 8, 1, 224, 2, 128, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        for (id, t) in [(0, DC_LUMA), (1, DC_CHROMA), (0x10, AC_LUMA), (0x11, AC_CHROMA)] {
            j.extend([0xff, 0xc4]);
            j.extend((t.len() as u16 + 3).to_be_bytes());
            j.push(id);
            j.extend(t);
        }
        if restart {
            j.extend([0xff, 0xdd, 0, 4, 0, 40]);
        }
        j.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
        j.extend((0..scan_len).map(|i| i as u8 & 0x7f));
        j.extend([0xff, 0x00, 0xff, 0xd1, 5, 0xff, 0xd9]);
        j
    }

    #[test]
    fn tables_have_their_stated_size() {
        for t in [DC_LUMA, DC_CHROMA, AC_LUMA, AC_CHROMA] {
            assert_eq!(t.len(), 16 + t[..16].iter().map(|c| *c as usize).sum::<usize>());
        }
    }

    #[test]
    fn round_trip() {
        for restart in [false, true] {
            let jpeg = sample(restart, 4000);
            let scan = parse(&jpeg).unwrap();
            assert_eq!((scan.kind, scan.width8, scan.height8), (1, 80, 60));
            let mut out = vec![];
            packetise(&mut Stream::new(26, 90_000), &mut out, 0, &scan);
            let extra = if restart { 4 } else { 0 };
            let mut data = vec![];
            for (i, p) in out.iter().enumerate() {
                assert!(p.len() <= MAX_PAYLOAD + 12);
                let body = &p[12..];
                assert_eq!(u32::from_be_bytes(body[..4].try_into().unwrap()) as usize, data.len());
                assert_eq!(body[4..8], [1 + 64 * restart as u8, 255, 80, 60]);
                if restart {
                    assert_eq!(body[8..12], [0, 40, 0xff, 0xff]);
                }
                let mut skip = 8 + extra;
                if i == 0 {
                    assert_eq!(body[skip..skip + 5], [0, 0, 0, 128, 1]);
                    assert_eq!(body[skip + 68], 2);
                    skip += 132;
                }
                assert_eq!(p[1] >> 7 == 1, i + 1 == out.len());
                data.extend_from_slice(&body[skip..]);
            }
            assert_eq!(data, scan.data);
            assert_eq!(data[4000..], [0xff, 0, 0xff, 0xd1, 5]);
        }
    }

    #[test]
    fn unsuitable_frames_are_refused() {
        let good = sample(true, 50);
        let patch = |from: &[u8], to: &[u8]| {
            let at = good.windows(from.len()).position(|w| w == from).unwrap();
            let mut j = good.clone();
            j[at..at + to.len()].copy_from_slice(to);
            parse(&j).map(|_| ()).unwrap_err()
        };
        assert_eq!(patch(&[0xff, 0xc0], &[0xff, 0xc2]), "not a baseline JPEG");
        assert_eq!(patch(&[1, 0x22, 0], &[1, 0x11, 0]), "not 8-bit 4:2:0 or 4:2:2");
        assert_eq!(patch(&[8, 1, 224, 2, 128], &[8, 1, 224, 16, 0]), "larger than 2040 pixels");
        assert_eq!(patch(&[0x7d, 1, 2, 3], &[0x7d, 2, 1, 3]), "non-standard Huffman table");
    }

    #[test]
    fn damaged_frames_do_not_panic() {
        let good = sample(true, 50);
        for n in 0..good.len() {
            let _ = parse(&good[..n]);
            for v in [0, 1, 0x7f, 0xff] {
                let mut j = good.clone();
                j[n] = v;
                if let Ok(s) = parse(&j) {
                    packetise(&mut Stream::new(26, 90_000), &mut vec![], 0, &s);
                }
            }
        }
    }
}
