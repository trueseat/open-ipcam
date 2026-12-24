//! Listener shared by HTTP, ONVIF and RTSP.
use crate::{Config, Device, Hub, State, record::Recorder};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;

/// Everything a connection handler needs.
pub struct App {
    pub config: Config,
    pub hub: Arc<Hub>,
    pub state: Arc<State>,
    pub device: Arc<dyn Device>,
    pub recorder: Arc<Recorder>,
    pub onvif: crate::onvif::Onvif,
}

/// Serves until `shutdown` becomes true or its sender is dropped.
pub async fn serve(
    _app: Arc<App>,
    _listener: TcpListener,
    _shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    todo!()
}
