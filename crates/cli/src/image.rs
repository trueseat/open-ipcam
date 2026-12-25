//! Full-range 4:2:0 pictures and the conversions into them.
use ipcam_core::media::YuvImage;

/// Planar 4:2:0, full range (as JPEG uses), no padding, even dimensions.
#[derive(Default, Clone)]
pub struct I420 {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Limited (16..235) to full range, for luma and chroma.
struct Expand {
    y: [u8; 256],
    c: [u8; 256],
}

static EXPAND: Expand = {
    let (mut y, mut c) = ([0; 256], [0; 256]);
    let mut i = 0;
    while i < 256 {
        y[i] = clamp(((i as i32 - 16) * 255 + 109) / 219);
        let d = (i as i32 - 128) * 255;
        c[i] = clamp(128 + (d + if d < 0 { -112 } else { 112 }) / 224);
        i += 1;
    }
    Expand { y, c }
};
static IDENTITY: Expand = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as u8;
        i += 1;
    }
    Expand { y: t, c: t }
};

const fn clamp(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

impl I420 {
    /// Sets the size, rounded down to even, and returns the three planes.
    pub fn reset(&mut self, width: usize, height: usize) -> (&mut [u8], &mut [u8], &mut [u8]) {
        self.width = width & !1;
        self.height = height & !1;
        let y = self.width * self.height;
        self.data.resize(y + y / 2, 0);
        let (a, bc) = self.data.split_at_mut(y);
        let (b, c) = bc.split_at_mut(y / 4);
        (a, b, c)
    }

    pub fn planes(&self) -> (&[u8], &[u8], &[u8]) {
        let y = self.width * self.height;
        (&self.data[..y], &self.data[y..y + y / 4], &self.data[y + y / 4..])
    }

    pub fn view(&self) -> YuvImage<'_> {
        let (y, u, v) = self.planes();
        YuvImage {
            width: self.width as u32,
            height: self.height as u32,
            y,
            u,
            v,
            y_stride: self.width,
            uv_stride: self.width / 2,
            uv_pixel_stride: 1,
        }
    }

    pub fn load_yuyv(
        &mut self,
        src: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        full: bool,
    ) -> Result<(), String> {
        let t = if full { &IDENTITY } else { &EXPAND };
        if stride < width * 2 || src.len() < stride * height {
            return Err("short YUYV frame".into());
        }
        let (yp, up, vp) = self.reset(width, height);
        let w = width & !1;
        for (r, line) in src.chunks_exact(stride).take(height & !1).enumerate() {
            for (d, s) in yp[r * w..][..w].chunks_exact_mut(2).zip(line.chunks_exact(4)) {
                d[0] = t.y[usize::from(s[0])];
                d[1] = t.y[usize::from(s[2])];
            }
            if r % 2 == 0 {
                let o = r / 2 * (w / 2);
                let uv = up[o..][..w / 2].iter_mut().zip(&mut vp[o..][..w / 2]);
                for ((u, v), s) in uv.zip(line.chunks_exact(4)) {
                    *u = t.c[usize::from(s[1])];
                    *v = t.c[usize::from(s[3])];
                }
            }
        }
        Ok(())
    }

    pub fn load_nv12(
        &mut self,
        src: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        full: bool,
    ) -> Result<(), String> {
        let t = if full { &IDENTITY } else { &EXPAND };
        if stride < width || src.len() < stride * height + stride * (height / 2) {
            return Err("short NV12 frame".into());
        }
        let (yp, up, vp) = self.reset(width, height);
        let (w, h) = (width & !1, height & !1);
        for (d, s) in yp.chunks_exact_mut(w).zip(src.chunks_exact(stride)) {
            for (d, s) in d.iter_mut().zip(s) {
                *d = t.y[usize::from(*s)];
            }
        }
        let uv = &src[stride * height..];
        let rows = up.chunks_exact_mut(w / 2).zip(vp.chunks_exact_mut(w / 2)).zip(uv.chunks_exact(stride));
        for ((u, v), s) in rows.take(h / 2) {
            for ((u, v), s) in u.iter_mut().zip(v).zip(s.chunks_exact(2)) {
                *u = t.c[usize::from(s[0])];
                *v = t.c[usize::from(s[1])];
            }
        }
        Ok(())
    }

    /// Rotates clockwise by 90, 180 or 270 degrees.
    pub fn rotated(&self, degrees: u32, out: &mut I420) {
        let (w, h) = if degrees == 180 { (self.width, self.height) } else { (self.height, self.width) };
        let (y, u, v) = self.planes();
        let (dy, du, dv) = out.reset(w, h);
        rotate_plane(y, self.width, self.height, degrees, dy);
        rotate_plane(u, self.width / 2, self.height / 2, degrees, du);
        rotate_plane(v, self.width / 2, self.height / 2, degrees, dv);
    }

    /// Luma averaged over 8x8 blocks, sized like a JPEG decoded at 1/8.
    pub fn small_luma(&self, out: &mut Vec<u8>) -> (u32, u32) {
        let (w, h) = (self.width.div_ceil(8), self.height.div_ceil(8));
        out.clear();
        for by in 0..h {
            let rows = by * 8..(by * 8 + 8).min(self.height);
            for bx in 0..w {
                let cols = bx * 8..(bx * 8 + 8).min(self.width);
                let n = (rows.len() * cols.len()) as u32;
                let sum: u32 = rows
                    .clone()
                    .map(|r| {
                        self.data[r * self.width..][cols.clone()].iter().map(|&p| u32::from(p)).sum::<u32>()
                    })
                    .sum();
                out.push((sum / n) as u8);
            }
        }
        (w as u32, h as u32)
    }
}

