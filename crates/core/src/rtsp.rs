//! RTSP 1.0 server.
use crate::server::App;
use std::{net::SocketAddr, sync::Arc};
use tokio::net::TcpStream;

/// Handles one RTSP connection. No bytes have been consumed from `stream`.
pub async fn handle(_app: Arc<App>, _stream: TcpStream, _peer: SocketAddr) -> std::io::Result<()> {
    todo!()
}
