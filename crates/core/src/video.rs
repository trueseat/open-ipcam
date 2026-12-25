//! Raw frames to JPEG, and JPEG helpers.
//!
//! The encoder is a small baseline 4:2:0 one that reads the camera's planes
//! directly, so chroma is never resampled and no RGB copy is made. The inner
//! loops work on fixed eight-lane arrays, which the compiler turns into SIMD.
use crate::media::YuvImage;
use std::f64::consts::FRAC_1_SQRT_2;

/// Position in the block (row * 8 + column) of each zigzag index.
#[rustfmt::skip]
const ZIGZAG: [u8; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10, 17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Example tables of ITU-T T.81 Annex K; quantisers in row order.
#[rustfmt::skip]
const LUMA_Q: [u8; 64] = [
    16, 11, 10, 16,  24,  40,  51,  61,
    12, 12, 14, 19,  26,  58,  60,  55,
    14, 13, 16, 24,  40,  57,  69,  56,
    14, 17, 22, 29,  51,  87,  80,  62,
    18, 22, 37, 56,  68, 109, 103,  77,
    24, 35, 55, 64,  81, 104, 113,  92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103,  99,
];
#[rustfmt::skip]
const CHROMA_Q: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

/// Code counts for lengths 1..=16, then the symbols in code order.
struct HuffSpec {
    class_id: u8,
    counts: [u8; 16],
    symbols: &'static [u8],
}

const DC_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
static DC_LUMA: HuffSpec = HuffSpec {
    class_id: 0x00,
    counts: [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
    symbols: &DC_SYMBOLS,
};
static DC_CHROMA: HuffSpec = HuffSpec {
    class_id: 0x01,
    counts: [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
    symbols: &DC_SYMBOLS,
};
#[rustfmt::skip]
static AC_LUMA: HuffSpec = HuffSpec {
    class_id: 0x10,
    counts: [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d],
    symbols: &[
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
        0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
        0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
        0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
        0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
        0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
        0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
        0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
        0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
        0xf9, 0xfa,
    ],
};
#[rustfmt::skip]
static AC_CHROMA: HuffSpec = HuffSpec {
    class_id: 0x11,
    counts: [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
    symbols: &[
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
        0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
        0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
        0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
        0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
        0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
        0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
        0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
        0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
        0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
        0xf9, 0xfa,
    ],
};

/// `(code, length)` for every symbol.
type HuffTable = [(u16, u8); 256];

fn huff_table(spec: &HuffSpec) -> HuffTable {
    let mut table = [(0, 0); 256];
    let mut symbols = spec.symbols.iter();
    let mut code = 0u16;
    for (len, &count) in (1u8..).zip(&spec.counts) {
        for &s in symbols.by_ref().take(count.into()) {
            table[usize::from(s)] = (code, len);
            code += 1;
        }
        code <<= 1;
    }
    table
}

fn write_dht(out: &mut Vec<u8>) {
    let specs = [&DC_LUMA, &AC_LUMA, &DC_CHROMA, &AC_CHROMA];
    let len: usize = 2 + specs.iter().map(|s| 17 + s.symbols.len()).sum::<usize>();
    out.extend([0xff, 0xc4, (len >> 8) as u8, len as u8]);
    for s in specs {
        out.push(s.class_id);
        out.extend(s.counts);
        out.extend(s.symbols);
    }
}

/// One image plane, already rotated: `at = origin + x * dx + y * dy`.
struct Plane<'a> {
    data: &'a [u8],
    origin: isize,
    dx: isize,
    dy: isize,
    w: usize,
    h: usize,
}

type Block = [[i32; 8]; 8];

impl<'a> Plane<'a> {
    /// Fails unless every pixel lies inside `data`.
    fn new(data: &'a [u8], w: usize, h: usize, stride: usize, step: usize, rot: u32) -> Result<Self, String> {
        let row = (w - 1).checked_mul(step).and_then(|n| n.checked_add(1)).ok_or("image too large")?;
        if h > 1 && stride < row {
            return Err(format!("row stride {stride} is shorter than a row of {row} bytes"));
        }
        // The last row may end right after its last pixel.
        let need = (h - 1).checked_mul(stride).and_then(|n| n.checked_add(row)).ok_or("image too large")?;
        if data.len() < need {
            return Err(format!("image plane has {} bytes, needs {need}", data.len()));
        }
        // `need` fits in a real slice, so everything below fits in isize.
        let (sx, sy) = (step as isize, if h > 1 { stride as isize } else { 0 });
        let (right, bottom) = ((w as isize - 1) * sx, (h as isize - 1) * sy);
        let (origin, dx, dy, w, h) = match rot {
            0 => (0, sx, sy, w, h),
            90 => (bottom, -sy, sx, h, w),
            180 => (right + bottom, -sx, -sy, w, h),
            270 => (right, sy, -sx, h, w),
            _ => return Err(format!("rotation {rot} is not 0, 90, 180 or 270")),
        };
        Ok(Self { data, origin, dx, dy, w, h })
    }

    /// Reads 8x8 pixels centred on zero, repeating the border outside the image.
    #[inline]
    fn block(&self, x0: usize, y0: usize, out: &mut Block) {
        let inside = x0 + 8 <= self.w && y0 + 8 <= self.h;
        for (j, row) in out.iter_mut().enumerate() {
            let y = if inside { y0 + j } else { (y0 + j).min(self.h - 1) };
            let start = self.origin + y as isize * self.dy;
            if inside && self.dx == 1 {
                let s = (start + x0 as isize) as usize;
                for (o, &p) in row.iter_mut().zip(&self.data[s..s + 8]) {
                    *o = i32::from(p) - 128;
                }
            } else {
                for (i, o) in row.iter_mut().enumerate() {
                    let x = if inside { x0 + i } else { (x0 + i).min(self.w - 1) };
                    *o = i32::from(self.data[(start + x as isize * self.dx) as usize]) - 128;
                }
            }
        }
    }
}

const FIX: u32 = 12;
#[inline(always)]
fn mul(a: i32, c: f64) -> i32 {
    (a * (c * f64::from(1 << FIX)) as i32) >> FIX
}

/// One-dimensional Arai-Agui-Nakajima DCT down all eight columns at once.
/// Output is scaled; [`Quant`] divides the scale out.
#[inline(always)]
fn dct_columns(d: &mut Block) {
    let [mut r0, mut r1, mut r2, mut r3, mut r4, mut r5, mut r6, mut r7] = *d;
    for i in 0..8 {
        let (s07, d07) = (r0[i] + r7[i], r0[i] - r7[i]);
        let (s16, d16) = (r1[i] + r6[i], r1[i] - r6[i]);
        let (s25, d25) = (r2[i] + r5[i], r2[i] - r5[i]);
        let (s34, d34) = (r3[i] + r4[i], r3[i] - r4[i]);

        let (a, b, c, e) = (s07 + s34, s16 + s25, s07 - s34, s16 - s25);
        let m = mul(c + e, FRAC_1_SQRT_2);
        r0[i] = a + b;
        r4[i] = a - b;
        r2[i] = c + m;
        r6[i] = c - m;

        let (p, q, r) = (d34 + d25, d25 + d16, d16 + d07);
        let z5 = mul(p - r, 0.382_683_433);
        let z2 = mul(p, 0.541_196_100) + z5;
        let z4 = mul(r, 1.306_562_965) + z5;
        let z3 = mul(q, FRAC_1_SQRT_2);
        let (hi, lo) = (d07 + z3, d07 - z3);
        r5[i] = lo + z2;
        r3[i] = lo - z2;
        r1[i] = hi + z4;
        r7[i] = hi - z4;
    }
    *d = [r0, r1, r2, r3, r4, r5, r6, r7];
}

#[inline(always)]
fn transpose(d: &Block) -> Block {
    let mut t = [[0; 8]; 8];
    for (i, row) in t.iter_mut().enumerate() {
        for (o, s) in row.iter_mut().zip(d) {
            *o = s[i];
        }
    }
    t
}

const RECIP_BITS: u32 = 20;
/// Extra precision carried through the transform.
const IN_SHIFT: u32 = 2;

struct Quant {
    /// Row order, as written to the file.
    table: [u8; 64],
    /// Reciprocals in the transposed order that the DCT leaves behind.
    recip: [[u32; 8]; 8],
}

impl Quant {
    fn new(base: &[u8; 64], quality: u8) -> Self {
        let q = u32::from(quality.clamp(1, 100));
        let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
        let table = base.map(|b| ((u32::from(b) * scale + 50) / 100).clamp(1, 255) as u8);
        let aan = |k: usize| match k {
            0 => 1.0,
            k => (k as f64 * std::f64::consts::PI / 16.0).cos() * std::f64::consts::SQRT_2,
        };
        let mut recip = [[0; 8]; 8];
        for (u, row) in recip.iter_mut().enumerate() {
            for (v, r) in row.iter_mut().enumerate() {
                let div = aan(u) * aan(v) * 8.0 * f64::from(1 << IN_SHIFT) * f64::from(table[v * 8 + u]);
                *r = (f64::from(1 << RECIP_BITS) / div).round() as u32;
            }
        }
        Self { table, recip }
    }
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    #[inline(always)]
    fn put(&mut self, value: u32, len: u32) {
        self.acc = (self.acc << len) | u64::from(value);
        self.bits += len;
        if self.bits >= 32 {
            self.bits -= 32;
            let word = (self.acc >> self.bits) as u32;
            let bytes = word.to_be_bytes();
            // True if some byte might be 0xff, which needs a zero stuffed after it.
            if word & word.wrapping_add(0x0101_0101) & 0x8080_8080 != word & 0x8080_8080 {
                for b in bytes {
                    self.push(b);
                }
            } else {
                self.out.extend_from_slice(&bytes);
            }
        }
    }
    fn push(&mut self, b: u8) {
        self.out.push(b);
        if b == 0xff {
            self.out.push(0);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        let pad = (8 - self.bits % 8) % 8;
        self.acc = (self.acc << pad) | ((1 << pad) - 1);
        self.bits += pad;
        while self.bits > 0 {
            self.bits -= 8;
            self.push((self.acc >> self.bits) as u8);
        }
        self.out
    }
    /// Huffman code of `run`/size followed by the value's magnitude bits.
    #[inline(always)]
    fn value(&mut self, table: &HuffTable, run: u32, v: i32) {
        let size = 32 - v.unsigned_abs().leading_zeros();
        let (code, len) = table[(run << 4 | size) as usize & 0xff];
        let low = (v + (v >> 31)) as u32 & ((1 << size) - 1);
        self.put(u32::from(code) << size | low, u32::from(len) + size);
    }
}

fn encode_block(b: &mut Block, q: &Quant, dc: &HuffTable, ac: &HuffTable, pred: &mut i32, w: &mut BitWriter) {
    for row in b.iter_mut() {
        for v in row {
            *v <<= IN_SHIFT;
        }
    }
    dct_columns(b);
    let mut b = transpose(b);
    dct_columns(&mut b);
    let mut levels = [0i32; 64];
    for ((out, row), recip) in levels.chunks_exact_mut(8).zip(&b).zip(&q.recip) {
        for i in 0..8 {
            let sign = row[i] >> 31;
            let mag = ((row[i] ^ sign) - sign) as u32;
            let level = (mag.wrapping_mul(recip[i]).wrapping_add(1 << (RECIP_BITS - 1)) >> RECIP_BITS) as i32;
            out[i] = (level.min(1023) ^ sign) - sign;
        }
    }
    let diff = levels[0] - *pred;
    *pred = levels[0];
    w.value(dc, 0, diff);

    let mut zz = [0i32; 64];
    let mut set = 0u64;
    for (k, (o, &pos)) in zz.iter_mut().zip(&ZIGZAG).enumerate().skip(1) {
        // `levels` is transposed: swap row and column.
        *o = levels[usize::from(pos >> 3 | (pos & 7) << 3)];
        set |= u64::from(*o != 0) << k;
    }
    let mut last = 0;
    while set != 0 {
        let k = set.trailing_zeros();
        set &= set - 1;
        let mut run = k - last - 1;
        while run > 15 {
            let (code, len) = ac[0xf0];
            w.put(code.into(), len.into());
            run -= 16;
        }
        w.value(ac, run, zz[k as usize]);
        last = k;
    }
    if last < 63 {
        let (code, len) = ac[0];
        w.put(code.into(), len.into());
    }
}

/// Encodes a baseline 4:2:0 JPEG. `rotation` is clockwise, in degrees: 0, 90,
/// 180 or 270. Returns the file with its width and height after rotation.
pub fn encode_jpeg(img: &YuvImage<'_>, quality: u8, rotation: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 || w > 65500 || h > 65500 {
        return Err(format!("image size {w}x{h} cannot be a JPEG"));
    }
    if !matches!(img.uv_pixel_stride, 1 | 2) {
        return Err(format!("chroma pixel stride {} is not 1 or 2", img.uv_pixel_stride));
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y = Plane::new(img.y, w, h, img.y_stride, 1, rotation)?;
    let u = Plane::new(img.u, cw, ch, img.uv_stride, img.uv_pixel_stride, rotation)?;
    let v = Plane::new(img.v, cw, ch, img.uv_stride, img.uv_pixel_stride, rotation)?;
    let (luma, chroma) = (Quant::new(&LUMA_Q, quality), Quant::new(&CHROMA_Q, quality));

    let mut out = Vec::with_capacity(1024 + w * h / 6);
    out.extend(b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00");
    out.extend([0xff, 0xdb, 0, 132]);
    for (id, q) in [(0, &luma), (1, &chroma)] {
        out.push(id);
        out.extend(ZIGZAG.iter().map(|&p| q.table[usize::from(p)]));
    }
    let (ow, oh) = (y.w as u16, y.h as u16);
    out.extend([0xff, 0xc0, 0, 17, 8]);
    out.extend(oh.to_be_bytes());
    out.extend(ow.to_be_bytes());
    out.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    write_dht(&mut out);
    out.extend([0xff, 0xda, 0, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let (dc_l, ac_l) = (huff_table(&DC_LUMA), huff_table(&AC_LUMA));
    let (dc_c, ac_c) = (huff_table(&DC_CHROMA), huff_table(&AC_CHROMA));
    let mut bits = BitWriter { out, acc: 0, bits: 0 };
    let mut pred = [0i32; 3];
    let mut b = [[0; 8]; 8];
    for my in 0..y.h.div_ceil(16) {
        for mx in 0..y.w.div_ceil(16) {
            for (bx, by) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                y.block(mx * 16 + bx, my * 16 + by, &mut b);
                encode_block(&mut b, &luma, &dc_l, &ac_l, &mut pred[0], &mut bits);
            }
            u.block(mx * 8, my * 8, &mut b);
            encode_block(&mut b, &chroma, &dc_c, &ac_c, &mut pred[1], &mut bits);
            v.block(mx * 8, my * 8, &mut b);
            encode_block(&mut b, &chroma, &dc_c, &ac_c, &mut pred[2], &mut bits);
        }
    }
    let mut out = bits.finish();
    out.extend([0xff, 0xd9]);
    Ok((out, ow.into(), oh.into()))
}

/// Splits an Annex B buffer into NAL units without start codes.
/// Bytes before the first start code are ignored.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut start = None;
    let mut push = |start: Option<usize>, end: usize| {
        let Some(s) = start else { return };
        // Zeros before a start code belong to it; no NAL unit ends in zero.
        let len = data[s..end].iter().rposition(|&b| b != 0).map_or(0, |p| p + 1);
        if len > 0 {
            nals.push(&data[s..s + len]);
        }
    };
    let mut i = 2;
    while i < data.len() {
        match data[i] {
            0 => i += 1,
            1 if data[i - 1] == 0 && data[i - 2] == 0 => {
                push(start, i - 2);
                start = Some(i + 1);
                i += 3;
            }
            _ => i += 3,
        }
    }
    push(start, data.len());
    nals
}

/// Calls `f` with the marker, its offset and its payload for each segment up to
/// and including SOS, until `f` returns a value.
fn find_segment<T>(data: &[u8], mut f: impl FnMut(u8, usize, &[u8]) -> Option<T>) -> Option<T> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xff {
            return None;
        }
        let marker = *data.get(at + 1)?;
        match marker {
            0xff => at += 1,
            0x01 | 0xd0..=0xd7 => at += 2,
            0xd9 => return None,
            _ => {
                let len = usize::from(u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]));
                let payload = data.get(at + 4..at + 2 + len.max(2))?;
                if let Some(t) = f(marker, at, payload) {
                    return Some(t);
                }
                if marker == 0xda {
                    return None;
                }
                at += 2 + len.max(2);
            }
        }
    }
}

/// Width and height from the SOF marker.
pub fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    find_segment(data, |marker, _, p| {
        if !matches!(marker, 0xc0..=0xcf) || matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return None;
        }
        let be = |i: usize| Some(u32::from(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?])));
        Some((be(3)?, be(1)?))
    })
    .filter(|&(w, h)| w > 0 && h > 0)
}