fn rotate_plane(src: &[u8], w: usize, h: usize, degrees: u32, dst: &mut [u8]) {
    if w == 0 || h == 0 {
        return;
    }
    match degrees {
        180 => dst.iter_mut().zip(src.iter().rev()).for_each(|(d, s)| *d = *s),
        90 => {
            for (x, row) in dst.chunks_exact_mut(h).enumerate() {
                for (i, d) in row.iter_mut().enumerate() {
                    *d = src[(h - 1 - i) * w + x];
                }
            }
        }
        _ => {
            for (i, row) in dst.chunks_exact_mut(h).enumerate() {
                let x = w - 1 - i;
                for (y, d) in row.iter_mut().enumerate() {
                    *d = src[y * w + x];
                }
            }
        }
    }
}

/// Largest picture accepted from a camera, against absurd JPEG headers.
#[cfg(feature = "decode")]
const MAX_SIDE: usize = 8192;

#[cfg(feature = "decode")]
#[derive(Default)]
pub struct JpegDecoder {
    planes: [Vec<u8>; 3],
}

#[cfg(feature = "decode")]
impl JpegDecoder {
    pub fn decode(&mut self, jpeg: &[u8], out: &mut I420) -> Result<(), String> {
        use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions};
        let e = |e: zune_jpeg::errors::DecodeErrors| e.to_string();
        let options = DecoderOptions::default().set_max_width(MAX_SIDE).set_max_height(MAX_SIDE);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
        d.decode_headers().map_err(e)?;
        let (w, h) = d.dimensions().ok_or("JPEG without a size")?;
        let mut raw = d.raw_output();
        let (n, layout) = raw.num_components().zip(raw.layout()).ok_or("JPEG without a layout")?;
        if (n != 1 && n != 3) || layout[0].width != w || layout[0].height != h {
            return Err("unsupported JPEG colour layout".into());
        }
        let mut strides = [0; 3];
        for i in 0..n {
            strides[i] = layout[i].stride;
            self.planes[i].resize(layout[i].byte_size, 0);
        }
        let [a, b, c] = &mut self.planes;
        let mut refs: [&mut [u8]; 3] = [a, b, c];
        raw.decode_into_planes_strided(&mut refs[..n], &strides[..n]).map_err(e)?;

