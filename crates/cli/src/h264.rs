//! Software H.264 encoder.
use crate::image::I420;
use bytes::Bytes;
use ipcam_core::media::{H264Frame, H264Params};
use openh264::{
    Timestamp,
    encoder::{
        BitRate, Complexity, Encoder as Inner, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType,
        VuiConfig,
    },
    formats::YUVSource,
};
use std::time::{Duration, Instant};

const KEYFRAME_EVERY: Duration = Duration::from_secs(2);

pub struct Encoder {
    inner: Inner,
    limited: I420,
    size: (usize, usize),
    last_key: Option<Instant>,
}

impl Encoder {
    pub fn new(width: usize, height: usize, fps: f32, bitrate_kbps: u32) -> Result<Self, String> {
        let bps = match bitrate_kbps {
            0 => ((width * height) as f32 * fps * 0.12).clamp(200e3, 20e6) as u32,
            k => k * 1000,
        };
        let config = EncoderConfig::new()
            .profile(Profile::Baseline)
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(Complexity::Low)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bps))
            .max_frame_rate(FrameRate::from_hz(fps))
            .skip_frames(false)
            .scene_change_detect(false)
            .vui(VuiConfig::bt601());
        let inner = Inner::with_api_config(crate::codec::load().map_err(|e| e.to_string())?, config)
            .map_err(|e| e.to_string())?;
        Ok(Self { inner, limited: I420::default(), size: (width, height), last_key: None })
    }

    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// `None` when the encoder dropped the picture.
    pub fn encode(
        &mut self,
        picture: &I420,
        keyframe: bool,
        pts_us: u64,
    ) -> Result<Option<(H264Frame, Option<H264Params>)>, String> {
        to_limited(picture, &mut self.limited);
        let now = Instant::now();
        // The very first frame is a keyframe anyway, and the encoder cannot be
        // told anything before it.
        if self.last_key.is_some_and(|t| keyframe || now.duration_since(t) >= KEYFRAME_EVERY) {
            self.inner.force_intra_frame();
        }
        let out = self
            .inner
            .encode_at(&Limited(&self.limited), Timestamp::from_millis(pts_us / 1000))
            .map_err(|e| e.to_string())?;
        let (mut nals, mut sps, mut pps, mut key) = (Vec::new(), None, None, false);
        for layer in (0..out.num_layers()).filter_map(|i| out.layer(i)) {
            for nal in (0..layer.nal_count()).filter_map(|i| layer.nal_unit(i)) {
                let nal = strip_start_code(nal);
                let Some(first) = nal.first() else { continue };
                let bytes = Bytes::copy_from_slice(nal);
                match first & 0x1f {
                    7 => sps = Some(bytes),
                    8 => pps = Some(bytes),
                    t => {
                        key |= t == 5;
                        nals.push(bytes);
                    }
                }
            }
        }
        if nals.is_empty() {
            return Ok(None);
        }
        if key {
            self.last_key = Some(now);
        }
        let (width, height) = (picture.width as u32, picture.height as u32);
        let params = sps.zip(pps).map(|(sps, pps)| H264Params { sps, pps, width, height });
        Ok(Some((H264Frame { nals, keyframe: key, pts_us }, params)))
    }
}

fn strip_start_code(nal: &[u8]) -> &[u8] {
    nal.strip_prefix(&[0, 0, 0, 1]).or_else(|| nal.strip_prefix(&[0, 0, 1])).unwrap_or(nal)
}

/// Most players assume limited range whatever the stream says.
fn to_limited(src: &I420, dst: &mut I420) {
    let (y, u, v) = src.planes();
    let (dy, du, dv) = dst.reset(src.width, src.height);
    for (d, s) in dy.iter_mut().zip(y) {
        *d = ((u32::from(*s) * 219 + 127) / 255 + 16) as u8;
    }
    for (d, s) in du.iter_mut().zip(u).chain(dv.iter_mut().zip(v)) {
        *d = ((u32::from(*s) * 224 + 128 * 31 + 127) / 255) as u8;
    }
}

struct Limited<'a>(&'a I420);

impl YUVSource for Limited<'_> {
    fn dimensions(&self) -> (usize, usize) {
        (self.0.width, self.0.height)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.0.width, self.0.width / 2, self.0.width / 2)
    }
    fn y(&self) -> &[u8] {
        self.0.planes().0
    }
    fn u(&self) -> &[u8] {
        self.0.planes().1
    }
    fn v(&self) -> &[u8] {
        self.0.planes().2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(not(feature = "source-h264"), ignore = "needs the codec: open-ipcam get-codec")]
    #[test]
    fn first_and_requested_frames_are_keyframes() {
        let mut p = I420::default();
        p.reset(320, 180).0.fill(90);
        let mut e = Encoder::new(320, 180, 15.0, 0).unwrap();
        let (f, params) = e.encode(&p, false, 0).unwrap().unwrap();
        let params = params.unwrap();
        assert!(f.keyframe && params.sps[0] & 0x1f == 7 && params.pps[0] & 0x1f == 8);
        assert_eq!(params.sps[1], 66, "baseline profile");
        assert!(!e.encode(&p, false, 66_000).unwrap().unwrap().0.keyframe);
        assert!(e.encode(&p, true, 133_000).unwrap().unwrap().0.keyframe);
    }

    #[test]
    fn range_limits() {
        let (mut a, mut b) = (I420::default(), I420::default());
        let (y, u, v) = a.reset(4, 2);
        y.copy_from_slice(&[0, 255, 0, 255, 0, 255, 0, 255]);
        u.copy_from_slice(&[0, 128]);
        v.copy_from_slice(&[255, 128]);
        to_limited(&a, &mut b);
        assert_eq!(b.data, [16, 235, 16, 235, 16, 235, 16, 235, 16, 128, 240, 128]);
    }
}
