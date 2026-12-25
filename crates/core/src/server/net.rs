//! A client's connection, encrypted or not.
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

enum Io {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<tokio_rustls::server::TlsStream<TcpStream>>),
}

pub struct Stream {
    io: Io,
    /// Read already, to see what the client wants, and handed out again.
    ahead: Vec<u8>,
    local: SocketAddr,
}

impl Stream {
    pub fn plain(io: TcpStream) -> io::Result<Self> {
        Ok(Self { local: io.local_addr()?, io: Io::Plain(io), ahead: Vec::new() })
    }

    #[cfg(feature = "tls")]
    pub async fn accept(io: TcpStream, tls: &crate::tls::Tls) -> io::Result<Self> {
        let local = io.local_addr()?;
        let io = Io::Tls(Box::new(tls.acceptor().accept(io).await?));
        Ok(Self { local, io, ahead: Vec::new() })
    }

    pub fn local(&self) -> SocketAddr {
        self.local
    }

    pub fn secure(&self) -> bool {
        !matches!(self.io, Io::Plain(_))
    }

    /// Everything read so far, after waiting for more. Only before the first read.
    pub async fn look(&mut self, most: usize) -> io::Result<&[u8]> {
        let mut buf = vec![0; most.saturating_sub(self.ahead.len())];
        let n = match &mut self.io {
            Io::Plain(s) => s.read(&mut buf).await?,
            #[cfg(feature = "tls")]
            Io::Tls(s) => s.read(&mut buf).await?,
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.ahead.extend_from_slice(&buf[..n]);
        Ok(&self.ahead)
    }
}

macro_rules! forward {
    ($self:ident, $s:ident => $e:expr) => {
        match &mut $self.io {
            Io::Plain(s) => {
                let $s = Pin::new(s);
                $e
            }
            #[cfg(feature = "tls")]
            Io::Tls(s) => {
                let $s = Pin::new(s.as_mut());
                $e
            }
        }
    };
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.ahead.is_empty() {
            let n = self.ahead.len().min(buf.remaining());
            buf.put_slice(&self.ahead[..n]);
            self.ahead.drain(..n);
            return Poll::Ready(Ok(()));
        }
        forward!(self, s => s.poll_read(cx, buf))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        forward!(self, s => s.poll_write(cx, buf))
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        forward!(self, s => s.poll_write_vectored(cx, bufs))
    }
    fn is_write_vectored(&self) -> bool {
        match &self.io {
            Io::Plain(s) => s.is_write_vectored(),
            #[cfg(feature = "tls")]
            Io::Tls(s) => s.is_write_vectored(),
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        forward!(self, s => s.poll_flush(cx))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        forward!(self, s => s.poll_shutdown(cx))
    }
}
