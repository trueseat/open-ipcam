//! Fan-out of media to any number of clients, with demand tracking so that a
//! source only encodes what somebody is watching.
use crate::media::*;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Jpeg,
    H264,
    Pcm,
    Aac,
}

/// Number of live subscribers per kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Demand {
    pub jpeg: u32,
    pub h264: u32,
    pub pcm: u32,
    pub aac: u32,
}

impl Demand {
    fn slot(&mut self, kind: MediaKind) -> &mut u32 {
        match kind {
            MediaKind::Jpeg => &mut self.jpeg,
            MediaKind::H264 => &mut self.h264,
            MediaKind::Pcm => &mut self.pcm,
            MediaKind::Aac => &mut self.aac,
        }
    }
    pub fn video(&self) -> u32 {
        self.jpeg + self.h264
    }
    pub fn audio(&self) -> u32 {
        self.pcm + self.aac
    }
}

/// Receiver that releases its demand when dropped. A slow client gets
/// `RecvError::Lagged`: skip on (for H.264, up to the next keyframe).
pub struct Subscription<T: Clone> {
    pub rx: broadcast::Receiver<T>,
    kind: MediaKind,
    demand: Arc<watch::Sender<Demand>>,
}

impl<T: Clone> Subscription<T> {
    pub async fn recv(&mut self) -> Result<T, broadcast::error::RecvError> {
        self.rx.recv().await
    }
}

impl<T: Clone> Drop for Subscription<T> {
    fn drop(&mut self) {
        let kind = self.kind;
        self.demand.send_modify(|d| {
            let s = d.slot(kind);
            *s = s.saturating_sub(1);
        });
    }
}

pub struct Hub {
    jpeg: broadcast::Sender<Arc<JpegFrame>>,
    h264: broadcast::Sender<Arc<H264Frame>>,
    pcm: broadcast::Sender<Arc<PcmChunk>>,
    aac: broadcast::Sender<Arc<AacFrame>>,
    h264_params: watch::Sender<Option<H264Params>>,
    audio_format: watch::Sender<Option<AudioFormat>>,
    demand: Arc<watch::Sender<Demand>>,
    latest_jpeg: Mutex<Option<Arc<JpegFrame>>>,
    no_h264: AtomicBool,
    no_aac: AtomicBool,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        Self {
            jpeg: broadcast::channel(4).0,
            h264: broadcast::channel(120).0,
            pcm: broadcast::channel(64).0,
            aac: broadcast::channel(128).0,
            h264_params: watch::channel(None).0,
            audio_format: watch::channel(None).0,
            demand: Arc::new(watch::channel(Demand::default()).0),
            latest_jpeg: Mutex::new(None),
            no_h264: AtomicBool::new(false),
            no_aac: AtomicBool::new(false),
        }
    }

    pub fn push_jpeg(&self, f: JpegFrame) {
        let f = Arc::new(f);
        *self.latest_jpeg.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.clone());
        let _ = self.jpeg.send(f);
    }
    pub fn push_h264(&self, f: H264Frame) {
        let _ = self.h264.send(Arc::new(f));
    }
    pub fn push_pcm(&self, c: PcmChunk) {
        let _ = self.pcm.send(Arc::new(c));
    }
    pub fn push_aac(&self, f: AacFrame) {
        let _ = self.aac.send(Arc::new(f));
    }
    pub fn set_h264_params(&self, p: H264Params) {
        self.h264_params.send_replace(Some(p));
    }
    /// `None` means the source has no microphone.
    pub fn set_audio_format(&self, f: Option<AudioFormat>) {
        self.audio_format.send_replace(f);
    }

    /// Tell which encoders the source has (both are assumed at first), so that
    /// clients get a substitute at once instead of waiting for one that never starts.
    pub fn set_encoders(&self, h264: bool, aac: bool) {
        self.no_h264.store(!h264, Relaxed);
        self.no_aac.store(!aac, Relaxed);
    }
    pub fn has_h264(&self) -> bool {
        !self.no_h264.load(Relaxed)
    }
    pub fn has_aac(&self) -> bool {
        !self.no_aac.load(Relaxed)
    }

    fn sub<T: Clone>(&self, tx: &broadcast::Sender<T>, kind: MediaKind) -> Subscription<T> {
        let rx = tx.subscribe();
        self.demand.send_modify(|d| *d.slot(kind) += 1);
        Subscription { rx, kind, demand: self.demand.clone() }
    }
    pub fn subscribe_jpeg(&self) -> Subscription<Arc<JpegFrame>> {
        self.sub(&self.jpeg, MediaKind::Jpeg)
    }
    pub fn subscribe_h264(&self) -> Subscription<Arc<H264Frame>> {
        self.sub(&self.h264, MediaKind::H264)
    }
    pub fn subscribe_pcm(&self) -> Subscription<Arc<PcmChunk>> {
        self.sub(&self.pcm, MediaKind::Pcm)
    }
    pub fn subscribe_aac(&self) -> Subscription<Arc<AacFrame>> {
        self.sub(&self.aac, MediaKind::Aac)
    }

    /// Changes whenever a subscriber comes or goes.
    pub fn demand(&self) -> watch::Receiver<Demand> {
        self.demand.subscribe()
    }
    /// Set by the source once its encoder starts, which may be after a client asks.
    pub fn h264_params(&self) -> watch::Receiver<Option<H264Params>> {
        self.h264_params.subscribe()
    }
    pub fn audio_format(&self) -> watch::Receiver<Option<AudioFormat>> {
        self.audio_format.subscribe()
    }
    /// Possibly stale: nothing is encoded while nobody watches.
    pub fn latest_jpeg(&self) -> Option<Arc<JpegFrame>> {
        self.latest_jpeg.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demand_follows_subscriptions() {
        let hub = Hub::new();
        let d = hub.demand();
        let a = hub.subscribe_jpeg();
        let b = hub.subscribe_jpeg();
        assert_eq!(d.borrow().jpeg, 2);
        drop(a);
        assert_eq!(d.borrow().jpeg, 1);
        drop(b);
        assert_eq!(*d.borrow(), Demand::default());
    }
}
