//! Serves a test pattern with a tone over RTSP, without a camera:
//!
//! `cargo run --example rtsp_clip -- [PORT] [USER PASSWORD]`
//! `ffplay rtsp://127.0.0.1:8554/h264_aac.sdp`
use ipcam_core::{Command, Config, Device, Hub, State, onvif::Onvif, record::Recorder, server::App};
use std::sync::Arc;

#[path = "common/clip.rs"]
mod clip;

struct NoControls;
impl Device for NoControls {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        println!("command: {cmd:?}");
        Ok(())
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let config = Config {
        port: args.next().and_then(|p| p.parse().ok()).unwrap_or(8554),
        username: args.next().unwrap_or_default(),
        password: args.next().unwrap_or_default(),
        ..Default::default()
    };
    config.validate().map_err(std::io::Error::other)?;
    if !clip::have_ffmpeg() {
        return Err(std::io::Error::other("ffmpeg is needed to make the clip"));
    }
    let clip = clip::make(&std::env::temp_dir().join("open-ipcam-clip"));
    let (hub, state) = (Arc::new(Hub::new()), Arc::new(State::default()));
    let has = clip::Has { h264: true, aac: true, microphone: true };
    tokio::spawn(clip::play(clip, hub.clone(), has));

    let listener = tokio::net::TcpListener::bind((config.bind.as_str(), config.port)).await?;
    println!("rtsp://{}/h264_aac.sdp", listener.local_addr()?);
    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let app = Arc::new(App {
        config,
        hub,
        state,
        device: Arc::new(NoControls),
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    });
    let (_running, shutdown) = tokio::sync::watch::channel(false);
    ipcam_core::server::serve(app, listener, shutdown).await
}
