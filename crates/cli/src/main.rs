//! `open-ipcam`: turns a PC or router with a camera into a network camera.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

#[cfg(feature = "audio")]
mod audio;
#[cfg(feature = "h264")]
mod codec;
mod device;
#[cfg(feature = "h264")]
mod h264;
mod image;
mod pipeline;
mod settings;
mod source;

use ipcam_core::{Hub, State, record::Recorder, server::App, tls::Tls};
use lexopt::prelude::*;
use settings::Settings;
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch};

const HELP: &str = "\
Turns a PC or router with a camera into a network camera.

Usage: open-ipcam [COMMAND] [OPTIONS]

Commands:
  run           Serve the camera (default); writes a configuration if there is none
  init          Write a configuration with a new password, and show it
  list-cameras  Show cameras and their picture formats
  get-codec     Download Cisco's H.264 encoder, after showing its licence
  check         Check the configuration, the port and the camera

Options:
  -c, --config <FILE>    Configuration file
      --camera <CAMERA>  auto, test, a device path or an index
      --width <N>  --height <N>  --fps <N>  --rotation <DEGREES>
      --bind <ADDRESS>  --port <N>
      --yes              get-codec: accept the licence without asking
  -v, --verbose          More log output; twice for even more
  -h, --help
  -V, --version

Options override the configuration file; `init` writes them into it.";

#[derive(Default)]
struct Args {
    command: Option<String>,
    config: Option<PathBuf>,
    camera: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    rotation: Option<u32>,
    bind: Option<String>,
    port: Option<u16>,
    yes: bool,
    verbose: u8,
}

