//! Recording to disk.
//!
//! H.264, with AAC when the source has it, goes into fragmented MP4. A source
//! that delivers no H.264 is recorded as Motion JPEG with PCM sound in AVI.
//!
//! A session is an async task that collects frames from the hub and a blocking
//! writer that owns the file. The bounded channel between them means that a slow
//! disk costs frames, never memory or server responsiveness.
mod avi;
mod files;
mod mp4;
#[cfg(test)]
mod tests;

use crate::media::{AacFrame, AudioFormat, H264Frame, H264Params, JpegFrame, PcmChunk};
use crate::{Config, Hub, State, Subscription};
use files::{Container, Part};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

const SWITCH: &str = "video_recording";
/// Time a source gets to deliver H.264 before Motion JPEG is tried.
const H264_WAIT: Duration = Duration::from_secs(5);
/// Time without a first picture after which a recording gives up.
/// Once pictures stop for this long, the file is finished; a new one starts when
/// they return. Sound this far ahead of the last picture is not kept.
const STALL: Duration = Duration::from_secs(5);
const STALL_US: u64 = 5 * 1_000_000;
const VIDEO_WAIT: Duration = Duration::from_secs(30);
/// A new file starts at the next keyframe after this time or size.
const SPLIT_US: u64 = 600 * 1_000_000;
const SPLIT_BYTES: u64 = 1 << 30;
/// So does one after a jump in the source's clock or a long pause in its sound.
const GAP_US: u64 = 10 * 1_000_000;
/// How often old recordings are looked for while writing.
const PRUNE_BYTES: u64 = 16 << 20;
/// Time a previous recorder in this process gets to let go of the directory.
const LOCK_WAIT: Duration = Duration::from_secs(3);
const MOTION_POLL: Duration = Duration::from_millis(250);
/// A `motion_active` sensor not updated for this long no longer counts.
const MOTION_STALE_MS: u64 = 10_000;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Recording {
    pub name: String,
    pub bytes: u64,
    pub modified_unix: u64,
}

struct Session {
    id: u32,
    /// Dropping it ends the session.
    _stop: oneshot::Sender<()>,
    by_motion: bool,
}

#[derive(Default)]
struct Control {
    next_id: u32,
    active: Option<Session>,
}

struct Shared {
    hub: Arc<Hub>,
    state: Arc<State>,
    dir: PathBuf,
    max_bytes: u64,
    runtime: Handle,
    control: Mutex<Control>,
    /// Held for as long as this recorder lives, once it is ours.
    lock: Mutex<Option<files::DirLock>>,
    /// The source failed to deliver H.264 before.
    no_h264: AtomicBool,
}

pub struct Recorder {
    /// `None` when recording is disabled.
    shared: Option<Arc<Shared>>,
}

impl Recorder {
    /// Must be called inside a tokio runtime. Declares `video_recording` when
    /// enabled, and recovers files that a crash left unfinished. A
    /// `recordings_max_mb` of 0 means no limit.
    pub fn new(config: &Config, hub: Arc<Hub>, state: Arc<State>) -> Arc<Self> {
        let Some(dir) = config.recordings_dir.clone() else { return Arc::new(Self { shared: None }) };
        state.declare_switch(SWITCH, false);
        let shared = Arc::new(Shared {
            hub,
            state,
            dir,
            max_bytes: match config.recordings_max_mb {
                0 => u64::MAX,
                mb => u64::from(mb) << 20,
            },
            runtime: Handle::current(),
            control: Mutex::default(),
            lock: Mutex::default(),
            no_h264: AtomicBool::new(false),
        });
        let own = shared.clone();
        shared.runtime.spawn_blocking(move || {
            if let Err(e) = own.claim(Duration::ZERO) {
                tracing::warn!("cannot use the recordings directory yet: {e}");
            }
        });
        let recorder = Arc::new(Self { shared: Some(shared.clone()) });
        if config.record_on_motion {
            let alive = Arc::downgrade(&recorder);
            Handle::current().spawn(async move {
                let mut was_active = false;
                while alive.strong_count() > 0 {
                    let active = shared.motion_active();
                    if active != was_active {
                        shared.motion_changed(active);
                    }
                    was_active = active;
                    tokio::time::sleep(MOTION_POLL).await;
                }
            });
        }
        recorder
    }

    /// Starting twice is not an error. Returns at once; a disk problem found
    /// later is logged and turns the `video_recording` switch off again.
    pub fn start(&self, tag: Option<&str>) -> Result<(), String> {
        let shared = self.shared.as_ref().ok_or("recording is disabled: no recordings directory is set")?;
        shared.start(tag.and_then(files::clean_tag), false);
        Ok(())
    }

