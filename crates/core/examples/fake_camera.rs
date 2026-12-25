//! Camera without hardware, for trying clients:
//! `cargo run --example fake_camera -- PORT [USER PASSWORD [RECORDINGS_DIR]]`
use ipcam_core::media::{AudioFormat, JpegFrame, PcmChunk, YuvImage};
use ipcam_core::{Command, Config, Device, Hub, State, onvif::Onvif, record::Recorder, server};
use std::{sync::Arc, time::Duration};

struct Fake;

impl Device for Fake {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        println!("{cmd:?}");
        match cmd {
            Command::Zoom(z) if !(100..=400).contains(z) => Err("zoom goes from 100 to 400".into()),
            _ => Ok(()),
        }
    }
}

const W: usize = 640;
const H: usize = 480;

fn picture(n: usize) -> Result<JpegFrame, String> {
    let y: Vec<u8> = (0..W * H).map(|i| ((i % W + i / W + n * 8) / 2) as u8).collect();
    let uv: Vec<u8> = (0..W * H / 4).map(|i| (64 + i % (W / 2) * 128 / (W / 2)) as u8).collect();
    let img = YuvImage {
        width: W as u32,
        height: H as u32,
        y: &y,
        u: &uv,
        v: &uv,
        y_stride: W,
        uv_stride: W / 2,
        uv_pixel_stride: 1,
    };
    let (data, width, height) = ipcam_core::video::encode_jpeg(&img, 80, 0)?;
    Ok(JpegFrame { data: data.into(), width, height, pts_us: n as u64 * 100_000 })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut config = Config { name: "Fake camera".into(), ..Config::default() };
    config.port = args.next().map_or(Ok(8080), |p| p.parse())?;
    config.username = args.next().unwrap_or_default();
    config.password = args.next().unwrap_or_default();
    config.recordings_dir = args.next().map(Into::into);
    config.device_id = "6f1c0a52-3b0e-4d0f-9d2e-0a1b2c3d4e5f".into();
    config.validate()?;

    let hub = Arc::new(Hub::new());
    let state = Arc::new(State::default());
    for key in ["torch", "focus", "ffc", "night_vision", "overlay", "motion_detect"] {
        state.declare_switch(key, false);
    }
    state.declare("zoom", "100", &[]);
    state.declare("quality", "80", &[]);
    state.declare("orientation", "landscape", &["landscape", "portrait"]);
    state.set_sensor("battery_level", "%", 87.0);
    state.set_sensor("motion_active", "", 0.0);

    let (media, sound) = (hub.clone(), hub.clone());
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        for n in 0.. {
            tick.tick().await;
            if media.demand().borrow().jpeg > 0
                && let Ok(p) = picture(n)
            {
                media.push_jpeg(p);
            }
        }
    });
    hub.set_audio_format(Some(AudioFormat { sample_rate: 16000, channels: 1 }));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        for n in 0u64.. {
            tick.tick().await;
            let tone = |i: u64| ((((n * 1600 + i) as f64 * 0.17).sin() * 3000.0) as i16).to_le_bytes();
            let data = (0..1600).flat_map(tone).collect::<Vec<u8>>().into();
            sound.push_pcm(PcmChunk { data, pts_us: n * 100_000 });
        }
    });

    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let listener = tokio::net::TcpListener::bind((config.bind.as_str(), config.port)).await?;
    println!("listening on {}", listener.local_addr()?);
    let app = server::App {
        config,
        hub,
        state,
        device: Arc::new(Fake),
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    };
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    server::serve(Arc::new(app), listener, shutdown).await?;
    Ok(())
}
