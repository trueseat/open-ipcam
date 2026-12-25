//! Test pattern with ONVIF, for `tests/ha/onvif_check.py` (needs ffmpeg):
//!
//! `cargo run --example onvif_camera -- [BIND] [PORT] [USER PASSWORD]`
//!
//! The setting `test_motion` turns the motion sensor on and off. Discovery uses
//! private networks only, unless BIND names an address.
use ipcam_core::{Command, Config, Device, Hub, State, onvif::Onvif, record::Recorder, server};
use std::sync::Arc;

#[path = "common/clip.rs"]
mod clip;

struct FakeMotion(Arc<State>);
impl Device for FakeMotion {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        if let Command::Setting { key, value } = cmd
            && key == "test_motion"
        {
            self.0.set_sensor("motion_active", "", f64::from(value == "on"));
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut config = Config {
        name: "Test Camera".into(),
        bind: args.next().unwrap_or("0.0.0.0".into()),
        port: args.next().and_then(|p| p.parse().ok()).unwrap_or(8080),
        username: args.next().unwrap_or_default(),
        password: args.next().unwrap_or_default(),
        ..Default::default()
    };
    // Two of them on one machine are two cameras.
    config.device_id = format!("onvif-example-{}", config.port);
    config.validate().map_err(std::io::Error::other)?;
    if !clip::have_ffmpeg() {
        return Err(std::io::Error::other("ffmpeg is needed to make the clip"));
    }
    let clip = clip::make(&std::env::temp_dir().join("open-ipcam-onvif-clip"));
    let (hub, state) = (Arc::new(Hub::new()), Arc::new(State::default()));
    state.declare_switch("test_motion", false);
    let has = clip::Has { h264: true, aac: true, microphone: true };
    tokio::spawn(clip::play(clip, hub.clone(), has));

    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let listener = tokio::net::TcpListener::bind((config.bind.as_str(), config.port)).await?;
    println!("listening on {}", listener.local_addr()?);
    let device = Arc::new(FakeMotion(state.clone()));
    let app = server::App {
        config,
        hub,
        state,
        device,
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    };
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        // End of input stops it cleanly, which sends the discovery Bye.
        let _ =
            tokio::task::spawn_blocking(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink())).await;
        let _ = stop.send(true);
    });
    server::serve(Arc::new(app), listener, shutdown).await
}