    /// Finishes the file. Stopping when idle is not an error. The file appears in
    /// [`Recorder::list`] a moment later.
    pub fn stop(&self) -> Result<(), String> {
        if let Some(shared) = &self.shared {
            let mut control = shared.control();
            control.active = None;
            shared.show(false);
        }
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| s.control().active.is_some())
    }

    /// Finished recordings, newest first. Reads the directory.
    pub fn list(&self) -> Vec<Recording> {
        self.shared.as_ref().map(|s| files::list(&s.dir)).unwrap_or_default()
    }

    /// Path of a finished recording; `None` for unknown or unsafe names.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        files::find(&self.shared.as_ref()?.dir, name)
    }

    pub fn delete(&self, name: &str) -> Result<(), String> {
        let path = self.path(name).ok_or("no such recording")?;
        std::fs::remove_file(path).map_err(|e| format!("cannot delete the recording: {e}"))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn show(&self, on: bool) {
        let _ = self.state.set(SWITCH, if on { "on" } else { "off" });
    }

    fn start(self: &Arc<Self>, tag: Option<String>, by_motion: bool) {
        let mut control = self.control();
        if let Some(session) = &mut control.active {
            // A manual start takes over, so the end of motion no longer stops it.
            session.by_motion &= by_motion;
            return;
        }
        control.next_id = control.next_id.wrapping_add(1);
        let id = control.next_id;
        let (stop, stopped) = oneshot::channel();
        control.active = Some(Session { id, _stop: stop, by_motion });
        self.show(true);
        self.runtime.spawn(self.clone().session(id, tag, stopped));
    }

    async fn session(self: Arc<Self>, id: u32, tag: Option<String>, stopped: oneshot::Receiver<()>) {
        let (tx, rx) = mpsc::channel(32);
        let writer = Writer::new(self.dir.clone(), self.max_bytes, tag);
        let own = self.clone();
        let writer = tokio::task::spawn_blocking(move || {
            own.claim(LOCK_WAIT)?;
            writer.run(rx)
        });
        let captured = tokio::select! {
            r = self.capture(&tx) => r,
            _ = stopped => Ok(()),
            // The writer gave up and says why below.
            () = tx.closed() => Ok(()),
        };
        drop(tx);
        if let Err(e) = captured {
            tracing::error!("recording stopped: {e}");
        }
        match writer.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!("recording stopped, cannot write to {}: {e}", self.dir.display()),
            Err(e) => tracing::error!("recording stopped: {e}"),
        }
        let mut control = self.control();
        if control.active.as_ref().is_some_and(|s| s.id == id) {
            control.active = None;
            self.show(false);
        }
    }

    /// Makes the directory ours, then recovers what a crash left unfinished.
    /// Files being written by somebody else must not be mistaken for that.
    /// Blocks.
    fn claim(self: &Arc<Self>, wait: Duration) -> io::Result<()> {
        let mut lock = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if lock.is_some() {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + wait;
        *lock = loop {
            match files::DirLock::take(&self.dir) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                r => break Some(r?),
            }
        };
        // Listed now, before a new recording can add an unfinished file.
        let leftovers = files::leftovers(&self.dir);
        if !leftovers.is_empty() {
            let own = self.clone();
            self.runtime.spawn_blocking(move || {
                leftovers.into_iter().for_each(files::recover);
                drop(own); // the lock lasts at least until here
            });
        }
        Ok(())
    }

    /// Runs until dropped, the writer is gone or no picture arrives at all.
    /// Subscriptions live exactly as long, so that encoders idle otherwise.
    async fn capture(&self, tx: &mpsc::Sender<Msg>) -> Result<(), String> {
        let format = *self.hub.audio_format().borrow();
        let known = self.hub.h264_params().borrow().is_some();
        if self.hub.has_h264() && (known || !self.no_h264.load(Ordering::Relaxed)) {
            let mut video = self.hub.subscribe_h264();
            let mut sound = format.map(|_| self.hub.subscribe_aac());
            match tokio::time::timeout(H264_WAIT, video.recv()).await {
                Ok(Err(RecvError::Closed)) => return Ok(()),
                Ok(Ok(first)) => {
                    self.no_h264.store(false, Ordering::Relaxed);
                    self.h264_loop(first, &mut video, &mut sound, format, tx).await;
                    return Ok(());
                }
                // Too many frames at once is a sign of life as well.
                Ok(Err(RecvError::Lagged(_))) => {
                    if let Ok(first) = video.recv().await {
                        self.h264_loop(first, &mut video, &mut sound, format, tx).await;
                    }
                    return Ok(());
                }
                Err(_) => {
                    tracing::info!("the source delivers no H.264, recording Motion JPEG");
                    self.no_h264.store(true, Ordering::Relaxed);
                }
            }
        }
        let mut video = self.hub.subscribe_jpeg();
        let mut sound = format.map(|_| self.hub.subscribe_pcm());
        let deadline = Instant::now() + VIDEO_WAIT;
        let mut started = false;
        let (mut last, mut stalled) = (Instant::now(), true);
        loop {
            // Pictures first: after a slow write they may be waiting already.
            let msg = tokio::select! {
                biased;
                v = video.recv() => match v {
                    Ok(f) => {
                        started = true;
                        (last, stalled) = (Instant::now(), false);
                        Msg::Jpeg(f, format)
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return Ok(()),
                },
                () = tokio::time::sleep_until(last + STALL), if !stalled => {
                    stalled = true;
                    Msg::Stalled
                }
                c = next(&mut sound) => Msg::Pcm(c),
                () = tokio::time::sleep_until(deadline), if !started => {
                    return Err("the camera delivers no pictures".into());
                }
            };
            if tx.send(msg).await.is_err() {
                return Ok(());
            }
        }
    }

    async fn h264_loop(
        &self,
        first: Arc<H264Frame>,
        video: &mut Subscription<Arc<H264Frame>>,
        sound: &mut Option<Subscription<Arc<AacFrame>>>,
        format: Option<AudioFormat>,
        tx: &mpsc::Sender<Msg>,
    ) {
        let params = self.hub.h264_params();
        let mut frame = Some(first);
        let (mut last, mut stalled) = (Instant::now(), false);
        loop {
            let msg = match frame.take() {
                Some(f) => {
                    let p = if f.keyframe { params.borrow().clone() } else { None };
                    Msg::H264(f, p, format)
                }
                None => tokio::select! {
                    biased;
                    v = video.recv() => {
                        (last, stalled) = (Instant::now(), false);
                        match v {
                            Ok(f) => { frame = Some(f); continue }
                            Err(RecvError::Lagged(_)) => Msg::Gap,
                            Err(RecvError::Closed) => return,
                        }
                    }
                    () = tokio::time::sleep_until(last + STALL), if !stalled => {
                        stalled = true;
                        Msg::Stalled
                    }
                    a = next(sound) => Msg::Aac(a),
                },
            };
            if tx.send(msg).await.is_err() {
                return;
            }
        }
    }

    fn motion_active(&self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.state
            .sensors()
            .get("motion_active")
            .is_some_and(|s| s.value >= 1.0 && now.saturating_sub(s.unix_ms) < MOTION_STALE_MS)
    }

    /// Only changes count: stopping by hand lasts until the next motion.
    fn motion_changed(self: &Arc<Self>, active: bool) {
        if active {
            self.start(Some("motion".into()), true);
        } else {
            let mut control = self.control();
            if control.active.as_ref().is_some_and(|s| s.by_motion) {
                control.active = None;
                self.show(false);
            }
        }
    }
}

