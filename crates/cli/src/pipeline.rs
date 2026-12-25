//! Moves pictures from the camera to the hub, doing only the work that is
//! needed right now and reopening the camera whenever it fails.
use crate::{
    device::Controls,
    image::I420,
    settings::{CameraConfig, H264Mode},
    source::{self, CameraH264, Frame, Want},
};
use bytes::Bytes;
use ipcam_core::{
    Demand, Hub, State,
    media::{H264Frame, H264Params, JpegFrame},
    motion::MotionDetector,
    video,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// The camera keeps running this long after the last viewer, because the next
/// snapshot often follows soon.
const LINGER: Duration = Duration::from_secs(10);
const IDLE_CHECK: Duration = Duration::from_millis(500);
const MOTION_EVERY: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// How long the camera may run at start to learn its H.264 parameters.
const PARAMS_WAIT: Duration = Duration::from_secs(10);

pub struct Shared {
    pub hub: Arc<Hub>,
    pub state: Arc<State>,
    pub controls: Arc<Controls>,
    pub camera: CameraConfig,
    pub start: Instant,
    pub stop: AtomicBool,
    pub runtime: tokio::runtime::Handle,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
    fn pts_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
    fn sleep(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopped() && Instant::now() < end {
            std::thread::sleep(IDLE_CHECK.min(end.saturating_duration_since(Instant::now())));
        }
    }
    /// Returns when the demand changes, or after a moment.
    fn wait_for_demand(&self, demand: &mut watch::Receiver<Demand>) {
        let changed = async {
            let _ = tokio::time::timeout(IDLE_CHECK, demand.changed()).await;
        };
        self.runtime.block_on(changed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum H264Source {
    None,
    Software,
    /// The camera switches between JPEG and H.264.
    Shared,
    /// Another thread reads the camera's H.264 node.
    Separate,
}

/// Whether the software encoder can be used; if not, what to tell the user.
fn software_encoder(mode: H264Mode) -> Result<(), Option<String>> {
    if matches!(mode, H264Mode::Off | H264Mode::Camera) {
        return Err(None);
    }
    #[cfg(feature = "h264")]
    return crate::codec::load().map(drop).map_err(|e| Some(e.to_string()));
    #[cfg(not(feature = "h264"))]
    Err(None)
}

/// `software`: whether there is an encoder to fall back on.
fn choose_h264(mode: H264Mode, rotation: u32, camera: &CameraH264, software: bool) -> H264Source {
    match (mode, camera) {
        (H264Mode::Off, _) => H264Source::None,
        (H264Mode::Software, _) if software => H264Source::Software,
        (H264Mode::Software, _) => H264Source::None,
        (H264Mode::Auto, _) if rotation != 0 && software => H264Source::Software,
        (H264Mode::Auto, _) if rotation != 0 => H264Source::None,
        (_, CameraH264::Separate(_)) => H264Source::Separate,
        (H264Mode::Auto, _) if software => H264Source::Software,
        (_, CameraH264::Shared) => H264Source::Shared,
        _ => H264Source::None,
    }
}

/// Runs until `shared.stop`; never gives up on the camera.
pub fn run(shared: &Arc<Shared>) {
    // Until the camera has shown what it can do itself.
    let software = software_encoder(shared.camera.h264).is_ok();
    let expected = choose_h264(shared.camera.h264, shared.camera.rotation, &CameraH264::None, software);
    shared.hub.set_encoders(expected != H264Source::None, false);
    let mut p = Pipeline::new(shared.clone());
    let mut demand = shared.hub.demand();
    let mut backoff = Duration::from_secs(1);
    let mut last_error = String::new();
    while !shared.stopped() {
        demand.borrow_and_update();
        if p.opened && !p.wanted(&demand.borrow()) {
            shared.wait_for_demand(&mut demand);
            continue;
        }
        let began = Instant::now();
        let result = p.session(&mut demand);
        if p.motion.is_some() {
            // A fresh detector reports no motion; otherwise the last value would
            // stick while no pictures arrive. Settings stay as they are.
            p.motion = Some(MotionDetector::new(shared.state.clone()));
        }
        match result {
            Ok(()) => last_error.clear(),
            Err(e) => {
                // A camera that worked for a while deserves a quick retry.
                if began.elapsed() > MAX_BACKOFF {
                    backoff = Duration::from_secs(1);
                    last_error.clear();
                }
                let e = e.to_string();
                if e != last_error {
                    tracing::warn!("camera: {e}; trying again");
                    last_error = e;
                }
                shared.sleep(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        }
        backoff = Duration::from_secs(1);
    }
}

struct Pipeline {
    shared: Arc<Shared>,
    opened: bool,
    h264: H264Source,
    /// Shared mode: until when to run the camera to learn SPS and PPS.
    params_until: Option<Instant>,
    motion: Option<MotionDetector>,
    small: Vec<u8>,
    picture: I420,
    turned: I420,
    #[cfg(feature = "decode")]
    decoder: crate::image::JpegDecoder,
    #[cfg(feature = "h264")]
    encoder: Option<crate::h264::Encoder>,
}

impl Pipeline {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            opened: false,
            h264: H264Source::None,
            params_until: None,
            motion: None,
            small: Vec::new(),
            picture: I420::default(),
            turned: I420::default(),
            #[cfg(feature = "decode")]
            decoder: Default::default(),
            #[cfg(feature = "h264")]
            encoder: None,
        }
    }

    fn wants_h264_mode(&self, d: &Demand) -> bool {
        self.h264 == H264Source::Shared && (d.h264 > 0 || self.learning_params())
    }

    fn learning_params(&self) -> bool {
        self.params_until.is_some_and(|t| Instant::now() < t)
            && self.shared.hub.h264_params().borrow().is_none()
    }

    fn wanted(&self, d: &Demand) -> bool {
        d.jpeg > 0
            || (d.h264 > 0 && matches!(self.h264, H264Source::Software | H264Source::Shared))
            || self.learning_params()
            || (self.motion.is_some() && self.shared.state.is_on("motion_detect"))
    }

    /// One period with the camera open. `Ok` when nobody needs it any more or
    /// it must change its format.
    fn session(&mut self, demand: &mut watch::Receiver<Demand>) -> io::Result<()> {
        let shared = self.shared.clone();
        if !self.opened {
            self.first_open()?;
            return Ok(());
        }
        let h264 = self.wants_h264_mode(&demand.borrow());
        let mut source = source::open(&shared.camera, if h264 { Want::H264 } else { Want::Picture })?;
        let info = source.info().clone();
        shared.controls.camera_opened(&shared.state, self.encodes_jpeg(info.jpeg));
        tracing::debug!("{}: {} {}x{} at {} fps", info.name, info.format, info.width, info.height, info.fps);

        let mut last_wanted = Instant::now();
        let mut watching_h264 = 0;
        let mut last_motion: Option<Instant> = None;
        let mut pace = Pace::new(info.fps, shared.camera.fps);
        while !shared.stopped() {
            let d = *demand.borrow_and_update();
            if self.wanted(&d) {
                last_wanted = Instant::now();
            } else if last_wanted.elapsed() > LINGER {
                tracing::debug!("camera is idle");
                return Ok(());
            }
            if d.video() > 0 && self.wants_h264_mode(&d) != h264 {
                return Ok(());
            }
            // Whoever starts watching needs a keyframe.
            let new_viewer = d.h264 > watching_h264;
            watching_h264 = d.h264;
            if new_viewer {
                shared.controls.keyframe.store(true, Relaxed);
            }
            if h264 && shared.controls.keyframe.swap(false, Relaxed) {
                source.keyframe();
            }

            let frame = source.next()?;
            let pts_us = shared.pts_us();
            if let Frame::H264(data) = frame {
                push_camera_h264(&shared.hub, data, info.width, info.height, pts_us);
                continue;
            }
            if !pace.due() {
                continue;
            }
            let motion = self.motion.is_some()
                && shared.state.is_on("motion_detect")
                && last_motion.is_none_or(|t| t.elapsed() >= MOTION_EVERY);
            if motion {
                last_motion = Some(Instant::now());
            }
            let need =
                Need { jpeg: d.jpeg > 0, h264: d.h264 > 0 && self.h264 == H264Source::Software, motion };
            if let Err(e) = self.process(frame, info.width as usize, info.height as usize, need, pts_us) {
                // Webcams produce a broken picture now and then.
                tracing::debug!("picture skipped: {e}");
            }
        }
        Ok(())
    }

    fn encodes_jpeg(&self, camera_jpeg: bool) -> bool {
        !camera_jpeg || self.shared.camera.rotation != 0
    }

    /// Learns what the camera can do, without starting the picture stream.
    fn first_open(&mut self) -> io::Result<()> {
        let shared = self.shared.clone();
        let cam = &shared.camera;
        let info = source::open(cam, Want::Picture)?.info().clone();
        tracing::info!(
            "camera: {}, {} {}x{} at {} fps",
            info.name,
            info.format,
            info.width,
            info.height,
            info.fps
        );
        if (info.width, info.height) != (cam.width, cam.height) {
            tracing::warn!("the camera does not offer {}x{}", cam.width, cam.height);
        }
        shared.controls.camera_opened(&shared.state, self.encodes_jpeg(info.jpeg));

        let camera_h264 = source::camera_h264(cam);
        let software = software_encoder(cam.h264);
        self.h264 = choose_h264(cam.h264, cam.rotation, &camera_h264, software.is_ok());
        shared.hub.set_encoders(self.h264 != H264Source::None, false);
        match self.h264 {
            H264Source::None => match software {
                Err(Some(why)) => tracing::warn!("{why}"),
                _ => tracing::info!("no H.264 stream; JPEG only"),
            },
            H264Source::Software => {
                tracing::info!("H.264 from the software encoder");
                self.prime_encoder(&info);
            }
            H264Source::Shared => {
                tracing::info!("H.264 from the camera; JPEG pauses while H.264 is watched");
                self.params_until = Some(Instant::now() + PARAMS_WAIT);
            }
            H264Source::Separate => {
                if let CameraH264::Separate(node) = camera_h264 {
                    tracing::info!("H.264 from the camera at {node}");
                    let shared = shared.clone();
                    std::thread::Builder::new()
                        .name("h264".into())
                        .spawn(move || camera_h264_thread(&shared, &node))?;
                }
            }
        }
        if cfg!(feature = "decode") || !info.jpeg {
            self.motion = Some(MotionDetector::new(shared.state.clone()));
            if !cam.motion_detect {
                let _ = shared.state.set("motion_detect", "off");
            }
        }
        self.opened = true;
        Ok(())
    }

    /// Encodes one grey picture so that clients can learn the stream's
    /// parameters before the first real one.
    #[cfg_attr(not(feature = "h264"), allow(clippy::unused_self))]
    fn prime_encoder(&mut self, _info: &source::Info) {
        #[cfg(feature = "h264")]
        {
            let (mut w, mut h) = (_info.width as usize, _info.height as usize);
            if !self.shared.camera.rotation.is_multiple_of(180) {
                (w, h) = (h, w);
            }
            let mut grey = I420::default();
            grey.reset(w, h);
            grey.data.fill(128);
            if let Err(e) = self.encode_h264(&grey, false, 0, false) {
                tracing::warn!("H.264 encoder: {e}");
                self.h264 = H264Source::None;
                self.shared.hub.set_encoders(false, false);
            }
        }
    }

    #[cfg(feature = "h264")]
    fn encode_h264(
        &mut self,
        picture: &I420,
        keyframe: bool,
        pts_us: u64,
        publish: bool,
    ) -> Result<(), String> {
        let size = (picture.width, picture.height);
        if self.encoder.as_ref().is_none_or(|e| e.size() != size) {
            let cam = &self.shared.camera;
            self.encoder = Some(crate::h264::Encoder::new(size.0, size.1, cam.fps as f32, cam.bitrate_kbps)?);
        }
        let Some(encoder) = &mut self.encoder else { return Ok(()) };
        if let Some((frame, params)) = encoder.encode(picture, keyframe, pts_us)? {
            if let Some(p) = params {
                publish_params(&self.shared.hub, p);
            }
            if publish {
                self.shared.hub.push_h264(frame);
            }
        }
        Ok(())
    }

    fn process(
        &mut self,
        frame: Frame<'_>,
        w: usize,
        h: usize,
        mut need: Need,
        pts_us: u64,
    ) -> Result<(), String> {
        let hub = self.shared.hub.clone();
        let rotation = self.shared.camera.rotation;
        if let Frame::Jpeg(data) = frame {
            if need.motion {
                need.motion = false;
                #[cfg(feature = "decode")]
                {
                    let (w, h) = self.decoder.small_luma(data, &mut self.small)?;
                    self.feed_motion(w, h, pts_us);
                }
            }
            if need.jpeg && rotation == 0 {
                need.jpeg = false;
                let (width, height) = video::jpeg_size(data).ok_or("not a JPEG picture")?;
                let data = Bytes::from(video::fix_mjpeg(data));
                hub.push_jpeg(JpegFrame { data, width, height, pts_us });
            }
        }
        if !(need.jpeg || need.h264 || need.motion) {
            return Ok(());
        }

        let mut picture = std::mem::take(&mut self.picture);
        let done = self.load(frame, w, h, &mut picture).and_then(|()| {
            if rotation != 0 {
                picture.rotated(rotation, &mut self.turned);
                std::mem::swap(&mut picture, &mut self.turned);
            }
            self.publish(&picture, need, pts_us)
        });
        self.picture = picture;
        done
    }

    fn load(&mut self, frame: Frame<'_>, w: usize, h: usize, out: &mut I420) -> Result<(), String> {
        match frame {
            Frame::Yuyv { data, stride, full_range } => out.load_yuyv(data, w, h, stride, full_range),
            Frame::Nv12 { data, stride, full_range } => out.load_nv12(data, w, h, stride, full_range),
            Frame::I420(p) => {
                out.clone_from(p);
                Ok(())
            }
            #[cfg(feature = "decode")]
            Frame::Jpeg(data) => self.decoder.decode(data, out),
            _ => Err("this build cannot decode the picture".into()),
        }
    }

    fn publish(&mut self, picture: &I420, need: Need, pts_us: u64) -> Result<(), String> {
        if need.motion {
            let (w, h) = picture.small_luma(&mut self.small);
            self.feed_motion(w, h, pts_us);
        }
        #[cfg(feature = "h264")]
        if need.h264 {
            let keyframe = self.shared.controls.keyframe.swap(false, Relaxed);
            self.encode_h264(picture, keyframe, pts_us, true)?;
        }
        if need.jpeg {
            let quality = self.shared.controls.quality.load(Relaxed);
            let (data, width, height) = video::encode_jpeg(&picture.view(), quality, 0)?;
            self.shared.hub.push_jpeg(JpegFrame { data: data.into(), width, height, pts_us });
        }
        Ok(())
    }

    fn feed_motion(&mut self, w: u32, h: u32, pts_us: u64) {
        if let Some(m) = &mut self.motion {
            m.feed(&self.small, w, h, w as usize, pts_us);
        }
    }
}

#[derive(Clone, Copy)]
struct Need {
    jpeg: bool,
    h264: bool,
    motion: bool,
}

/// Thins out a camera that cannot go as slow as asked.
struct Pace {
    step: Option<Duration>,
    due: Instant,
}

impl Pace {
    fn new(camera: f32, wanted: u32) -> Self {
        let step = (camera > wanted as f32 * 1.2).then(|| Duration::from_secs_f32(1.0 / wanted as f32));
        Self { step, due: Instant::now() }
    }
    fn due(&mut self) -> bool {
        let Some(step) = self.step else { return true };
        let now = Instant::now();
        if now < self.due {
            return false;
        }
        self.due = (self.due + step).max(now);
        true
    }
}

fn publish_params(hub: &Hub, p: H264Params) {
    if hub.h264_params().borrow().as_ref() != Some(&p) {
        hub.set_h264_params(p);
    }
}

fn push_camera_h264(hub: &Hub, data: &[u8], width: u32, height: u32, pts_us: u64) {
    let (mut nals, mut sps, mut pps, mut keyframe) = (Vec::new(), None, None, false);
    for nal in video::split_annexb(data) {
        let Some(first) = nal.first() else { continue };
        match first & 0x1f {
            7 => sps = Some(Bytes::copy_from_slice(nal)),
            8 => pps = Some(Bytes::copy_from_slice(nal)),
            // Access unit delimiters carry nothing.
            9 => {}
            t => {
                keyframe |= t == 5;
                nals.push(Bytes::copy_from_slice(nal));
            }
        }
    }
    if let Some((sps, pps)) = sps.zip(pps) {
        publish_params(hub, H264Params { sps, pps, width, height });
    }
    if !nals.is_empty() {
        hub.push_h264(H264Frame { nals, keyframe, pts_us });
    }
}

/// Reads the H.264 node of a camera that has one beside its JPEG node.
fn camera_h264_thread(shared: &Shared, node: &str) {
    let cfg = CameraConfig { device: node.into(), ..shared.camera.clone() };
    let mut demand = shared.hub.demand();
    let learn_until = Instant::now() + PARAMS_WAIT;
    let session = |demand: &mut watch::Receiver<Demand>| -> io::Result<()> {
        let mut source = source::open(&cfg, Want::H264)?;
        let (width, height) = (source.info().width, source.info().height);
        let (mut last_wanted, mut watching) = (Instant::now(), 0);
        while !shared.stopped() {
            let d = demand.borrow_and_update().h264;
            if d > 0 || (shared.hub.h264_params().borrow().is_none() && Instant::now() < learn_until) {
                last_wanted = Instant::now();
            } else if last_wanted.elapsed() > LINGER {
                break;
            }
            let new_viewer = d > watching;
            watching = d;
            if shared.controls.keyframe.swap(false, Relaxed) || new_viewer {
                source.keyframe();
            }
            if let Frame::H264(data) = source.next()? {
                push_camera_h264(&shared.hub, data, width, height, shared.pts_us());
            }
        }
        Ok(())
    };
    let mut first = true;
    while !shared.stopped() {
        if !std::mem::take(&mut first) && demand.borrow_and_update().h264 == 0 {
            shared.wait_for_demand(&mut demand);
            continue;
        }
        if let Err(e) = session(&mut demand) {
            tracing::warn!("camera H.264 at {node}: {e}; trying again");
            shared.sleep(Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_choice() {
        let separate = CameraH264::Separate("/dev/video2".into());
        let choose_h264 = |m, r, c: &_| (choose_h264(m, r, c, true), choose_h264(m, r, c, false));
        let both = |s| (s, s);
        let soft = (H264Source::Software, H264Source::None);
        assert_eq!(choose_h264(H264Mode::Auto, 0, &separate), both(H264Source::Separate));
        assert_eq!(choose_h264(H264Mode::Auto, 90, &separate), soft);
        assert_eq!(choose_h264(H264Mode::Auto, 0, &CameraH264::None), soft);
        assert_eq!(choose_h264(H264Mode::Camera, 0, &CameraH264::Shared), both(H264Source::Shared));
        assert_eq!(choose_h264(H264Mode::Camera, 0, &CameraH264::None), both(H264Source::None));
        assert_eq!(choose_h264(H264Mode::Off, 0, &separate), both(H264Source::None));
    }

    #[test]
    fn camera_stream_is_split() {
        let hub = Hub::new();
        let mut sub = hub.subscribe_h264();
        let au = [0, 0, 0, 1, 9, 16, 0, 0, 0, 1, 0x67, 66, 0, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 7, 7];
        push_camera_h264(&hub, &au, 640, 480, 5);
        let f = sub.rx.try_recv().unwrap();
        assert!(f.keyframe && f.nals.len() == 1 && f.nals[0][..] == [0x65, 7, 7]);
        assert_eq!(hub.h264_params().borrow().as_ref().unwrap().sps[..], [0x67, 66]);
    }
}
