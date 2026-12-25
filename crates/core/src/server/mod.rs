//! Listener shared by HTTP, ONVIF and RTSP.
mod body;
mod guard;
pub use guard::{Brake, Login};
mod http;
mod net;
mod slots;
pub use net::Stream;
#[cfg(test)]
mod tests;

use crate::{Config, Device, Hub, State, record::Recorder};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep, sleep, timeout};

/// Everything a connection handler needs.
pub struct App {
    pub config: Config,
    pub hub: Arc<Hub>,
    pub state: Arc<State>,
    pub device: Arc<dyn Device>,
    pub recorder: Arc<Recorder>,
    pub onvif: crate::onvif::Onvif,
    /// From [`crate::tls::Tls::load`].
    pub tls: Option<crate::tls::Tls>,
    /// Start with `Default::default()`.
    pub logins: Brake,
}

/// Longest first request line looked at to tell RTSP from HTTP.
const SNIFF_BYTES: usize = 2048;
/// Clients over the limit that still get a polite "busy" answer; the rest are dropped.
const MAX_REJECTING: usize = 8;

#[derive(Clone, Copy)]
struct Limits {
    /// Time for a complete request head, which is also how long an idle
    /// keep-alive connection may stay. Longer than Home Assistant's 10 s poll.
    head: Duration,
    /// Time for a request body.
    body: Duration,
    /// Longest time a client may accept no data at all.
    stall: Duration,
    /// An endless stream ends when its source delivers nothing for this long.
    source: Duration,
    /// Wait for a snapshot.
    shot: Duration,
    /// Time for running requests to finish at shutdown.
    grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head: Duration::from_secs(20),
            body: Duration::from_secs(10),
            stall: Duration::from_secs(20),
            source: Duration::from_secs(30),
            shot: Duration::from_secs(5),
            grace: Duration::from_secs(2),
        }
    }
}

/// Per-listener state shared by the connections.
struct Ctx {
    app: Arc<App>,
    limits: Limits,
    /// Keeps "tell the device, then store the value" in one piece.
    changes: Mutex<()>,
    shutdown: watch::Receiver<bool>,
}

/// Serves until `shutdown` becomes true or its sender is dropped.
pub async fn serve(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    #[cfg(feature = "tls")]
    if let Some(tls) = app.tls.clone() {
        // On a thread of its own, since nothing waits for it, not even the end.
        let _ = std::thread::Builder::new().name("identity".into()).spawn(move || tls.prepare());
    }
    serve_with(app, listener, shutdown, Limits::default()).await
}