/// Next audio unit; waits forever without sound, so that video goes on alone.
async fn next<T: Clone>(sub: &mut Option<Subscription<T>>) -> T {
    while let Some(s) = sub {
        match s.recv().await {
            Ok(t) => return t,
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => *sub = None,
        }
    }
    std::future::pending().await
}

enum Msg {
    /// Keyframes carry the current parameter sets.
    H264(Arc<H264Frame>, Option<H264Params>, Option<AudioFormat>),
    Aac(Arc<AacFrame>),
    Jpeg(Arc<JpegFrame>, Option<AudioFormat>),
    Pcm(Arc<PcmChunk>),
    /// Frames were lost: go on at the next keyframe.
    Gap,
    /// No pictures for a while: finish the file and wait for more.
    Stalled,
}

enum Mux {
    Mp4(mp4::Mp4),
    Avi(avi::Avi),
}

impl Mux {
    fn written(&self) -> u64 {
        match self {
            Self::Mp4(m) => m.written,
            Self::Avi(m) => m.written,
        }
    }
}

struct Segment {
    part: Part,
    mux: Mux,
    start_us: u64,
    last_us: u64,
}

struct Writer {
    dir: PathBuf,
    max_bytes: u64,
    tag: Option<String>,
    segment: Option<Segment>,
    need_keyframe: bool,
    pruned_at: u64,
}

impl Writer {
    fn new(dir: PathBuf, max_bytes: u64, tag: Option<String>) -> Self {
        Self { dir, max_bytes, tag, segment: None, need_keyframe: true, pruned_at: 0 }
    }

    fn run(mut self, mut rx: mpsc::Receiver<Msg>) -> io::Result<()> {
        let mut result = Ok(());
        while let Some(msg) = rx.blocking_recv() {
            result = self.handle(msg);
            if result.is_err() {
                break;
            }
        }
        // Also after an error: what is on disk is still worth keeping.
        let closed = self.close();
        result.and(closed)
    }