impl Args {
    /// `None` after `--help` or `--version`.
    fn parse(mut p: lexopt::Parser) -> Result<Option<Self>, lexopt::Error> {
        let mut a = Self::default();
        while let Some(arg) = p.next()? {
            match arg {
                Value(v) if a.command.is_none() => a.command = Some(v.string()?),
                Short('c') | Long("config") => a.config = Some(p.value()?.into()),
                Long("camera") => a.camera = Some(p.value()?.string()?),
                Long("width") => a.width = Some(p.value()?.parse()?),
                Long("height") => a.height = Some(p.value()?.parse()?),
                Long("fps") => a.fps = Some(p.value()?.parse()?),
                Long("rotation") => a.rotation = Some(p.value()?.parse()?),
                Long("bind") => a.bind = Some(p.value()?.string()?),
                Long("port") => a.port = Some(p.value()?.parse()?),
                Long("yes") => a.yes = true,
                Short('v') | Long("verbose") => a.verbose = a.verbose.saturating_add(1),
                Short('h') | Long("help") => {
                    println!("{HELP}");
                    return Ok(None);
                }
                Short('V') | Long("version") => {
                    println!("open-ipcam {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                other => return Err(other.unexpected()),
            }
        }
        Ok(Some(a))
    }

    fn apply(&self, s: &mut Settings) {
        fn set<T: Clone>(to: &mut T, from: &Option<T>) {
            if let Some(v) = from {
                to.clone_from(v);
            }
        }
        set(&mut s.camera.device, &self.camera);
        set(&mut s.camera.width, &self.width);
        set(&mut s.camera.height, &self.height);
        set(&mut s.camera.fps, &self.fps);
        set(&mut s.camera.rotation, &self.rotation);
        set(&mut s.server.bind, &self.bind);
        set(&mut s.server.port, &self.port);
    }

    fn config_path(&self) -> PathBuf {
        self.config.clone().unwrap_or_else(settings::default_path)
    }

    fn load(&self) -> Result<Settings, String> {
        let mut s = Settings::load(&self.config_path())?;
        self.apply(&mut s);
        s.validate()?;
        Ok(s)
    }
}

fn main() -> ExitCode {
    let args = match Args::parse(lexopt::Parser::from_env()) {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("open-ipcam: {e}\nTry: open-ipcam --help");
            return ExitCode::from(2);
        }
    };
    let level = match args.verbose {
        0 => tracing::Level::INFO,
        1 => tracing::Level::DEBUG,
        _ => tracing::Level::TRACE,
    };
    tracing_subscriber::fmt().with_max_level(level).with_target(false).with_writer(std::io::stderr).init();

    let result = match args.command.as_deref().unwrap_or("run") {
        "run" => run(&args),
        "init" => init(&args).map(|()| println!("Start the camera with: open-ipcam")),
        "list-cameras" => list_cameras(),
        "get-codec" => get_codec(args.yes),
        "check" => check(&args),
        other => Err(format!("unknown command {other}; see open-ipcam --help")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("open-ipcam: {e}");
            ExitCode::FAILURE
        }
    }
}

fn init(args: &Args) -> Result<(), String> {
    let path = args.config_path();
    let mut s = Settings::generate()?;
    args.apply(&mut s);
    s.validate()?;
    s.create(&path)?;
    println!("Wrote {}\nUser: {}\nPassword: {}", path.display(), s.server.username, s.server.password);
    #[cfg(feature = "h264")]
    if matches!(s.camera.h264, settings::H264Mode::Auto | settings::H264Mode::Software)
        && let Err(e @ codec::Problem::Missing) = codec::load()
    {
        println!("Note: {e}");
    }
    Ok(())
}

fn get_codec(_yes: bool) -> Result<(), String> {
    #[cfg(feature = "h264")]
    return codec::get(_yes);
    #[cfg(not(feature = "h264"))]
    Err("this build cannot use an H.264 codec".into())
}

fn describe_h264(mode: settings::H264Mode) -> String {
    match mode {
        settings::H264Mode::Off => return "off".into(),
        settings::H264Mode::Camera => return "only from the camera".into(),
        settings::H264Mode::Auto | settings::H264Mode::Software => {}
    }
    #[cfg(feature = "h264")]
    return codec::load().map_or_else(|e| e.to_string(), |_| format!("ready; {}", codec::ATTRIBUTION));
    #[cfg(not(feature = "h264"))]
    "no software encoder in this build".into()
}

fn list_cameras() -> Result<(), String> {
    let lines = source::list().map_err(|e| e.to_string())?;
    if lines.is_empty() {
        println!(
            "No camera found, or no permission to use it. A test picture is always there: --camera test"
        );
    }
    lines.iter().for_each(|l| println!("{l}"));
    Ok(())
}

fn check(args: &Args) -> Result<(), String> {
    let s = args.load()?;
    println!("Configuration: ok ({})", args.config_path().display());
    if !s.server.auth_enabled() {
        println!("Warning: no password; anyone on the network can watch");
    }
    if s.server.device_id.is_empty() {
        println!("Warning: device_id is empty, so Home Assistant sees a new camera at every start");
    }
    if s.camera.audio && !cfg!(feature = "audio") {
        println!("Audio: not in this build");
    }
    println!("H.264 encoder: {}", describe_h264(s.camera.h264));
    let addr = format!("{}:{}", s.server.bind, s.server.port);
    std::net::TcpListener::bind(&addr).map_err(|e| format!("address {addr}: {e}"))?;
    println!("Address: {addr} is free");
    let mut camera = source::open(&s.camera, source::Want::Picture).map_err(|e| format!("camera: {e}"))?;
    let i = camera.info().clone();
    println!("Camera: {}, {} {}x{} at {} fps", i.name, i.format, i.width, i.height, i.fps);
    camera.next().map_err(|e| format!("camera: {e}"))?;
    println!("Picture: ok");
    Ok(())
}

fn run(args: &Args) -> Result<(), String> {
    let path = args.config_path();
    if !path.try_exists().unwrap_or(false) {
        let mut s = Settings::generate()?;
        args.apply(&mut s);
        s.create(&path)?;
        tracing::info!("wrote {}; user name and password are in there", path.display());
    }
    let mut s = args.load()?;
    if s.server.device_id.is_empty() {
        tracing::warn!("device_id is empty; using a temporary one");
        s.server.device_id = settings::random_uuid()?;
    }
    if !s.server.auth_enabled() {
        tracing::warn!("no password set: anyone on the network can watch");
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let result = runtime.block_on(serve(s));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn serve(s: Settings) -> Result<(), String> {
    let tls = Tls::load(&s.server)?;
    if let Some(t) = &tls {
        tracing::info!("certificate SHA-256: {}", t.fingerprint());
    }
    let addr = format!("{}:{}", s.server.bind, s.server.port);
    let listener = TcpListener::bind(&addr).await.map_err(|e| format!("address {addr}: {e}"))?;
    let (hub, state) = (Arc::new(Hub::new()), Arc::new(State::default()));
    let controls = Arc::new(device::Controls::new(s.camera.clone()));
    let shared = Arc::new(pipeline::Shared {
        hub: hub.clone(),
        state: state.clone(),
        controls: controls.clone(),
        camera: s.camera,
        start: Instant::now(),
        stop: false.into(),
        runtime: tokio::runtime::Handle::current(),
    });
    let recorder = Recorder::new(&s.server, hub.clone(), state.clone());
    let app = Arc::new(App {
        config: s.server,
        hub,
        state,
        device: controls,
        recorder: recorder.clone(),
        onvif: ipcam_core::onvif::Onvif::new(),
        tls,
        logins: Default::default(),
    });

    let mut threads = vec![spawn("camera", &shared, pipeline::run)?];
    #[cfg(feature = "audio")]
    if shared.camera.audio {
        threads.push(spawn("microphone", &shared, audio::run)?);
    }
    tracing::info!("listening on {addr}");

    let (stop, stopped) = watch::channel(false);
    let mut server = tokio::spawn(ipcam_core::server::serve(app, listener, stopped));
    let result = tokio::select! {
        r = &mut server => r.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string())),
        () = signal() => {
            tracing::info!("stopping");
            if let Err(e) = recorder.stop() {
                tracing::warn!("recording: {e}");
            }
            let _ = stop.send(true);
            tokio::select! {
                _ = tokio::time::timeout(Duration::from_secs(5), &mut server) => {}
                () = signal() => {}
            }
            Ok(())
        }
    };
    // Closing the camera properly matters to some drivers, but a stuck one
    // must not keep the program alive.
    shared.stop.store(true, Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while threads.iter().any(|t| !t.is_finished()) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    threads.clear();
    result
}

fn spawn(
    name: &str,
    shared: &Arc<pipeline::Shared>,
    run: fn(&Arc<pipeline::Shared>),
) -> Result<std::thread::JoinHandle<()>, String> {
    let shared = shared.clone();
    std::thread::Builder::new().name(name.into()).spawn(move || run(&shared)).map_err(|e| e.to_string())
}

/// Ctrl-C, or the system asking the program to stop.
async fn signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    #[cfg(windows)]
    if let (Ok(mut close), Ok(mut shutdown)) =
        (tokio::signal::windows::ctrl_close(), tokio::signal::windows::ctrl_shutdown())
    {
        tokio::select! {
            _ = close.recv() => {}
            _ = shutdown.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_override_the_file() {
        let a = Args::parse(lexopt::Parser::from_args(["--camera", "test", "--port=81", "check"]))
            .unwrap()
            .unwrap();
        assert_eq!(a.command.as_deref(), Some("check"));
        let mut s = Settings::default();
        a.apply(&mut s);
        assert_eq!((s.camera.device.as_str(), s.server.port, s.camera.width), ("test", 81, 1280));
        assert!(Args::parse(lexopt::Parser::from_args(["--prot", "1"])).is_err());
    }
}
