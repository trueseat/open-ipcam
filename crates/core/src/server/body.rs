//! Response bodies: endless media streams and files.
use super::{Limits, ended};
use crate::hub::Subscription;
use crate::media::{AacFrame, AudioFormat, JpegFrame, PcmChunk};
use bytes::Bytes;
use http_body_util::{BodyExt, combinators::UnsyncBoxBody};
use hyper::body::Frame;
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast::error::RecvError, broadcast::error::TryRecvError, watch};
use tokio::time::{Duration, timeout};

pub type Body = UnsyncBoxBody<Bytes, io::Error>;

pub fn full(data: impl Into<Bytes>) -> Body {
    http_body_util::Full::new(data.into()).map_err(|e| match e {}).boxed_unsync()
}

/// Something that produces a body piece by piece; asked for more only when the
/// client has taken nearly everything before.
trait Source: Send + Sized + 'static {
    fn next(&mut self) -> impl Future<Output = io::Result<Option<Bytes>>> + Send;
}

type Step<S> = Pin<Box<dyn Future<Output = (S, io::Result<Option<Bytes>>)> + Send>>;

struct Pull<S>(Option<Step<S>>);

fn step<S: Source>(mut source: S) -> Step<S> {
    Box::pin(async move {
        let r = source.next().await;
        (source, r)
    })
}

fn pull<S: Source>(source: S) -> Body {
    Pull(Some(step(source))).boxed_unsync()
}

impl<S: Source> hyper::body::Body for Pull<S> {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let Some(running) = self.0.as_mut() else { return Poll::Ready(None) };
        let (source, r) = ready!(running.as_mut().poll(cx));
        self.0 = None;
        Poll::Ready(match r {
            Ok(Some(data)) => {
                self.0 = Some(step(source));
                Some(Ok(Frame::data(data)))
            }
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        })
    }
}

/// Next item, or `None` when the stream should end.
async fn receive<T: Clone>(
    sub: &mut Subscription<T>,
    shutdown: &mut watch::Receiver<bool>,
    patience: Duration,
) -> Option<T> {
    loop {
        let r = tokio::select! {
            _ = ended(shutdown) => return None,
            r = timeout(patience, sub.recv()) => r.ok()?,
        };
        match r {
            Ok(item) => return Some(item),
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return None,
        }
    }
}

pub const MJPEG_TYPE: &str = "multipart/x-mixed-replace; boundary=ipcamframe";

struct Mjpeg {
    sub: Subscription<Arc<JpegFrame>>,
    shutdown: watch::Receiver<bool>,
    patience: Duration,
    /// Pieces of the current frame, so that the image is not copied per client.
    queue: VecDeque<Bytes>,
}

impl Source for Mjpeg {
    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        if let Some(piece) = self.queue.pop_front() {
            return Ok(Some(piece));
        }
        let Some(mut frame) = receive(&mut self.sub, &mut self.shutdown, self.patience).await else {
            return Ok(None);
        };
        loop {
            match self.sub.rx.try_recv() {
                Ok(newer) => frame = newer,
                Err(TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        let head = format!(
            "Content-Type: image/jpeg\r\nContent-Length: {}\r\nX-Timestamp: {}.{:06}\r\n\r\n",
            frame.data.len(),
            frame.pts_us / 1_000_000,
            frame.pts_us % 1_000_000
        );
        self.queue.push_back(frame.data.clone());
        // Browsers show an image only once they see the boundary behind it.
        self.queue.push_back(Bytes::from_static(b"\r\n--ipcamframe\r\n"));
        Ok(Some(head.into()))
    }
}

pub fn mjpeg(sub: Subscription<Arc<JpegFrame>>, shutdown: watch::Receiver<bool>, limits: &Limits) -> Body {
    let queue = [Bytes::from_static(b"--ipcamframe\r\n")].into();
    pull(Mjpeg { sub, shutdown, patience: limits.source, queue })
}

struct Audio<T: Clone, F> {
    first: Option<Bytes>,
    sub: Subscription<Arc<T>>,
    pack: F,
    format: AudioFormat,
    current: watch::Receiver<Option<AudioFormat>>,
    shutdown: watch::Receiver<bool>,
    patience: Duration,
}

impl<T, F> Source for Audio<T, F>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> Option<Bytes> + Send + Sync + 'static,
{
    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        if let Some(head) = self.first.take() {
            return Ok(Some(head));
        }
        let Some(item) = receive(&mut self.sub, &mut self.shutdown, self.patience).await else {
            return Ok(None);
        };
        // The container cannot announce a new format; the client has to reconnect.
        if *self.current.borrow() != Some(self.format) {
            return Ok(None);
        }
        Ok((self.pack)(&item))
    }
}

pub struct AudioSource {
    pub format: AudioFormat,
    pub current: watch::Receiver<Option<AudioFormat>>,
    pub shutdown: watch::Receiver<bool>,
}

pub fn wav(sub: Subscription<Arc<PcmChunk>>, src: AudioSource, limits: &Limits) -> Body {
    let AudioSource { format, current, shutdown } = src;
    let first = Some(Bytes::copy_from_slice(&crate::audio::wav_header(format)));
    let pack = |c: &PcmChunk| Some(c.data.clone());
    pull(Audio { first, sub, pack, format, current, shutdown, patience: limits.source })
}

pub fn aac(sub: Subscription<Arc<AacFrame>>, src: AudioSource, limits: &Limits) -> Body {
    let AudioSource { format, current, shutdown } = src;
    let pack = move |f: &AacFrame| {
        let head = crate::audio::adts_header(format, f.data.len())?;
        Some([&head[..], &f.data].concat().into())
    };
    pull(Audio { first: None, sub, pack, format, current, shutdown, patience: limits.source })
}

struct FileRange {
    file: File,
    left: u64,
}

impl Source for FileRange {
    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        if self.left == 0 {
            return Ok(None);
        }
        let mut buf = vec![0; self.left.min(64 * 1024) as usize];
        let n = self.file.read(&mut buf).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.truncate(n);
        self.left -= n as u64;
        Ok(Some(buf.into()))
    }
}

/// `len` bytes from the current position of `file`.
pub fn file(file: File, len: u64) -> Body {
    pull(FileRange { file, left: len })
}