/// Webcam MJPEG often omits the Huffman tables; returns a complete JPEG.
/// Also drops zero padding after the image and adds a missing end marker.
/// Data that is not a JPEG comes back unchanged.
pub fn fix_mjpeg(data: &[u8]) -> Vec<u8> {
    let mut has_dht = false;
    let sos = find_segment(data, |marker, at, _| {
        has_dht |= marker == 0xc4;
        (marker == 0xda).then_some(at)
    });
    let Some(sos) = sos else { return data.to_vec() };
    let trimmed = data.iter().rposition(|&b| b != 0).map_or(data, |p| &data[..=p]);
    let ended = trimmed.ends_with(&[0xff, 0xd9]);
    let body = if ended { trimmed } else { data };
    let mut out = Vec::with_capacity(body.len() + 440);
    out.extend_from_slice(&body[..sos]);
    if !has_dht {
        write_dht(&mut out);
    }
    out.extend_from_slice(&body[sos..]);
    if !ended {
        out.extend([0xff, 0xd9]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smooth colour picture with some detail, as I420 planes without padding.
    fn picture(w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let y = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                (40 + x * 150 / w + y * 50 / h + (x / 5 + y / 7) % 2 * 12) as u8
            })
            .collect();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let u = (0..cw * ch).map(|i| (60 + (i % cw) * 120 / cw) as u8).collect();
        let v = (0..cw * ch).map(|i| (200 - (i / cw) * 120 / ch) as u8).collect();
        (y, u, v)
    }

    // The "RGB" transform hands out Y, Cb and Cr unconverted.
    fn decode(jpeg: &[u8]) -> (usize, usize, Vec<u8>) {
        let mut d = jpeg_decoder::Decoder::new(jpeg);
        d.set_color_transform(jpeg_decoder::ColorTransform::RGB);
        let p = d.decode().unwrap();
        let i = d.info().unwrap();
        (i.width.into(), i.height.into(), p)
    }

    /// Mean absolute error of (Y, U, V) against the source seen through `rot`.
    fn error(jpeg: &[u8], src: &(Vec<u8>, Vec<u8>, Vec<u8>), w: usize, h: usize, rot: u32) -> [f64; 3] {
        let (ow, oh, p) = decode(jpeg);
        assert_eq!((ow, oh), if matches!(rot, 0 | 180) { (w, h) } else { (h, w) });
        let mut e = [0.0; 3];
        for oy in 0..oh {
            for ox in 0..ow {
                let (x, y) = match rot {
                    0 => (ox, oy),
                    90 => (oy, h - 1 - ox),
                    180 => (w - 1 - ox, h - 1 - oy),
                    _ => (w - 1 - oy, ox),
                };
                let c = (y / 2) * w.div_ceil(2) + x / 2;
                let want = [src.0[y * w + x], src.1[c], src.2[c]];
                for k in 0..3 {
                    e[k] += (f64::from(p[(oy * ow + ox) * 3 + k]) - f64::from(want[k])).abs();
                }
            }
        }
        e.map(|v| v / (w * h) as f64)
    }

    #[test]
    fn encodes_all_layouts_and_rotations() {
        for (w, h) in [(64, 48), (1, 1), (17, 33), (97, 31), (8, 2), (320, 240)] {
            let src = picture(w, h);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            // Padded rows, the last one cut short, chroma interleaved as VUVU.
            let ys = w + 13;
            let mut y = vec![0; ys * (h - 1) + w];
            for r in 0..h {
                y[r * ys..r * ys + w].copy_from_slice(&src.0[r * w..][..w]);
            }
            let cs = cw * 2 + 6;
            let mut vu = vec![0; cs * (ch - 1) + cw * 2];
            for r in 0..ch {
                for c in 0..cw {
                    vu[r * cs + c * 2] = src.2[r * cw + c];
                    vu[r * cs + c * 2 + 1] = src.1[r * cw + c];
                }
            }
            for rot in [0, 90, 180, 270] {
                let planar = YuvImage {
                    width: w as u32,
                    height: h as u32,
                    y: &src.0,
                    u: &src.1,
                    v: &src.2,
                    y_stride: w,
                    uv_stride: cw,
                    uv_pixel_stride: 1,
                };
                let nv21 = YuvImage {
                    y: &y,
                    u: &vu[1..],
                    v: &vu[..vu.len() - 1],
                    y_stride: ys,
                    uv_stride: cs,
                    uv_pixel_stride: 2,
                    ..planar
                };
                let (a, ow, oh) = encode_jpeg(&planar, 95, rot).unwrap();
                let (b, ..) = encode_jpeg(&nv21, 95, rot).unwrap();
                assert!(a == b, "layouts differ at {w}x{h} rot {rot}");
                assert_eq!(jpeg_size(&a), Some((ow, oh)));
                let e = error(&a, &src, w, h, rot);
                // The decoder smooths chroma. Turning an odd-sized image moves chroma by half a sample.
                let limit = if rot != 0 && (w | h) % 2 == 1 { 10.0 } else { 7.0 };
                assert!(e[0] < 1.5 && e[1] < limit && e[2] < limit, "{w}x{h} rot {rot}: {e:?}");
            }
        }
    }

    #[test]
    fn extreme_content_and_quality() {
        // Checkerboards and noise give the largest coefficients.
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..64 * 64)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if seed >> 30 & 1 == 0 { 0 } else { 255 }
            })
            .collect();
        let checker: Vec<u8> = (0..64 * 64).map(|i| if (i + i / 64) % 2 == 0 { 0 } else { 255 }).collect();
        for y in [&noise, &checker, &vec![255; 64 * 64], &vec![0; 64 * 64]] {
            let img = YuvImage {
                width: 64,
                height: 64,
                y,
                u: &y[..1024],
                v: &y[..1024],
                y_stride: 64,
                uv_stride: 32,
                uv_pixel_stride: 1,
            };
            for q in [0, 1, 50, 100, 255] {
                let (j, ..) = encode_jpeg(&img, q, 0).unwrap();
                let (_, _, p) = decode(&j);
                if q >= 100 {
                    let e: f64 = p.chunks(3).zip(y.iter()).map(|(p, &y)| f64::from(p[0].abs_diff(y))).sum();
                    assert!(e / 4096.0 < 1.5, "quality {q}: {}", e / 4096.0);
                }
            }
        }
    }

    #[test]
    fn inconsistent_buffers_are_errors() {
        let (y, u, v) = picture(32, 32);
        let ok = YuvImage {
            width: 32,
            height: 32,
            y: &y,
            u: &u,
            v: &v,
            y_stride: 32,
            uv_stride: 16,
            uv_pixel_stride: 1,
        };
        assert!(encode_jpeg(&ok, 80, 0).is_ok());
        for bad in [
            YuvImage { width: 0, ..ok },
            YuvImage { height: 33, ..ok },
            YuvImage { width: u32::MAX, height: u32::MAX, ..ok },
            YuvImage { y: &y[1..], ..ok },
            YuvImage { u: &[], ..ok },
            YuvImage { v: &v[..200], ..ok },
            YuvImage { y_stride: 31, ..ok },
            YuvImage { y_stride: usize::MAX, ..ok },
            YuvImage { uv_stride: 0, ..ok },
            YuvImage { uv_pixel_stride: 0, ..ok },
            YuvImage { uv_pixel_stride: 2, ..ok },
            YuvImage { uv_pixel_stride: usize::MAX, ..ok },
        ] {
            for rot in [0, 90, 180, 270] {
                assert!(encode_jpeg(&bad, 80, rot).is_err());
            }
        }
        assert!(encode_jpeg(&ok, 80, 45).is_err());
    }

    #[test]
    fn annexb() {
        let d = [9, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 0, 1, 0x65, 0, 0, 3, 1, 0];
        assert_eq!(split_annexb(&d), [&[0x67u8, 1, 2][..], &[0x68, 3], &[0x65, 0, 0, 3, 1]]);
        for d in [&[][..], &[0], &[0, 0], &[0, 0, 1], &[1, 2, 3, 4], &[0, 0, 1, 0, 0, 1]] {
            assert!(split_annexb(d).is_empty());
        }
    }

    #[test]
    fn mjpeg_repair() {
        let (y, u, v) = picture(48, 32);
        let img = YuvImage {
            width: 48,
            height: 32,
            y: &y,
            u: &u,
            v: &v,
            y_stride: 48,
            uv_stride: 24,
            uv_pixel_stride: 1,
        };
        let (full, ..) = encode_jpeg(&img, 80, 0).unwrap();
        assert_eq!(fix_mjpeg(&full), full);
        let dht = full.windows(2).position(|w| w == [0xff, 0xc4]).unwrap();
        let len = 2 + usize::from(u16::from_be_bytes([full[dht + 2], full[dht + 3]]));
        let mut bare = full.clone();
        bare.drain(dht..dht + len);
        bare.extend([0; 9]);
        assert_eq!(fix_mjpeg(&bare), full);
        assert_eq!(fix_mjpeg(&full[..full.len() - 2]), full);
        assert_eq!(fix_mjpeg(b"junk"), b"junk");
        for n in 0..full.len() {
            let _ = (jpeg_size(&full[..n]), fix_mjpeg(&full[..n]));
        }
    }

    /// `cargo test --release -p ipcam-core bench_jpeg -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn bench_jpeg() {
        let (w, h) = (1280, 720);
        // Sensor noise makes the entropy coder work.
        let (mut y, u, v) = picture(w, h);
        let mut seed = 1u32;
        for p in &mut y {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *p = p.saturating_add((seed >> 28) as u8);
        }
        let img = YuvImage {
            width: w as u32,
            height: h as u32,
            y: &y,
            u: &u,
            v: &v,
            y_stride: w,
            uv_stride: w / 2,
            uv_pixel_stride: 1,
        };
        for rot in [0, 90] {
            let t = std::time::Instant::now();
            let mut bytes = 0;
            for _ in 0..100 {
                bytes = encode_jpeg(&img, 80, rot).unwrap().0.len();
            }
            println!("rotation {rot}: {:.2} ms/frame, {bytes} bytes", t.elapsed().as_secs_f64() * 10.0);
        }
    }
}
