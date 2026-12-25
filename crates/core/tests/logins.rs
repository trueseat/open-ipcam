//! The brake on password guessing covers RTSP and counts together with HTTP.
use ipcam_core::{Command, Config, Device, Hub, State, onvif::Onvif, record::Recorder, server};
use std::{net::SocketAddr, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct Nothing;
impl Device for Nothing {
    fn command(&self, _: &Command) -> Result<(), String> {
        Err("none".into())
    }
}

async fn ask(addr: SocketAddr, text: &str) -> String {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(text.as_bytes()).await.unwrap();
    let mut buf = vec![0; 4096];
    let n = s.read(&mut buf).await.unwrap();
    String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn guessing_is_braked_across_protocols() {
    let config = Config { username: "a".into(), password: "b".into(), onvif: false, ..Config::default() };
    let (hub, state) = (Arc::new(Hub::new()), Arc::new(State::default()));
    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let app = server::App {
        config,
        hub,
        state,
        device: Arc::new(Nothing),
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (_stop, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(server::serve(Arc::new(app), listener, rx));

    // "x:y" and "a:b"
    let http = |c: &str| format!("GET /status.json HTTP/1.1\r\nHost: h\r\nAuthorization: Basic {c}\r\n\r\n");
    let rtsp = |c: &str| {
        format!("DESCRIBE rtsp://h/jpeg_none.sdp RTSP/1.0\r\nCSeq: 1\r\nAuthorization: Basic {c}\r\n\r\n")
    };
    assert!(ask(addr, &http("YTpi")).await.contains(" 200 "));
    for _ in 0..5 {
        assert!(ask(addr, &http("eDp5")).await.contains(" 401 "));
        assert!(ask(addr, &rtsp("eDp5")).await.contains(" 401 "));
    }
    assert!(ask(addr, &http("YTpi")).await.contains(" 429 "));
    assert!(ask(addr, &rtsp("YTpi")).await.contains(" 503 "));
}