async fn serve_with(
    app: Arc<App>,
    listener: TcpListener,
    mut shutdown: watch::Receiver<bool>,
    limits: Limits,
) -> io::Result<()> {
    let slots = slots::Slots::new(app.config.max_clients, app.config.auth_enabled());
    let rejecting = Arc::new(Semaphore::new(MAX_REJECTING));
    // Dropping the set, also when this future is dropped, ends every task in it.
    let mut tasks = JoinSet::new();
    if app.config.onvif_enabled() {
        let (app, shutdown) = (app.clone(), shutdown.clone());
        tasks.spawn(async move {
            if let Err(e) = crate::onvif::discovery(app, shutdown).await {
                tracing::warn!("ONVIF discovery is not available: {e}");
            }
        });
    }
    let ctx = Arc::new(Ctx { app, limits, changes: Mutex::new(()), shutdown: shutdown.clone() });
    loop {
        let (stream, peer) = tokio::select! {
            _ = ended(&mut shutdown) => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            r = listener.accept() => match r {
                Ok(c) => c,
                Err(e) => {
                    // Such as "too many open files": may pass, so do not spin or give up.
                    tracing::warn!("accept failed: {e}");
                    sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        if let Some(slot) = slots.admit(peer.ip()) {
            let ctx = ctx.clone();
            tasks.spawn(slots::CURRENT.scope(slot.clone(), async move {
                tokio::select! {
                    _ = slot.evicted() => tracing::debug!(%peer, "connection made room for a newer one"),
                    r = connection(ctx, stream, peer) => if let Err(e) = r {
                        tracing::debug!(%peer, "connection ended: {e}");
                    }
                }
            }));
        } else if let Ok(slot) = rejecting.clone().try_acquire_owned() {
            tasks.spawn(async move {
                let _slot = slot;
                let _ = timeout(Duration::from_secs(1), reject(stream)).await;
            });
        }
    }
    drop(listener);
    let _ =
        timeout(limits.grace + Duration::from_secs(1), async { while tasks.join_next().await.is_some() {} })
            .await;
    Ok(())
}

/// Resolves when `shutdown` is true or its sender is gone.
async fn ended(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

async fn reject(mut stream: TcpStream) -> io::Result<()> {
    // Closing with unread input would reset the connection and lose the answer.
    let mut buf = [0; SNIFF_BYTES];
    let _ = stream.read(&mut buf).await?;
    stream
        .write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 5\r\nContent-Type: text/plain\r\n\
              Content-Length: 17\r\nConnection: close\r\n\r\ntoo many clients\n",
        )
        .await?;
    stream.shutdown().await
}

async fn connection(ctx: Arc<Ctx>, stream: TcpStream, peer: SocketAddr) -> io::Result<()> {
    let mut shutdown = ctx.shutdown.clone();
    let _ = stream.set_nodelay(true);
    let opened = tokio::select! {
        _ = ended(&mut shutdown) => return Ok(()),
        r = timeout(ctx.limits.head, open(&ctx.app, stream)) => match r {
            Ok(r) => r?,
            Err(_) => return Err(io::ErrorKind::TimedOut.into()),
        },
    };
    let (mut stream, rtsp) = opened;
    if ctx.app.config.tls_only && !stream.secure() {
        return timeout(Duration::from_secs(1), refuse_plain(&mut stream, rtsp)).await?;
    }
    if rtsp {
        return tokio::select! {
            _ = ended(&mut shutdown) => Ok(()),
            r = crate::rtsp::handle(ctx.app.clone(), stream, peer) => r,
        };
    }
    let (local, secure) = (stream.local(), stream.secure());
    let (head, stall, grace) = (ctx.limits.head, ctx.limits.stall, ctx.limits.grace);
    let service = hyper::service::service_fn(move |req| {
        let ctx = ctx.clone();
        async move { Ok::<_, std::convert::Infallible>(http::handle(&ctx, req, peer, local, secure).await) }
    });
    let mut conn = std::pin::pin!(
        hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(head)
            .max_buf_size(32 * 1024)
            .serve_connection(TokioIo::new(StallGuard { stream, stall, timer: None }), service)
    );
    let done = tokio::select! {
        r = conn.as_mut() => r,
        _ = ended(&mut shutdown) => {
            conn.as_mut().graceful_shutdown();
            timeout(grace, conn).await.unwrap_or(Ok(()))
        }
    };
    done.map_err(io::Error::other)
}

/// Encrypted or not, HTTP or RTSP? One port serves all four.
async fn open(app: &App, stream: TcpStream) -> io::Result<(Stream, bool)> {
    /// The first byte of every TLS connection, and of nothing that is HTTP or RTSP.
    const TLS_HANDSHAKE: u8 = 0x16;
    let mut first = [0];
    if stream.peek(&mut first).await? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut stream = match &app.tls {
        #[cfg(feature = "tls")]
        Some(tls) if first[0] == TLS_HANDSHAKE => Stream::accept(stream, tls).await?,
        _ if first[0] == TLS_HANDSHAKE => return Err(io::Error::other("no encryption here")),
        _ => Stream::plain(stream)?,
    };
    loop {
        let seen = stream.look(SNIFF_BYTES).await?;
        let full = seen.len() >= SNIFF_BYTES;
        if let Some(rtsp) = sniff(seen).or(full.then_some(false)) {
            return Ok((stream, rtsp));
        }
    }
}

async fn refuse_plain(stream: &mut Stream, rtsp: bool) -> io::Result<()> {
    if !rtsp {
        const TEXT: &str = "This camera accepts encrypted connections only: https://\n";
        let head =
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: ";
        stream.write_all(format!("{head}{}\r\n\r\n{TEXT}", TEXT.len()).as_bytes()).await?;
    }
    stream.shutdown().await
}

/// `None` = more input needed.
fn sniff(data: &[u8]) -> Option<bool> {
    if !data[0].is_ascii_uppercase() {
        return Some(false); // garbage: let the HTTP parser refuse it
    }
    let (line, complete) = match data.iter().position(|b| *b == b'\n') {
        Some(end) => (data[..end].trim_ascii_end(), true),
        None => (data, false),
    };
    let mut words = line.split(|b| *b == b' ').skip(1);
    let url = words.next().unwrap_or_default();
    if url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"rtsp:")) {
        return Some(true);
    }
    complete.then(|| words.next().is_some_and(|v| v.starts_with(b"RTSP/")))
}

/// Fails writes once the client has taken nothing for `stall`.
struct StallGuard {
    stream: Stream,
    stall: Duration,
    timer: Option<Pin<Box<Sleep>>>,
}

impl StallGuard {
    fn watch<T>(&mut self, cx: &mut Context<'_>, r: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if r.is_ready() {
            self.timer = None;
            return r;
        }
        let stall = self.stall;
        let timer =
            self.timer.get_or_insert_with(|| Box::pin(tokio::time::sleep_until(Instant::now() + stall)));
        ready!(timer.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncRead for StallGuard {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for StallGuard {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.watch(cx, r)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.watch(cx, r)
    }
    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let r = Pin::new(&mut self.stream).poll_flush(cx);
        // Encrypted data waits in our own buffer. TCP is always "flushed", which must
        // not count as progress.
        if self.stream.secure() { self.watch(cx, r) } else { r }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