    fn handle(&mut self, msg: Msg) -> io::Result<()> {
        match msg {
            Msg::Gap => self.need_keyframe = true,
            Msg::Stalled => {
                if self.segment.is_some() {
                    tracing::warn!(
                        "the camera stopped delivering pictures, recording goes on when it returns"
                    );
                }
                self.need_keyframe = true;
                self.close()?;
            }
            // Pictures have stopped, or the sound's clock is wrong.
            Msg::Aac(f) if self.too_far_ahead(f.pts_us) => {}
            Msg::Pcm(c) if self.too_far_ahead(c.pts_us) => {}
            Msg::H264(f, params, format) => {
                self.need_keyframe |= self.jumped(f.pts_us);
                if f.keyframe {
                    let Some(params) = params else { return Ok(()) };
                    let same = matches!(&self.segment, Some(Segment { mux: Mux::Mp4(m), .. })
                        if *m.params() == params);
                    if !same || self.is_full(f.pts_us) {
                        self.close()?;
                        let mux = Mux::Mp4(mp4::Mp4::new(params, format, f.pts_us)?);
                        self.open(Container::Mp4, mux, f.pts_us)?;
                    }
                    self.need_keyframe = false;
                }
                if !self.need_keyframe
                    && let Some(Segment { mux: Mux::Mp4(m), part, last_us, .. }) = &mut self.segment
                {
                    m.video(&f, part)?;
                    *last_us = f.pts_us;
                }
            }
            Msg::Aac(f) => {
                if let Some(Segment { mux: Mux::Mp4(m), .. }) = &mut self.segment {
                    m.audio(&f);
                }
            }
            Msg::Jpeg(f, format) => {
                let same = matches!(&self.segment, Some(Segment { mux: Mux::Avi(m), .. })
                    if m.size() == (f.width, f.height));
                if !same || self.is_full(f.pts_us) {
                    self.close()?;
                    self.open(Container::Avi, Mux::Avi(avi::Avi::new(&f, format)), f.pts_us)?;
                }
                if let Some(Segment { mux: Mux::Avi(m), part, last_us, .. }) = &mut self.segment {
                    m.video(&f, part)?;
                    *last_us = f.pts_us;
                }
            }
            Msg::Pcm(c) => {
                if let Some(Segment { mux: Mux::Avi(m), part, .. }) = &mut self.segment {
                    if m.sound_pause(&c) <= GAP_US {
                        m.audio(&c, part)?;
                    } else {
                        // AVI would need silence for all of it: a new file is cheaper.
                        self.close()?;
                    }
                }
                if self.segment.as_ref().is_some_and(|s| self.is_full(s.last_us)) {
                    self.close()?;
                }
            }
        }
        let written = self.segment.as_ref().map_or(0, |s| s.mux.written());
        if written >= self.pruned_at + PRUNE_BYTES.min(self.max_bytes / 8) {
            self.pruned_at = written;
            files::prune(&self.dir, self.max_bytes, written, None);
        }
        Ok(())
    }

    fn too_far_ahead(&self, sound_us: u64) -> bool {
        self.segment.as_ref().is_some_and(|s| sound_us > s.last_us.saturating_add(STALL_US))
    }

    fn jumped(&self, pts_us: u64) -> bool {
        self.segment.as_ref().is_some_and(|s| {
            pts_us.saturating_add(1_000_000) < s.last_us || pts_us > s.last_us.saturating_add(GAP_US)
        })
    }

    fn is_full(&self, pts_us: u64) -> bool {
        self.jumped(pts_us)
            || self.segment.as_ref().is_some_and(|s| {
                pts_us.saturating_sub(s.start_us) >= SPLIT_US
                    || s.mux.written() >= SPLIT_BYTES.min(self.max_bytes / 4)
            })
    }

    fn open(&mut self, container: Container, mux: Mux, start_us: u64) -> io::Result<()> {
        let part = files::create(&self.dir, self.tag.as_deref(), container)?;
        self.segment = Some(Segment { part, mux, start_us, last_us: start_us });
        self.pruned_at = 0;
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        let Some(Segment { mut part, mut mux, .. }) = self.segment.take() else { return Ok(()) };
        let flushed = match &mut mux {
            Mux::Mp4(m) => m.close(&mut part),
            Mux::Avi(m) => m.close(&mut part),
        };
        let saved = part.finish()?;
        if let Some(name) = &saved {
            tracing::info!("saved recording {name}");
        }
        files::prune(&self.dir, self.max_bytes, 0, saved.as_deref());
        flushed
    }
}
