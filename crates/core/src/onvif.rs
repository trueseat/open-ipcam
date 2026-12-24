//! ONVIF device, media and event services plus WS-Discovery.
use crate::server::App;
use std::sync::Arc;
use tokio::sync::watch;

pub struct SoapReply {
    pub status: u16,
    /// Body is always `application/soap+xml; charset=utf-8`.
    pub body: String,
}

/// State shared by requests (event subscriptions, seen nonces).
pub struct Onvif {}

impl Onvif {
    pub fn new() -> Self {
        todo!()
    }
    /// Handles `POST /onvif/...`. Does its own authentication (WS-Security
    /// UsernameToken); `http_authed` is true when valid HTTP credentials came along.
    /// `host` is the authority the client used, for building URLs. May wait (PullMessages).
    pub async fn handle(
        &self,
        _app: &App,
        _path: &str,
        _host: &str,
        _http_authed: bool,
        _body: &[u8],
    ) -> SoapReply {
        todo!()
    }
}

/// Answers WS-Discovery probes on UDP 3702 until shutdown.
pub async fn discovery(_app: Arc<App>, _shutdown: watch::Receiver<bool>) -> std::io::Result<()> {
    todo!()
}