        let (yp, up, vp) = out.reset(w, h);
        let ow = w & !1;
        for (d, s) in yp.chunks_exact_mut(ow).zip(self.planes[0].chunks_exact(strides[0])) {
            d.copy_from_slice(&s[..ow]);
        }
        if n == 1 {
            up.fill(128);
            vp.fill(128);
            return Ok(());
        }
        for (plane, i) in [(up, 1), (vp, 2)] {
            shrink(&self.planes[i], strides[i], layout[i].width, layout[i].height, plane, w / 2, h / 2);
        }
        Ok(())
    }

    /// Luma at one eighth of the size: only the DC terms, so it is cheap.
    pub fn small_luma(&mut self, jpeg: &[u8], out: &mut Vec<u8>) -> Result<(u32, u32), String> {
        use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
        let options = DecoderOptions::default()
            .set_max_width(MAX_SIDE)
            .set_max_height(MAX_SIDE)
            .jpeg_set_out_colorspace(ColorSpace::Luma)
            .jpeg_set_scale(zune_jpeg::JpegScale::Eighth);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
        *out = d.decode().map_err(|e| e.to_string())?;
        let (w, h) = d.dimensions().ok_or("JPEG without a size")?;
        let (w, h) = (w.div_ceil(8), h.div_ceil(8));
        if out.len() != w * h {
            return Err("unexpected JPEG scale".into());
        }
        Ok((w as u32, h as u32))
    }
}

/// Brings a chroma plane of any subsampling to `dw` x `dh`, averaging rows and
/// columns that are too many.
#[cfg(feature = "decode")]
fn shrink(src: &[u8], stride: usize, sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let (fx, fy) = ((sw / dw).max(1), (sh / dh).max(1));
    for (r, d) in dst.chunks_exact_mut(dw).enumerate() {
        let y0 = (r * sh / dh).min(sh - 1);
        let y1 = (y0 + fy - 1).min(sh - 1);
        let (a, b) = (&src[y0 * stride..][..sw], &src[y1 * stride..][..sw]);
        match fx {
            1 if sw >= dw => {
                for ((d, a), b) in d.iter_mut().zip(a).zip(b) {
                    *d = (u16::from(*a) + u16::from(*b)).div_ceil(2) as u8;
                }
            }
            2 => {
                for ((d, a), b) in d.iter_mut().zip(a.chunks_exact(2)).zip(b.chunks_exact(2)) {
                    let sum = u16::from(a[0]) + u16::from(a[1]) + u16::from(b[0]) + u16::from(b[1]);
                    *d = ((sum + 2) / 4) as u8;
                }
            }
            _ => {
                for (i, d) in d.iter_mut().enumerate() {
                    *d = a[(i * sw / dw).min(sw - 1)];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_moves_corners() {
        // 1 2 3
        // 4 5 6
        let src = [1, 2, 3, 4, 5, 6];
        let mut d = [0; 6];
        rotate_plane(&src, 3, 2, 90, &mut d);
        assert_eq!(d, [4, 1, 5, 2, 6, 3]);
        rotate_plane(&src, 3, 2, 270, &mut d);
        assert_eq!(d, [3, 6, 2, 5, 1, 4]);
        rotate_plane(&src, 3, 2, 180, &mut d);
        assert_eq!(d, [6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn yuyv_and_nv12_agree() {
        let (w, h) = (4, 2);
        let yuyv: Vec<u8> = [16, 90, 235, 240, 16, 90, 235, 240].repeat(h);
        let nv12: Vec<u8> = [16, 235, 16, 235].repeat(h).into_iter().chain([90, 240, 90, 240]).collect();
        let (mut a, mut b) = (I420::default(), I420::default());
        a.load_yuyv(&yuyv, w, h, w * 2, false).unwrap();
        b.load_nv12(&nv12, w, h, w, false).unwrap();
        assert_eq!(a.data, b.data);
        assert_eq!(a.data, [0, 255, 0, 255, 0, 255, 0, 255, 85, 85, 255, 255]);
        assert!(a.load_yuyv(&yuyv[1..], w, h, w * 2, false).is_err());
        assert!(b.load_nv12(&nv12[1..], w, h, w, false).is_err());
    }

    #[test]
    fn small_luma_averages() {
        let mut p = I420::default();
        p.reset(16, 10).0.fill(7);
        let mut out = Vec::new();
        assert_eq!(p.small_luma(&mut out), (2, 2));
        assert_eq!(out, [7; 4]);
    }

    #[cfg(feature = "decode")]
    #[test]
    fn broken_jpeg_is_an_error() {
        let mut d = JpegDecoder::default();
        assert!(d.decode(b"\xff\xd8\xff\xd9", &mut I420::default()).is_err());
        assert!(d.small_luma(b"nonsense", &mut Vec::new()).is_err());
    }
}
