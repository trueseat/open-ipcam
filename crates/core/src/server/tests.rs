//! Real sockets, fake camera.
use super::*;
use crate::Command;
use crate::media::{AacFrame, AudioFormat, JpegFrame, PcmChunk};
use base64::Engine;
use std::path::PathBuf;

const AUTH: &str = "Authorization: Basic YWRtaW46czNjcmV0\r\n"; // admin:s3cret

#[derive(Default)]
struct FakeDevice(Mutex<Vec<Command>>);

impl Device for FakeDevice {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        if matches!(cmd, Command::Setting { key, .. } if key == "ffc") {
            return Err("Ok, but no front camera".into());
        }
        self.0.lock().unwrap().push(cmd.clone());
        Ok(())
    }
}

struct Server {
    app: Arc<App>,
    device: Arc<FakeDevice>,
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<io::Result<()>>,
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn quick() -> Limits {
    Limits {
        head: Duration::from_millis(700),
        body: Duration::from_millis(500),
        stall: Duration::from_millis(500),
        source: Duration::from_secs(5),
        shot: Duration::from_millis(400),
        grace: Duration::from_millis(500),
    }
}

async fn start(password: &str, limits: Limits, max_clients: usize) -> Server {
    let username = if password.is_empty() { "" } else { "admin" };
    let config =
        Config { username: username.into(), password: password.into(), max_clients, ..Config::default() };
    start_with(config, limits).await
}

async fn start_with(config: Config, limits: Limits) -> Server {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ipcam-server-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config =
        Config { name: "Test <cam>".into(), recordings_dir: Some(dir.clone()), onvif: false, ..config };
    let hub = Arc::new(Hub::new());
    let state = Arc::new(State::default());
    for key in ["torch", "focus", "ffc", "night_vision", "motion_detect"] {
        state.declare_switch(key, false);
    }
    state.declare("zoom", "100", &[]);
    state.declare("orientation", "landscape", &["landscape", "portrait"]);
    state.set_sensor("battery_level", "%", 87.0);
    state.set_sensor("broken", "", f64::NAN);
    let device = Arc::new(FakeDevice::default());
    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let tls = crate::tls::Tls::load(&config).unwrap();
    let app = Arc::new(App {
        config,
        hub,
        state,
        device: device.clone(),
        recorder,
        onvif: crate::onvif::Onvif::new(),
        tls,
        logins: Default::default(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(serve_with(app.clone(), listener, rx, limits));
    Server { app, device, addr, stop, task, dir }
}

fn jpeg(n: u8, len: usize) -> JpegFrame {
    JpegFrame { data: vec![n; len].into(), width: 640, height: 480, pts_us: 1_500_000 + u64::from(n) }
}

impl Server {
    async fn open(&self, data: &[u8]) -> TcpStream {
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        s.write_all(data).await.unwrap();
        s
    }

    /// Sends one request with extra header lines, returns status, head and body.
    async fn ask(&self, line: &str, extra: &str) -> (u16, String, Vec<u8>) {
        let req = format!("{line} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{extra}\r\n", self.addr);
        let mut s = self.open(req.as_bytes()).await;
        let mut all = Vec::new();
        timeout(Duration::from_secs(8), s.read_to_end(&mut all)).await.expect("no answer").unwrap();
        split(&all)
    }
    async fn status(&self, line: &str, extra: &str) -> u16 {
        self.ask(line, extra).await.0
    }
    async fn json(&self, path: &str) -> serde_json::Value {
        let (status, _, body) = self.ask(&format!("GET {path}"), AUTH).await;
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }
}

fn split(all: &[u8]) -> (u16, String, Vec<u8>) {
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").expect("no response head");
    let head = String::from_utf8(all[..end].to_vec()).unwrap();
    (head[9..12].parse().unwrap(), head.to_ascii_lowercase(), all[end + 4..].to_vec())
}

async fn read_until(s: &mut TcpStream, have: &mut Vec<u8>, needle: &[u8]) {
    let work = async {
        while !have.windows(needle.len()).any(|w| w == needle) {
            assert_ne!(s.read_buf(have).await.unwrap(), 0, "closed: {}", String::from_utf8_lossy(have));
        }
    };
    timeout(Duration::from_secs(8), work).await.expect("expected data did not come");
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..400 {
        if ok() {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("{what}");
}

#[tokio::test]
async fn login_is_needed_everywhere() {
    let s = start("s3cret", quick(), 32).await;
    for path in [
        "/",
        "/video",
        "/shot.jpg",
        "/audio.wav",
        "/status.json",
        "/sensors.json",
        "/enabletorch",
        "/settings/torch?set=on",
        "/recordings.json",
        "/recordings/a.mp4",
        "/nothing",
    ] {
        let (status, head, _) = s.ask(&format!("GET {path}"), "").await;
        assert_eq!(status, 401, "{path}");
        assert!(head.contains("www-authenticate: basic realm="));
    }
    assert_eq!(s.status("POST /recordings/a.mp4/delete", "").await, 401);
    assert!(s.device.0.lock().unwrap().is_empty());
    assert_eq!(s.status("GET /status.json", AUTH).await, 200);
    assert_eq!(s.status("GET /status.json", "Authorization: Digest x\r\n").await, 401);
    assert_eq!(s.status("GET /status.json", "Authorization: Basic !!!\r\n").await, 401);
}

#[tokio::test]
async fn guessing_is_slowed_down() {
    let s = start("s3cret", quick(), 32).await;
    let wrong = base64::engine::general_purpose::STANDARD.encode("admin:wrong");
    let wrong = format!("Authorization: Basic {wrong}\r\n");
    for _ in 0..10 {
        assert_eq!(s.status("GET /", &wrong).await, 401);
    }
    let (status, head, _) = s.ask("GET /", &wrong).await;
    assert_eq!(status, 429);
    assert!(head.contains("retry-after:"));
    sleep(Duration::from_millis(5100)).await;
    assert_eq!(s.status("GET /", AUTH).await, 200);
}

#[tokio::test]
async fn state_and_controls() {
    let s = start("s3cret", quick(), 32).await;
    s.app.hub.push_jpeg(jpeg(1, 10));
    let v = s.json("/status.json?show_avail=1").await;
    assert_eq!(v["name"], "Test <cam>");
    assert_eq!(v["video_size"], "640x480");
    assert_eq!(v["curvals"]["torch"], "off");
    assert_eq!(v["avail"]["orientation"][1], "portrait");
    assert!(s.json("/status.json").await.get("avail").is_none());

    let v = s.json("/sensors.json").await;
    assert_eq!(v["battery_level"]["unit"], "%");
    assert_eq!(v["battery_level"]["data"][0][1][0], 87.0);
    assert!(v.get("broken").is_none());

    let setting = |key: &str, value: &str| Command::Setting { key: key.into(), value: value.into() };
    for (path, key, value, command) in [
        ("/enabletorch", "torch", "on", Some(Command::Torch(true))),
        ("/disabletorch", "torch", "off", Some(Command::Torch(false))),
        ("/settings/torch?set=on", "torch", "on", Some(Command::Torch(true))),
        ("/focus", "focus", "on", Some(Command::Focus(true))),
        ("/nofocus", "focus", "off", Some(Command::Focus(false))),
        ("/settings/ptz?zoom=150", "zoom", "150", Some(Command::Zoom(150))),
        ("/settings/night_vision?set=on", "night_vision", "on", Some(setting("night_vision", "on"))),
        (
            "/settings/orientation?set=portrait",
            "orientation",
            "portrait",
            Some(setting("orientation", "portrait")),
        ),
        ("/settings/motion_detect?set=on", "motion_detect", "on", None),
    ] {
        s.device.0.lock().unwrap().clear();
        let (status, _, body) = s.ask(&format!("GET {path}"), AUTH).await;
        assert_eq!((status, &body[..]), (200, &b"Ok"[..]), "{path}");
        assert_eq!(s.device.0.lock().unwrap().first().cloned(), command, "{path}");
        assert_eq!(s.json("/status.json").await["curvals"][key], value, "{path}");
    }

    s.device.0.lock().unwrap().clear();
    for path in [
        "/settings/Ok?set=on",
        "/settings/torch?set=Ok",
        "/settings/torch",
        "/settings/ptz",
        "/settings/ptz?zoom=-5",
        "/settings/ptz?zoom=abc",
        "/settings/ffc?set=on",
        "/settings/%zz?set=1",
        "/settings/video_recording?set=maybe",
    ] {
        let (status, _, body) = s.ask(&format!("GET {path}"), AUTH).await;
        assert!((400..500).contains(&status), "{path}: {status}");
        assert!(!String::from_utf8(body).unwrap().contains("Ok"), "{path}");
    }
    assert!(s.device.0.lock().unwrap().is_empty());
    assert_eq!(s.json("/status.json").await["curvals"]["ffc"], "off");
}

#[tokio::test]
async fn other_sites_cannot_control_the_camera() {
    let s = start("s3cret", quick(), 32).await;
    let own = format!("Origin: http://{}\r\n", s.addr);
    let browser = "User-Agent: Mozilla/5.0\r\n";
    for (line, extra, want) in [
        ("GET /enabletorch", "Sec-Fetch-Site: cross-site\r\n", 403),
        ("GET /enabletorch", "Sec-Fetch-Site: same-site\r\n", 403),
        ("GET /enabletorch", "Origin: http://evil.example\r\n", 403),
        ("POST /startvideo", "Origin: null\r\n", 403),
        ("POST /recordings/a.mp4/delete", "Origin: http://evil.example\r\n", 403),
        ("GET /enabletorch", browser, 403),
        ("HEAD /enabletorch", "", 405),
        ("GET /recordings/a.mp4/delete", "", 405),
        ("DELETE /recordings/a.mp4", "", 405),
        ("POST /enabletorch", &own, 200),
        ("GET /enabletorch", "Sec-Fetch-Site: same-origin\r\n", 200),
    ] {
        assert_eq!(s.status(line, &format!("{AUTH}{extra}")).await, want, "{line} {extra}");
    }
    assert_eq!(s.device.0.lock().unwrap().len(), 2);
}

/// After DNS rebinding a foreign page is "same origin" and may set any header.
#[tokio::test]
async fn open_camera_answers_only_to_local_names() {
    let mut s = start("", quick(), 32).await;
    let ask = async |s: &Server, line: &str, host: &str, agent: &str| {
        let req =
            format!("{line} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {agent}\r\nConnection: close\r\n\r\n");
        let mut c = s.open(req.as_bytes()).await;
        let mut all = Vec::new();
        c.read_to_end(&mut all).await.unwrap();
        split(&all).0
    };
    for line in ["GET /status.json", "GET /enabletorch", "GET /shot.jpg", "POST /onvif/device_service"] {
        for agent in ["x", "HomeAssistant/2026", "Mozilla/5.0"] {
            assert_eq!(ask(&s, line, "evil.example:8080", agent).await, 403, "{line} {agent}");
        }
    }
    assert!(s.device.0.lock().unwrap().is_empty());
    for host in ["10.1.2.3:8080", "[fe80::1]:8080", "cam.local:8080", "camera:8080", "camera", "Cam.Lan"] {
        assert_eq!(ask(&s, "GET /status.json", host, "HomeAssistant/2026").await, 200, "{host}");
        assert_eq!(ask(&s, "GET /enabletorch", host, "HomeAssistant/2026").await, 200, "{host}");
        // ONVIF is off here, which shows that the name was accepted.
        assert_eq!(ask(&s, "POST /onvif/device_service", host, "x").await, 404, "{host}");
    }
    assert_eq!(ask(&s, "GET /status.json", "a<b>", "x").await, 400);

    s = start_with(Config { allowed_hosts: vec!["Cam.Example.org".into()], ..Config::default() }, quick())
        .await;
    assert_eq!(ask(&s, "GET /status.json", "cam.example.org:8080", "x").await, 200);
    assert_eq!(ask(&s, "GET /status.json", "x.cam.example.org", "x").await, 403);
    // With a password the name does not matter: browsers keep it from other names.
    let s = start("s3cret", quick(), 32).await;
    assert_eq!(ask(&s, "GET /status.json", "evil.example", "x").await, 401);
}

async fn open_from(s: &Server, ip: &str, data: &str) -> TcpStream {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(SocketAddr::new(ip.parse().unwrap(), 0)).unwrap();
    let mut c = socket.connect(s.addr).await.unwrap();
    c.write_all(data.as_bytes()).await.unwrap();
    c
}

async fn answer(c: &mut TcpStream) -> u16 {
    let mut got = Vec::new();
    read_until(c, &mut got, b"\r\n\r\n").await;
    split(&got).0
}

const OPTIONS: &str = "OPTIONS rtsp://h/h264_none.sdp RTSP/1.0\r\nCSeq: 1\r\n\r\n";

#[tokio::test]
async fn strangers_cannot_use_up_the_connections() {
    let s = start("s3cret", Limits::default(), 32).await;
    // Logged in over each protocol, then quiet.
    let mut video =
        open_from(&s, "127.0.0.1", &format!("GET /video HTTP/1.1\r\nHost: x\r\n{AUTH}\r\n")).await;
    assert_eq!(answer(&mut video).await, 200);
    let get = format!("GET /status.json HTTP/1.1\r\nHost: x\r\n{AUTH}\r\n");
    let mut poll = open_from(&s, "127.0.0.1", &get).await;
    read_until(&mut poll, &mut Vec::new(), b"video_connections").await;
    let mut rtsp = open_from(
        &s,
        "127.0.0.1",
        &format!("DESCRIBE rtsp://h/jpeg_none.sdp RTSP/1.0\r\nCSeq: 1\r\n{AUTH}\r\n"),
    )
    .await;
    answer(&mut rtsp).await;

    // Same device, no password, more than all slots, several kinds.
    let mut flood = Vec::new();
    for i in 0..60 {
        let data = ["", "GET / HT", OPTIONS][i % 3];
        flood.push(open_from(&s, "127.0.0.1", data).await);
        if i % 3 == 2 {
            assert_eq!(answer(flood.last_mut().unwrap()).await, 200);
        }
    }
    for ip in ["127.0.0.1", "127.0.0.2"] {
        let mut c = open_from(&s, ip, &get).await;
        assert_eq!(answer(&mut c).await, 200, "{ip} is locked out");
    }
    // Whoever has logged in stays connected.
    poll.write_all(get.as_bytes()).await.unwrap();
    read_until(&mut poll, &mut Vec::new(), b"video_connections").await;
    rtsp.write_all(OPTIONS.as_bytes()).await.unwrap();
    read_until(&mut rtsp, &mut Vec::new(), b"RTSP/1.0 200").await;
    s.app.hub.push_jpeg(jpeg(5, 50));
    read_until(&mut video, &mut Vec::new(), &[5; 50]).await;
}

#[tokio::test]
async fn refused_logins_do_not_keep_the_connection() {
    let s = start("s3cret", Limits::default(), 32).await;
    let mut c = s.open(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut all = Vec::new();
    timeout(Duration::from_secs(2), c.read_to_end(&mut all)).await.expect("still open").unwrap();
    let (status, head, _) = split(&all);
    assert!(status == 401 && head.contains("connection: close"), "{head}");
}

#[tokio::test]
async fn open_camera_keeps_room_for_others() {
    let s = start("", Limits::default(), 32).await;
    let get = "GET /video HTTP/1.1\r\nHost: camera\r\n\r\n";
    let mut streams = Vec::new();
    // Enough for Home Assistant and a recorder on one machine.
    for i in 0..16 {
        let mut c = open_from(&s, "127.0.0.1", get).await;
        assert_eq!(answer(&mut c).await, 200, "{i}");
        streams.push(c);
    }
    assert_eq!(answer(&mut open_from(&s, "127.0.0.1", get).await).await, 503);
    assert_eq!(answer(&mut open_from(&s, "127.0.0.2", get).await).await, 200);
    // Nobody can prove who he is here, so running streams are not thrown out.
    s.app.hub.push_jpeg(jpeg(5, 50));
    for c in &mut streams {
        read_until(c, &mut Vec::new(), &[5; 50]).await;
    }
}

#[tokio::test]
async fn page_is_locked_down() {
    let s = start("s3cret", quick(), 32).await;
    let (status, head, body) = s.ask("GET /", AUTH).await;
    let html = String::from_utf8(body).unwrap();
    assert_eq!(status, 200);
    assert!(!html.contains("{{") && !html.contains("innerHTML"));
    let nonce = html.split("<script nonce=\"").nth(1).unwrap().split('"').next().unwrap();
    assert!(head.contains("default-src 'none'") && head.contains(&format!("script-src 'nonce-{nonce}'")));
    assert!(head.contains("x-content-type-options: nosniff"));
    let (_, head, body) = s.ask("HEAD /", AUTH).await;
    assert!(body.is_empty() && head.contains("content-length:"));
}

#[tokio::test]
async fn snapshots_are_fresh() {
    let s = start("s3cret", quick(), 32).await;
    s.app.hub.push_jpeg(jpeg(1, 100));
    assert_eq!(s.status("GET /shot.jpg", AUTH).await, 503); // only an old picture
    let hub = s.app.hub.clone();
    let source = tokio::spawn(async move {
        let mut demand = hub.demand();
        demand.wait_for(|d| d.jpeg > 0).await.unwrap();
        hub.push_jpeg(jpeg(2, 100));
    });
    let (status, head, body) = s.ask("GET /photo.jpg?x=1", AUTH).await;
    source.await.unwrap();
    assert_eq!((status, body), (200, vec![2; 100]));
    assert!(head.contains("image/jpeg") && head.contains("content-length: 100"));
    assert_eq!(s.app.hub.demand().borrow().jpeg, 0);
}

#[tokio::test]
async fn mjpeg_parts_and_newest_frame() {
    let s = start("s3cret", quick(), 32).await;
    let mut c = s.open(format!("GET /video HTTP/1.0\r\n{AUTH}\r\n").as_bytes()).await;
    let mut got = Vec::new();
    read_until(&mut c, &mut got, b"--ipcamframe\r\n").await;
    let head = String::from_utf8_lossy(&got).to_ascii_lowercase();
    assert!(head.contains("content-type: multipart/x-mixed-replace; boundary=ipcamframe"), "{head}");
    assert_eq!(s.app.hub.demand().borrow().jpeg, 1);
    // Pushed without a pause: only the newest may be sent.
    for n in 1..=9 {
        s.app.hub.push_jpeg(jpeg(n, 50));
    }
    got.clear();
    read_until(&mut c, &mut got, b"\r\n--ipcamframe\r\n").await;
    let want = "Content-Type: image/jpeg\r\nContent-Length: 50\r\nX-Timestamp: 1.500009\r\n\r\n";
    let want = [want.as_bytes(), &[9; 50], b"\r\n--ipcamframe\r\n"].concat();
    assert_eq!(got, want);
    drop(c);
    // Noticed without any new frame.
    let demand = s.app.hub.demand();
    eventually("demand stays after disconnect", || demand.borrow().jpeg == 0).await;
}

#[tokio::test]
async fn audio_streams() {
    let s = start("s3cret", quick(), 32).await;
    assert_eq!(s.status("GET /audio.wav", AUTH).await, 404);
    assert_eq!(s.status("GET /audio.aac", AUTH).await, 404);
    let format = AudioFormat { sample_rate: 16000, channels: 1 };
    s.app.hub.set_audio_format(Some(format));

    let mut c = s.open(format!("GET /audio.wav HTTP/1.0\r\n{AUTH}\r\n").as_bytes()).await;
    let mut got = Vec::new();
    read_until(&mut c, &mut got, &crate::audio::wav_header(format)).await;
    s.app.hub.push_pcm(PcmChunk { data: vec![7; 64].into(), pts_us: 0 });
    read_until(&mut c, &mut got, &[7; 64]).await;

    let mut a = s.open(format!("GET /audio.aac HTTP/1.0\r\n{AUTH}\r\n").as_bytes()).await;
    let demand = s.app.hub.demand();
    eventually("no AAC demand", || demand.borrow().aac == 1).await;
    s.app.hub.push_aac(AacFrame { data: vec![9; 32].into(), pts_us: 0 });
    let want = [&crate::audio::adts_header(format, 32).unwrap()[..], &[9; 32]].concat();
    read_until(&mut a, &mut Vec::new(), &want).await;

    // Microphone gone: the streams end.
    s.app.hub.set_audio_format(None);
    s.app.hub.push_pcm(PcmChunk { data: vec![8; 64].into(), pts_us: 0 });
    let mut rest = Vec::new();
    timeout(Duration::from_secs(2), c.read_to_end(&mut rest)).await.unwrap().unwrap();
    assert!(rest.is_empty());
}

#[tokio::test]
async fn recordings_can_be_fetched_and_deleted() {
    let s = start("s3cret", quick(), 32).await;
    let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    std::fs::write(s.dir.join("ipcam_20260102T030405Z.mp4"), &data).unwrap();
    std::fs::write(s.dir.join("../ipcam-secret.mp4"), b"secret").unwrap();
    let list = s.json("/recordings.json").await;
    assert_eq!(
        (list[0]["name"].as_str(), list[0]["bytes"].as_u64()),
        (Some("ipcam_20260102T030405Z.mp4"), Some(200_000))
    );

    let (status, head, body) = s.ask("GET /recordings/ipcam_20260102T030405Z.mp4", AUTH).await;
    assert!(status == 200 && body == data && head.contains("content-type: video/mp4"));
    let (status, head, body) = s
        .ask("GET /recordings/ipcam_20260102T030405Z.mp4", &format!("{AUTH}Range: bytes=100000-100009\r\n"))
        .await;
    assert!(status == 206 && body == data[100_000..100_010]);
    assert!(
        head.contains("content-range: bytes 100000-100009/200000") && head.contains("content-length: 10")
    );
    let (status, head, _) =
        s.ask("GET /recordings/ipcam_20260102T030405Z.mp4", &format!("{AUTH}Range: bytes=200000-\r\n")).await;
    assert!(status == 416 && head.contains("content-range: bytes */200000"));

    for bad in ["../ipcam-secret.mp4", "..%2fipcam-secret.mp4", "%2e%2e%2fipcam-secret.mp4", "", "none.mp4"] {
        assert_eq!(s.status(&format!("GET /recordings/{bad}"), AUTH).await, 404, "{bad}");
        let status = s.status(&format!("POST /recordings/{bad}/delete"), AUTH).await;
        assert!(status == 404 || status == 400, "{bad}");
    }
    assert_eq!(s.status("POST /recordings/ipcam_20260102T030405Z.mp4/delete", AUTH).await, 200);
    assert!(!s.dir.join("ipcam_20260102T030405Z.mp4").exists());
    let _ = std::fs::remove_file(s.dir.join("../ipcam-secret.mp4"));
}

#[test]
fn sniffing() {
    for (data, want) in [
        (&b"OPTIONS rtsp://h/ RTSP/1.0\r\n"[..], Some(true)),
        (b"DESCRIBE RTSP:", Some(true)),
        (b"OPTIONS * RTSP/1.0\r\n", Some(true)),
        (b"OPTIONS * RTSP/1.", None),
        (b"GET /?u=rtsp://x HTTP/1.1\r\n", Some(false)),
        (b"GET /RTSP/1.0 HTTP/1.1\r\n", Some(false)),
        (b"GET", None),
        (b"\x16\x03\x01", Some(false)),
        (b"\r\n", Some(false)),
    ] {
        assert_eq!(sniff(data), want, "{}", String::from_utf8_lossy(data));
    }
}

#[tokio::test]
async fn rtsp_shares_the_port() {
    let s = start("s3cret", quick(), 32).await;
    let mut c = s.open(b"OPTIONS rt").await;
    sleep(Duration::from_millis(50)).await;
    c.write_all(b"sp://h/h264_aac.sdp RTSP/1.0\r\nCSeq: 1\r\n\r\n").await.unwrap();
    read_until(&mut c, &mut Vec::new(), b"RTSP/1.0 200").await;
}

#[tokio::test]
async fn bad_input_and_slow_clients() {
    let s = start("s3cret", quick(), 4).await;
    // Garbage gets an error or a closed connection, soon.
    let long = [b"GET /".to_vec(), vec![b'a'; 100_000]].concat();
    let headers = format!("GET / HTTP/1.1\r\nHost: x\r\n{}", "X: y\r\n".repeat(20_000));
    for junk in
        [&b"\x16\x03\x01\x02\x00garbage"[..], b"\0\0\0\0", b"GARBAGE\r\n\r\n", &long, headers.as_bytes()]
    {
        let mut c = TcpStream::connect(s.addr).await.unwrap();
        let _ = c.write_all(junk).await;
        let mut all = Vec::new();
        let _ = timeout(Duration::from_secs(3), c.read_to_end(&mut all)).await.expect("still open");
        assert!(all.is_empty() || all.starts_with(b"HTTP/1.1 4"), "{}", String::from_utf8_lossy(&all));
    }
    // Clients that never finish a request, or stay idle after one, are let go.
    let mut slow = Vec::new();
    for start in ["", "GET", "GET / HTTP/1.1\r\nHo", "GET /status.json HTTP/1.1\r\nHost: x\r\n\r\n"] {
        slow.push(s.open(start.as_bytes()).await);
    }
    sleep(Duration::from_millis(100)).await;
    assert_eq!(s.status("GET /", "").await, 401);
    for mut c in slow {
        let mut all = Vec::new();
        let _ = timeout(Duration::from_secs(3), c.read_to_end(&mut all)).await.expect("still open");
    }
    assert_eq!(s.status("GET /", AUTH).await, 200);
}

#[tokio::test]
async fn client_that_stops_reading_is_dropped() {
    let s = start("s3cret", quick(), 32).await;
    let c = s.open(format!("GET /video HTTP/1.1\r\nHost: x\r\n{AUTH}\r\n").as_bytes()).await;
    let demand = s.app.hub.demand();
    eventually("not subscribed", || demand.borrow().jpeg == 1).await;
    let mut gone = false;
    for n in 0..300u32 {
        s.app.hub.push_jpeg(jpeg(n as u8, 200_000));
        sleep(Duration::from_millis(10)).await;
        gone = demand.borrow().jpeg == 0;
        if gone {
            break;
        }
    }
    assert!(gone, "stalled client kept its stream");
    drop(c);
}

#[tokio::test]
async fn shutdown_ends_streams() {
    let mut s = start("s3cret", quick(), 32).await;
    let mut video = s.open(format!("GET /video HTTP/1.1\r\nHost: x\r\n{AUTH}\r\n").as_bytes()).await;
    let _idle = s.open(b"").await;
    let mut got = Vec::new();
    read_until(&mut video, &mut got, b"--ipcamframe").await;
    s.stop.send(true).unwrap();
    timeout(Duration::from_secs(1), &mut s.task).await.expect("still serving").unwrap().unwrap();
    timeout(Duration::from_secs(1), video.read_to_end(&mut got)).await.unwrap().unwrap();
    assert!(got.ends_with(b"0\r\n\r\n"), "stream was cut instead of ended");
    assert!(TcpStream::connect(s.addr).await.is_err());

    // A dropped sender counts as shutdown.
    let mut s = start("", quick(), 32).await;
    s.stop = watch::channel(false).0;
    timeout(Duration::from_secs(1), &mut s.task).await.expect("still serving").unwrap().unwrap();
}

#[tokio::test]
async fn onvif_needs_no_http_login() {
    let mut s = start("s3cret", quick(), 32).await;
    // Off in this configuration.
    assert_eq!(s.status("POST /onvif/device_service", "Content-Length: 0\r\n").await, 404);
    let mut config = s.app.config.clone();
    config.onvif = true;
    let app = Arc::new(App {
        config,
        hub: s.app.hub.clone(),
        state: s.app.state.clone(),
        device: s.device.clone(),
        recorder: s.app.recorder.clone(),
        onvif: crate::onvif::Onvif::new(),
        tls: None,
        logins: Default::default(),
    });
    // Without discovery, which would need the fixed UDP port.
    let ctx = Arc::new(Ctx { app, limits: quick(), changes: Mutex::new(()), shutdown: s.stop.subscribe() });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    s.addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            tokio::spawn(connection(ctx.clone(), stream, peer));
        }
    });
    let soap = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetSystemDateAndTime xmlns="http://www.onvif.org/ver10/device/wsdl"/></s:Body></s:Envelope>"#;
    let req = format!(
        "POST /onvif/device_service HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{soap}",
        s.addr,
        soap.len()
    );
    let mut c = s.open(req.as_bytes()).await;
    let mut all = Vec::new();
    c.read_to_end(&mut all).await.unwrap();
    let (status, head, _) = split(&all);
    assert!(status == 200 && head.contains("application/soap+xml"), "{head}");

    assert_eq!(s.status("GET /onvif/device_service", "").await, 405);
    assert_eq!(s.status("POST /onvif/device_service", "Origin: http://evil.example\r\n").await, 403);
    assert_eq!(s.status("POST /onvif/device_service", "Content-Length: 70000\r\n").await, 413);
    assert_eq!(s.status("POST /onvif/device_service", "Content-Length: 10\r\n").await, 408);
}

#[cfg(feature = "tls")]
mod encrypted {
    use super::*;
    use crate::tls::{ITERATIONS, Tls};
    use ring::{digest, hmac, pbkdf2};
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use tokio_rustls::{TlsConnector, client::TlsStream};

    /// Accepts any certificate, like a client that looks at it afterwards.
    #[derive(Debug)]
    struct Anyone;
    impl ServerCertVerifier for Anyone {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ECDSA_NISTP256_SHA256]
        }
    }

    async fn connect(addr: SocketAddr) -> TlsStream<TcpStream> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anyone))
            .with_no_client_auth();
        let tcp = TcpStream::connect(addr).await.unwrap();
        let name = ServerName::try_from("camera").unwrap();
        TlsConnector::from(Arc::new(config)).connect(name, tcp).await.unwrap()
    }

    async fn ask(addr: SocketAddr, request: &str) -> (u16, String, Vec<u8>) {
        let mut s = connect(addr).await;
        s.write_all(request.as_bytes()).await.unwrap();
        let mut all = Vec::new();
        // A missing goodbye is an error here, but the answer is complete.
        let _ = timeout(Duration::from_secs(60), s.read_to_end(&mut all)).await.expect("no answer");
        split(&all)
    }

    fn get(path: &str, extra: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{extra}\r\n")
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("ipcam-tls-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Self(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(dir: &Dir, only: bool) -> Config {
        Config {
            username: "admin".into(),
            password: "s3cret".into(),
            tls_dir: Some(dir.0.clone()),
            tls_only: only,
            ..Config::default()
        }
    }

    #[tokio::test]
    async fn one_port_serves_both() {
        let dir = Dir::new("both");
        let s = start_with(config(&dir, false), Limits::default()).await;
        assert_eq!(ask(s.addr, &get("/status.json", AUTH)).await.0, 200);
        assert_eq!(ask(s.addr, &get("/status.json", "")).await.0, 401);
        assert_eq!(s.status("GET /status.json", AUTH).await, 200);
        // Only over an encrypted connection does it mean anything.
        assert_eq!(s.status("GET /identity?nonce=00", AUTH).await, 404);

        let mut c = connect(s.addr).await;
        // In two parts, so that telling the protocols apart has to wait.
        c.write_all(b"OPTIONS rt").await.unwrap();
        c.flush().await.unwrap();
        sleep(Duration::from_millis(50)).await;
        c.write_all(b"sp://camera/ RTSP/1.0\r\nCSeq: 1\r\n\r\n").await.unwrap();
        let mut buf = [0; 64];
        let n = c.read(&mut buf).await.unwrap();
        assert!(buf[..n].starts_with(b"RTSP/1.0 200"));
    }

    #[tokio::test]
    async fn encrypted_only_refuses_the_rest() {
        let dir = Dir::new("only");
        let mut config = config(&dir, true);
        config.onvif = true;
        assert!(!config.onvif_enabled());
        let s = start_with(config, Limits::default()).await;
        assert_eq!(ask(s.addr, &get("/status.json", AUTH)).await.0, 200);
        for path in ["/status.json", "/", "/video", "/shot.jpg"] {
            let (status, _, body) = s.ask(&format!("GET {path}"), AUTH).await;
            assert_eq!(status, 403, "{path}");
            assert!(body.starts_with(b"This camera accepts encrypted"));
        }
        let mut c = s.open(b"DESCRIBE rtsp://camera/h264_none.sdp RTSP/1.0\r\nCSeq: 1\r\n\r\n").await;
        let mut all = Vec::new();
        let _ = timeout(Duration::from_secs(5), c.read_to_end(&mut all)).await.expect("still open");
        assert!(all.is_empty());
    }

    /// Media over UDP would leave the encrypted connection.
    #[tokio::test]
    async fn no_udp_from_an_encrypted_connection() {
        let dir = Dir::new("udp");
        let s = start_with(config(&dir, false), Limits::default()).await;
        s.app.hub.set_h264_params(crate::media::H264Params {
            sps: vec![0x67, 0x42, 0xc0, 0x1e, 1].into(),
            pps: vec![0x68, 1].into(),
            width: 64,
            height: 64,
        });
        let base = "rtsp://camera/h264_none.sdp";
        for (transport, want) in [
            ("RTP/AVP;unicast;client_port=5000-5001", "RTSP/1.0 461"),
            ("RTP/AVP/TCP;unicast;interleaved=0-1", "RTSP/1.0 200"),
        ] {
            let mut c = connect(s.addr).await;
            let mut buf = [0; 4096];
            let mut answers = Vec::new();
            for (method, url, extra) in [
                ("DESCRIBE", base.to_owned(), String::new()),
                ("SETUP", format!("{base}/trackID=0"), format!("Transport: {transport}\r\n")),
            ] {
                let r = format!("{method} {url} RTSP/1.0\r\nCSeq: 1\r\n{AUTH}{extra}\r\n");
                c.write_all(r.as_bytes()).await.unwrap();
                let n = timeout(Duration::from_secs(8), c.read(&mut buf)).await.unwrap().unwrap();
                answers.push(String::from_utf8_lossy(&buf[..n]).into_owned());
            }
            assert!(answers[0].starts_with("RTSP/1.0 200"), "{answers:?}");
            assert!(answers[1].starts_with(want), "{answers:?}");
        }
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// What a client does, with nothing taken from the server's own code.
    fn proves(answer: &serde_json::Value, login: &str, nonce: &[u8], cert: &[u8]) -> bool {
        assert_eq!(answer["iterations"], ITERATIONS);
        let mut key = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ITERATIONS.try_into().unwrap(),
            &unhex(answer["salt"].as_str().unwrap()),
            login.as_bytes(),
            &mut key,
        );
        let mut said = b"open-ipcam identity v1\0".to_vec();
        said.extend_from_slice(nonce);
        said.extend_from_slice(digest::digest(&digest::SHA256, cert).as_ref());
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
        hmac::verify(&key, &said, &unhex(answer["proof"].as_str().unwrap())).is_ok()
    }

    #[tokio::test]
    async fn the_password_vouches_for_the_certificate() {
        let (real, middle) = (Dir::new("real"), Dir::new("middle"));
        let s = start_with(config(&real, true), Limits::default()).await;
        let nonce = [0xA5; 32];
        let cert = connect(s.addr).await.get_ref().1.peer_certificates().unwrap()[0].to_vec();
        // No login needed or wanted at this point.
        let (status, _, body) = ask(s.addr, &get(&format!("/identity?nonce={}", "a5".repeat(32)), "")).await;
        assert_eq!(status, 200);
        let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(proves(&answer, "admin:s3cret", &nonce, &cert));
        assert!(!proves(&answer, "admin:other", &nonce, &cert));
        assert!(!proves(&answer, "admin:s3cret", &[0; 32], &cert), "an old answer must not do");

        // Someone in between passes the question on, but has another certificate.
        let other = start_with(config(&middle, true), Limits::default()).await;
        let theirs = connect(other.addr).await.get_ref().1.peer_certificates().unwrap()[0].to_vec();
        assert_ne!(cert, theirs);
        assert!(!proves(&answer, "admin:s3cret", &nonce, &theirs));

        for bad in ["", "?nonce=", "?nonce=zz", &format!("?nonce={}", "é".repeat(32))] {
            assert_eq!(ask(s.addr, &get(&format!("/identity{bad}"), "")).await.0, 400, "{bad}");
        }
    }

    #[test]
    fn the_certificate_stays() {
        let dir = Dir::new("stays");
        let c = config(&dir, true);
        let first = Tls::load(&c).unwrap().unwrap().fingerprint();
        assert_eq!(first.len(), 95);
        assert_eq!(Tls::load(&c).unwrap().unwrap().fingerprint(), first);
        let file = dir.0.join("identity.pem");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Not replaced silently: it may be one the user put there.
        std::fs::write(&file, "nonsense").unwrap();
        assert!(Tls::load(&c).is_err());
    }
}
