//! Everything behind the JNI functions, free of JNI so it can be tested on a PC.
use bytes::Bytes;
use ipcam_core::media::{AacFrame, AudioFormat, H264Frame, H264Params, JpegFrame, PcmChunk, YuvImage};
use ipcam_core::motion::MotionDetector;
use ipcam_core::server::{self, App};
use ipcam_core::tls::Tls;
use ipcam_core::{Command, Config, Demand, Device, Hub, State, audio, onvif, record::Recorder, video};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::watch;

const MAX_SIDE: u32 = 8192;
/// Longer than any night exposure.
const PICTURE_GAP: Duration = Duration::from_secs(4);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// What the Kotlin side implements. Both methods must return quickly.
pub trait Front: Send + Sync + 'static {
    fn command(&self, key: &str, value: &str) -> Result<(), String>;
    fn demand(&self, d: Demand);
}

struct FrontDevice(Arc<dyn Front>);

impl Device for FrontDevice {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        let on_off = |b: bool| if b { "on" } else { "off" };
        match cmd {
            Command::Torch(on) => self.0.command("torch", on_off(*on)),
            Command::Focus(on) => self.0.command("focus", on_off(*on)),
            Command::Zoom(z) => self.0.command("zoom", &z.to_string()),
            Command::Setting { key, value } => self.0.command(key, value),
            Command::RequestKeyframe => self.0.command("keyframe", ""),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Maps a foreign clock (camera sensor, microphone) onto the bridge's own clock.
/// Android does not say which clock camera timestamps use, so the offset is taken
/// from the first arrival and taken again after a jump.
#[derive(Default)]
struct ClockMap {
    offset: Option<i64>,
}

impl ClockMap {
    const TOLERANCE_US: i64 = 2_000_000;

    fn map(&mut self, ts_us: i64, now_us: i64) -> u64 {
        let good = |off: &i64| ts_us.saturating_add(*off).abs_diff(now_us) <= Self::TOLERANCE_US as u64;
        let off = self.offset.filter(good).unwrap_or_else(|| now_us.saturating_sub(ts_us));
        self.offset = Some(off);
        ts_us.saturating_add(off).max(0) as u64
    }
}

/// Pictures and H.264 have separate maps: some devices stamp the two camera streams
/// with different clocks.
#[derive(Default)]
struct Clocks {
    yuv: ClockMap,
    h264: ClockMap,
    audio: ClockMap,
    last: [u64; 4],
}

#[derive(Clone, Copy)]
enum Track {
    Yuv,
    H264,
    Pcm,
    Aac,
}

/// Loudest chunk since the last sensor update.
struct SoundMeter {
    peak: f64,
    since: Instant,
}

struct Motion {
    detector: MotionDetector,
    /// When the last picture came; `None` once its absence has been dealt with.
    fed: Option<Instant>,
}

/// Keeps JPEG encoding from using more than about two thirds of its thread, which
/// lowers the picture rate on devices that cannot keep up.
#[derive(Default)]
struct Pace {
    resume: Option<Instant>,
    frames: u32,
    spent: Duration,
}

impl Pace {
    fn ready(&self, now: Instant) -> bool {
        self.resume.is_none_or(|t| now >= t)
    }

    /// Notes one encoding; returns the average cost now and then, for the log.
    fn encoded(&mut self, end: Instant, cost: Duration) -> Option<Duration> {
        self.resume = Some(end + cost / 2);
        self.frames += 1;
        self.spent += cost;
        if self.frames < 100 {
            return None;
        }
        let average = self.spent / self.frames;
        (self.frames, self.spent) = (0, Duration::ZERO);
        Some(average)
    }
}

type Errors = Arc<Mutex<BTreeMap<&'static str, String>>>;

pub struct Bridge {
    app: Arc<App>,
    runtime: Mutex<Option<Runtime>>,
    shutdown: watch::Sender<bool>,
    network: watch::Sender<u32>,
    motion: Arc<Mutex<Motion>>,
    pace: Mutex<Pace>,
    clocks: Mutex<Clocks>,
    params: Mutex<Option<H264Params>>,
    sound: Mutex<SoundMeter>,
    errors: Errors,
    started: Instant,
}

impl Bridge {
    pub fn start(config_json: &str, front: Arc<dyn Front>) -> Result<Self, String> {
        let config: Config =
            serde_json::from_str(config_json).map_err(|e| format!("bad configuration: {e}"))?;
        config.validate()?;
        let tls = Tls::load(&config)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ipcam-net")
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start threads: {e}"))?;
        let addr = (config.bind.clone(), config.port);
        let listener = runtime
            .block_on(TcpListener::bind(addr.clone()))
            .map_err(|e| format!("cannot listen on port {}: {e}", config.port))?;

        let hub = Arc::new(Hub::new());
        let state = Arc::new(State::default());
        let motion = Arc::new(Mutex::new(Motion { detector: MotionDetector::new(state.clone()), fed: None }));
        let recorder = {
            let _guard = runtime.enter();
            Recorder::new(&config, hub.clone(), state.clone())
        };
        let app = Arc::new(App {
            config,
            hub,
            state,
            device: Arc::new(FrontDevice(front.clone())),
            recorder,
            onvif: onvif::Onvif::new(),
            tls,
            logins: Default::default(),
        });
        let (shutdown, stopped) = watch::channel(false);
        let (network, network_rx) = watch::channel(0);
        let errors = Errors::default();

        runtime.spawn(watch_demand(app.hub.demand(), front));
        runtime.spawn(watch_pictures(motion.clone(), app.state.clone()));
        runtime.spawn(run_server(app.clone(), listener, addr, stopped.clone(), errors.clone()));
        if app.config.onvif_enabled() {
            runtime.spawn(run_discovery(app.clone(), stopped, network_rx, errors.clone()));
        }
        Ok(Self {
            app,
            runtime: Mutex::new(Some(runtime)),
            shutdown,
            network,
            motion,
            pace: Mutex::default(),
            clocks: Mutex::default(),
            params: Mutex::default(),
            sound: Mutex::new(SoundMeter { peak: 0.0, since: Instant::now() }),
            errors,
            started: Instant::now(),
        })
    }

    /// Finishes a running recording and ends all threads. Must not be called from
    /// one of the bridge's own threads.
    pub fn stop(&self) {
        let Some(runtime) = lock(&self.runtime).take() else { return };
        {
            let _guard = runtime.enter();
            if let Err(e) = self.app.recorder.stop() {
                tracing::warn!("recording not finished cleanly: {e}");
            }
        }
        self.shutdown.send_replace(true);
        runtime.shutdown_timeout(Duration::from_secs(3));
    }

    /// The device's address changed: multicast membership has to be renewed.
    pub fn network_changed(&self) {
        self.network.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn pts(&self, track: Track, ts_us: i64) -> u64 {
        let now = i64::try_from(self.started.elapsed().as_micros()).unwrap_or(i64::MAX);
        let mut c = lock(&self.clocks);
        let mapped = match track {
            Track::Yuv => c.yuv.map(ts_us, now),
            Track::H264 => c.h264.map(ts_us, now),
            Track::Pcm | Track::Aac => c.audio.map(ts_us, now),
        };
        let last = &mut c.last[track as usize];
        *last = mapped.max(last.saturating_add(1));
        *last
    }

    /// Feeds motion detection and, if somebody watches, encodes a JPEG.
    pub fn push_yuv(&self, img: &YuvImage<'_>, ts_us: i64, rotation: u32) -> Result<(), String> {
        check_yuv(img)?;
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(format!("bad rotation {rotation}"));
        }
        let pts_us = self.pts(Track::Yuv, ts_us);
        {
            let mut m = lock(&self.motion);
            m.detector.feed(img.y, img.width, img.height, img.y_stride, pts_us);
            m.fed = Some(Instant::now());
        }
        let begin = Instant::now();
        if self.app.hub.demand().borrow().jpeg == 0 || !lock(&self.pace).ready(begin) {
            return Ok(());
        }
        let quality = self.app.state.get("quality").and_then(|q| q.parse::<u8>().ok()).unwrap_or(75);
        let (data, width, height) = video::encode_jpeg(img, quality.clamp(1, 100), rotation)?;
        let end = Instant::now();
        if let Some(average) = lock(&self.pace).encoded(end, end - begin) {
            tracing::debug!("JPEG {width}x{height}: {:.1} ms/frame", average.as_secs_f64() * 1000.0);
        }
        self.app.hub.push_jpeg(JpegFrame { data: data.into(), width, height, pts_us });
        Ok(())
    }

    /// Takes one MediaCodec output buffer: codec configuration, or an access unit
    /// with or without parameter sets in front.
    pub fn push_h264(&self, data: &[u8], ts_us: i64, key: bool, width: u32, height: u32) {
        let data = Bytes::copy_from_slice(data);
        let mut nals = Vec::new();
        let (mut sps, mut pps) = (None, None);
        let mut keyframe = key;
        for nal in video::split_annexb(&data) {
            let Some(first) = nal.first() else { continue };
            let nal_bytes = data.slice_ref(nal);
            match first & 0x1f {
                7 => sps = Some(nal_bytes),
                8 => pps = Some(nal_bytes),
                9 => {}
                kind => {
                    keyframe |= kind == 5;
                    nals.push(nal_bytes);
                }
            }
        }
        if let (Some(sps), Some(pps)) = (sps, pps) {
            let new = Some(H264Params { sps, pps, width, height });
            let mut current = lock(&self.params);
            if *current != new {
                if let Some(p) = &new {
                    self.app.hub.set_h264_params(p.clone());
                }
                *current = new;
            }
        }
        if !nals.is_empty() {
            let pts_us = self.pts(Track::H264, ts_us);
            self.app.hub.push_h264(H264Frame { nals, keyframe, pts_us });
        }
    }

    /// A rate of 0 means there is no microphone.
    pub fn set_audio_format(&self, sample_rate: u32, channels: u16) {
        let f = (sample_rate > 0 && channels > 0).then_some(AudioFormat { sample_rate, channels });
        self.app.hub.set_audio_format(f);
    }

    /// What the device can encode; clients are offered nothing else.
    pub fn set_encoders(&self, h264: bool, aac: bool) {
        self.app.hub.set_encoders(h264, aac);
    }

    pub fn push_pcm(&self, data: &[u8], ts_us: i64) {
        let level = audio::level(data);
        {
            let mut m = lock(&self.sound);
            m.peak = m.peak.max(level);
            if m.since.elapsed() >= Duration::from_secs(1) {
                self.app.state.set_sensor("sound", "%", m.peak.round());
                *m = SoundMeter { peak: 0.0, since: Instant::now() };
            }
        }
        if self.app.hub.demand().borrow().pcm > 0 {
            let pts_us = self.pts(Track::Pcm, ts_us);
            self.app.hub.push_pcm(PcmChunk { data: Bytes::copy_from_slice(data), pts_us });
        }
    }

    pub fn push_aac(&self, data: &[u8], ts_us: i64) {
        if !data.is_empty() {
            let pts_us = self.pts(Track::Aac, ts_us);
            self.app.hub.push_aac(AacFrame { data: Bytes::copy_from_slice(data), pts_us });
        }
    }

    pub fn set_sensor(&self, name: &str, unit: &str, value: f64) {
        if value.is_finite() {
            self.app.state.set_sensor(name, unit, value);
        }
    }

    /// `avail` is comma separated; empty means a whole number.
    pub fn declare(&self, key: &str, value: &str, avail: &str) {
        let avail: Vec<&str> = avail.split(',').filter(|a| !a.is_empty()).collect();
        self.app.state.declare(key, value, &avail);
    }

    /// Changes a declared setting without asking the front end.
    pub fn set(&self, key: &str, value: &str) -> bool {
        self.app.state.set(key, value).is_ok()
    }

    pub fn status_json(&self) -> String {
        let d = *self.app.hub.demand().borrow();
        serde_json::json!({
            "running": lock(&self.runtime).is_some(),
            "video": d.video(),
            "audio": d.audio(),
            "recording": self.app.recorder.is_recording(),
            "errors": *lock(&self.errors),
            "fingerprint": self.app.tls.as_ref().map(|t| t.fingerprint()),
        })
        .to_string()
    }
}

/// Checks every length the encoders rely on.
fn check_yuv(i: &YuvImage<'_>) -> Result<(), String> {
    if i.width < 2 || i.height < 2 || i.width > MAX_SIDE || i.height > MAX_SIDE {
        return Err(format!("bad picture size {}x{}", i.width, i.height));
    }
    let (w, h) = (i.width as usize, i.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // The last row may be cut off right after its last sample.
    let need = |stride: usize, rows: usize, row: usize| {
        stride.checked_mul(rows - 1).and_then(|n| n.checked_add(row)).unwrap_or(usize::MAX)
    };
    if !matches!(i.uv_pixel_stride, 1 | 2) {
        return Err(format!("unsupported chroma layout {}", i.uv_pixel_stride));
    }
    let chroma_row = (cw - 1) * i.uv_pixel_stride + 1;
    if i.y_stride < w || i.uv_stride < chroma_row {
        return Err("stride smaller than a row".into());
    }
    let chroma = need(i.uv_stride, ch, chroma_row);
    if i.y.len() < need(i.y_stride, h, w) || i.u.len() < chroma || i.v.len() < chroma {
        return Err("picture buffer too short".into());
    }
    Ok(())
}

/// A lost camera must not leave the motion sensors stuck: a fresh detector sets them
/// to zero and keeps the settings.
async fn watch_pictures(motion: Arc<Mutex<Motion>>, state: Arc<State>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut m = lock(&motion);
        if m.fed.is_some_and(|t| t.elapsed() > PICTURE_GAP) {
            m.fed = None;
            m.detector = MotionDetector::new(state.clone());
        }
    }
}

async fn watch_demand(mut rx: watch::Receiver<Demand>, front: Arc<dyn Front>) {
    let mut h264 = 0;
    loop {
        let d = *rx.borrow_and_update();
        front.demand(d);
        // A new viewer or recording can begin only at a keyframe.
        if d.h264 > h264
            && let Err(e) = front.command("keyframe", "")
        {
            tracing::debug!("no keyframe: {e}");
        }
        h264 = d.h264;
        // Clients polling snapshots come and go; do not wake the app for each.
        tokio::time::sleep(Duration::from_millis(50)).await;
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Runs `work` in its own task, so that a panic ends only that task.
async fn guarded<F>(work: F) -> Result<(), String>
where
    F: Future<Output = std::io::Result<()>> + Send + 'static,
{
    match tokio::spawn(work).await {
        Ok(Ok(())) => Err("ended unexpectedly".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) if e.is_panic() => Err("internal error".into()),
        Err(_) => Err("cancelled".into()),
    }
}

/// Waits for the pause to end; true when the bridge is shutting down.
async fn pause(stopped: &mut watch::Receiver<bool>, time: Duration) -> bool {
    tokio::time::timeout(time, stopped.wait_for(|s| *s)).await.is_ok()
}

/// Keeps the server up for as long as the bridge lives.
async fn run_server(
    app: Arc<App>,
    first: TcpListener,
    addr: (String, u16),
    mut stopped: watch::Receiver<bool>,
    errors: Errors,
) {
    let mut listener = Some(first);
    let mut delay = Duration::from_secs(1);
    loop {
        let began = Instant::now();
        let bound = match listener.take() {
            Some(l) => Ok(l),
            None => TcpListener::bind(addr.clone()).await.map_err(|e| e.to_string()),
        };
        let result = match bound {
            Ok(l) => {
                lock(&errors).remove("server");
                guarded(server::serve(app.clone(), l, stopped.clone())).await
            }
            Err(e) => Err(e),
        };
        if *stopped.borrow() {
            return;
        }
        if let Err(e) = result {
            tracing::error!("server stopped: {e}; restarting");
            lock(&errors).insert("server", e);
        }
        delay = next_delay(delay, began.elapsed());
        if pause(&mut stopped, delay).await {
            return;
        }
    }
}

/// Doubles up to a limit, and starts over after a long good run.
fn next_delay(last: Duration, ran_for: Duration) -> Duration {
    if ran_for > Duration::from_secs(60) { Duration::from_secs(1) } else { (last * 2).min(MAX_RETRY) }
}

/// Runs WS-Discovery, afresh after each network change.
async fn run_discovery(
    app: Arc<App>,
    mut stopped: watch::Receiver<bool>,
    mut network: watch::Receiver<u32>,
    errors: Errors,
) {
    let mut delay = Duration::from_secs(1);
    loop {
        network.borrow_and_update();
        let began = Instant::now();
        let (stop_one, one) = watch::channel(false);
        let mut run = std::pin::pin!(guarded(onvif::discovery(app.clone(), one)));
        lock(&errors).remove("discovery");
        let failure = tokio::select! {
            r = &mut run => r.err(),
            _ = network.changed() => None,
            _ = stopped.wait_for(|s| *s) => {
                stop_one.send_replace(true);
                return;
            }
        };
        match failure {
            Some(e) => {
                tracing::warn!("discovery stopped: {e}; restarting");
                lock(&errors).insert("discovery", e);
                delay = next_delay(delay, began.elapsed());
                let retry = tokio::select! {
                    stop = pause(&mut stopped, delay) => !stop,
                    _ = network.changed() => true,
                };
                if !retry {
                    return;
                }
            }
            None => {
                stop_one.send_replace(true);
                // The old socket has to be gone before the port is bound again.
                let _ = tokio::time::timeout(Duration::from_secs(2), run).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);
    impl Front for Fake {
        fn command(&self, key: &str, value: &str) -> Result<(), String> {
            lock(&self.0).push(format!("{key}={value}"));
            if key == "torch" { Err("no light".into()) } else { Ok(()) }
        }
        fn demand(&self, d: Demand) {
            lock(&self.0).push(format!("demand {} {} {} {}", d.jpeg, d.h264, d.pcm, d.aac));
        }
    }

    fn start() -> (Bridge, Arc<Fake>) {
        let front = Arc::new(Fake::default());
        let json = r#"{"bind":"127.0.0.1","port":0,"onvif":false}"#;
        (Bridge::start(json, front.clone()).expect("start"), front)
    }

    #[test]
    fn clock_follows_source_and_survives_jumps() {
        let mut c = ClockMap::default();
        assert_eq!(c.map(9_000_000_000, 100), 100);
        assert_eq!(c.map(9_000_040_000, 60_000), 40_100);
        assert_eq!(c.map(5, 5_000_000), 5_000_000);
        c.map(i64::MIN, 0);
        c.map(i64::MAX, i64::MAX);
    }

    #[test]
    fn yuv_lengths_are_checked() {
        let (y, uv) = (vec![0u8; 10 * 3 + 8], vec![0u8; 10 + 7]);
        let img = YuvImage {
            width: 8,
            height: 4,
            y: &y,
            u: &uv,
            v: &uv,
            y_stride: 10,
            uv_stride: 10,
            uv_pixel_stride: 2,
        };
        assert!(check_yuv(&img).is_ok());
        assert!(check_yuv(&YuvImage { y: &y[1..], ..img }).is_err());
        assert!(check_yuv(&YuvImage { v: &uv[1..], ..img }).is_err());
        assert!(check_yuv(&YuvImage { y_stride: 7, ..img }).is_err());
        assert!(check_yuv(&YuvImage { y_stride: usize::MAX, ..img }).is_err());
        assert!(check_yuv(&YuvImage { uv_pixel_stride: 4, ..img }).is_err());
        assert!(check_yuv(&YuvImage { width: 0, ..img }).is_err());
        assert!(check_yuv(&YuvImage { height: 90_000, ..img }).is_err());
    }

    #[test]
    fn commands_reach_the_front_end() {
        let front = Arc::new(Fake::default());
        let d = FrontDevice(front.clone());
        assert_eq!(d.command(&Command::Torch(true)), Err("no light".into()));
        assert!(d.command(&Command::Zoom(150)).is_ok());
        assert!(d.command(&Command::RequestKeyframe).is_ok());
        assert_eq!(*lock(&front.0), ["torch=on", "zoom=150", "keyframe="]);
    }

    #[test]
    fn slow_encoding_lowers_the_rate() {
        let (mut p, t, cost) = (Pace::default(), Instant::now(), Duration::from_millis(100));
        assert!(p.ready(t));
        assert_eq!(p.encoded(t, cost), None);
        assert!(!p.ready(t + Duration::from_millis(49)) && p.ready(t + Duration::from_millis(50)));
        assert_eq!((0..99).find_map(|_| p.encoded(t, cost)), Some(cost));
    }

    #[test]
    fn each_h264_viewer_gets_a_keyframe() {
        let (b, front) = start();
        let count = || lock(&front.0).iter().filter(|c| *c == "keyframe=").count();
        let wait = || std::thread::sleep(Duration::from_millis(200));
        let _one = b.app.hub.subscribe_h264();
        wait();
        assert_eq!(count(), 1);
        let two = b.app.hub.subscribe_h264();
        wait();
        assert_eq!(count(), 2);
        drop(two);
        wait();
        assert_eq!(count(), 2);
        b.stop();
    }

    #[test]
    fn motion_ends_with_the_pictures() {
        let (b, _) = start();
        let mut t = 0;
        let mut show = |shift: usize| {
            let y: Vec<u8> = (0..320 * 240)
                .map(|i| if ((i % 320 + shift) / 80).is_multiple_of(2) { 40 } else { 200 })
                .collect();
            let uv = vec![128; 160 * 120];
            let img = YuvImage {
                width: 320,
                height: 240,
                y: &y,
                u: &uv,
                v: &uv,
                y_stride: 320,
                uv_stride: 160,
                uv_pixel_stride: 1,
            };
            t += 250_000;
            b.push_yuv(&img, t, 0).expect("yuv");
        };
        // All within the clock tolerance, as no real time passes.
        (0..6).for_each(|_| show(0));
        show(30);
        let active = || b.app.state.sensors()["motion_active"].value;
        assert_eq!(active(), 1.0);
        std::thread::sleep(PICTURE_GAP + Duration::from_millis(1500));
        assert_eq!(active(), 0.0);
        assert_eq!(b.app.state.sensors()["motion"].value, 0.0);
        b.stop();
    }

    #[test]
    fn retry_delay_is_bounded() {
        let mut d = Duration::from_secs(1);
        for _ in 0..20 {
            d = next_delay(d, Duration::ZERO);
        }
        assert_eq!(d, MAX_RETRY);
        assert_eq!(next_delay(d, Duration::from_secs(61)), Duration::from_secs(1));
    }

    #[test]
    fn bad_config_is_an_error() {
        let front = Arc::new(Fake::default());
        assert!(Bridge::start("{", front.clone()).is_err());
        assert!(Bridge::start(r#"{"username":"a"}"#, front).is_err());
    }

    #[test]
    fn media_flows_only_on_demand() {
        let (b, front) = start();
        let gray = vec![128u8; 64 * 64];
        let img = YuvImage {
            width: 64,
            height: 32,
            y: &gray,
            u: &gray,
            v: &gray,
            y_stride: 64,
            uv_stride: 64,
            uv_pixel_stride: 2,
        };
        b.push_yuv(&img, 1, 90).expect("yuv");
        assert!(b.app.hub.latest_jpeg().is_none());
        let sub = b.app.hub.subscribe_jpeg();
        b.push_yuv(&img, 40_000, 90).expect("yuv");
        let j = b.app.hub.latest_jpeg().expect("jpeg");
        assert_eq!((j.width, j.height), (32, 64));
        std::thread::sleep(Duration::from_millis(200));
        assert!(lock(&front.0).contains(&"demand 1 0 0 0".to_string()));
        drop(sub);
        b.stop();
        b.stop();
    }

    #[test]
    fn h264_config_and_frames_are_split() {
        let (b, _) = start();
        let mut sub = b.app.hub.subscribe_h264();
        b.push_h264(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3], 0, false, 640, 480);
        let p = b.app.hub.h264_params().borrow().clone().expect("params");
        assert_eq!((p.sps.as_ref(), p.pps.as_ref(), p.width), (&[0x67, 1, 2][..], &[0x68, 3][..], 640));
        assert!(sub.rx.try_recv().is_err());
        b.push_h264(&[0, 0, 0, 1, 0x65, 9, 9], 40_000, false, 640, 480);
        let f = sub.rx.try_recv().expect("frame");
        assert!(f.keyframe && f.nals.len() == 1);
        b.push_h264(&[], 80_000, false, 640, 480);
        b.stop();
    }
}
