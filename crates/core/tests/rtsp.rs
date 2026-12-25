//! RTSP against real clients (skipped without ffmpeg) and a hand-written one.
use ipcam_core::{Command, Config, Device, Hub, State, onvif::Onvif, record::Recorder, server::App};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[path = "../examples/common/clip.rs"]
mod clip;
use clip::Has;

#[derive(Default)]
struct Keyframes(AtomicU32);
impl Device for Keyframes {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        assert_eq!(*cmd, Command::RequestKeyframe);
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct Server {
    addr: SocketAddr,
    hub: Arc<Hub>,
    device: Arc<Keyframes>,
    /// The server stops when this is dropped.
    _running: tokio::sync::watch::Sender<bool>,
}

async fn start(password: &str) -> Server {
    let username = if password.is_empty() { "" } else { "cam" };
    let config = Config { username: username.into(), password: password.into(), ..Default::default() };
    let (hub, state, device) =
        (Arc::new(Hub::new()), Arc::new(State::default()), Arc::<Keyframes>::default());
    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    let app = Arc::new(App {
        config,
        hub: hub.clone(),
        state,
        device: device.clone(),
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (running, shutdown) = tokio::sync::watch::channel(false);
    tokio::spawn(ipcam_core::server::serve(app, listener, shutdown));
    Server { addr, hub, device, _running: running }
}

/// A server playing the clip, or `None` when ffmpeg is missing.
async fn start_clip(name: &str, password: &str, has: Has) -> Option<Server> {
    if !clip::have_ffmpeg() {
        eprintln!("skipped: ffmpeg not found");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("open-ipcam-rtsp-{}-{name}", std::process::id()));
    let clip = clip::make(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    let server = start(password).await;
    tokio::spawn(clip::play(clip, server.hub.clone(), has));
    Some(server)
}

async fn run(program: &str, args: &[&str]) -> (bool, String, String) {
    let (program, args) = (program.to_string(), args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    let work = tokio::task::spawn_blocking(move || std::process::Command::new(program).args(args).output());
    let out =
        tokio::time::timeout(Duration::from_secs(60), work).await.expect("client hangs").unwrap().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.success(), text(&out.stdout), text(&out.stderr))
}

async fn codecs(transport: &str, url: &str) -> String {
    let show =
        ["-v", "error", "-show_entries", "stream=codec_name,width,sample_rate,channels", "-of", "csv=p=0"];
    let (ok, out, err) = run("ffprobe", &[&["-rtsp_transport", transport][..], &show, &[url]].concat()).await;
    assert!(ok && err.is_empty(), "{url} {transport}: {err}");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decodes two seconds; any complaint by a decoder or the RTP layer fails.
async fn decodes(transport: &str, url: &str) {
    let args =
        ["-v", "warning", "-xerror", "-rtsp_transport", transport, "-i", url, "-t", "2", "-f", "null", "-"];
    let (ok, _, err) = run("ffmpeg", &args).await;
    // The deprecated pixel format note appears for every full-range JPEG.
    let bad: Vec<_> = err.lines().filter(|l| !l.contains("deprecated pixel format")).collect();
    assert!(ok && bad.is_empty(), "{url} {transport}: {err}");
}

const ALL: Has = Has { h264: true, aac: true, microphone: true };

#[tokio::test(flavor = "multi_thread")]
async fn every_stream_plays_over_tcp_and_udp() {
    let Some(s) = start_clip("all", "s3cret", ALL).await else { return };
    for transport in ["tcp", "udp"] {
        for (name, want) in [
            ("h264_aac.sdp", "h264,640 aac,48000,2"),
            ("h264_opus.sdp", "h264,640 aac,48000,2"),
            ("h264_none.sdp/", "h264,640"),
            ("h264_pcm.sdp", "h264,640 pcm_s16be,48000,2"),
            ("h264_ulaw.sdp?x=1", "h264,640 pcm_mulaw,8000,1"),
            ("jpeg_alaw.sdp", "mjpeg,640 pcm_alaw,8000,1"),
            ("jpeg_none.sdp", "mjpeg,640"),
        ] {
            let url = format!("rtsp://cam:s3cret@{}/{name}", s.addr);
            assert_eq!(codecs(transport, &url).await, want, "{name} {transport}");
            decodes(transport, &url).await;
        }
    }
    assert!(s.device.0.load(Ordering::Relaxed) > 0, "keyframes are requested");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*s.hub.demand().borrow(), Default::default(), "all subscriptions are released");
}

#[tokio::test(flavor = "multi_thread")]
async fn audio_and_video_are_in_sync() {
    let Some(s) = start_clip("sync", "", ALL).await else { return };
    let url = format!("rtsp://{}/h264_aac.sdp", s.addr);
    let args = ["-v", "error", "-rtsp_transport", "tcp", "-show_entries", "packet=stream_index,pts_time"];
    let (ok, out, err) =
        run("ffprobe", &[&args[..], &["-read_intervals", "%+7", "-of", "csv=p=0", &url]].concat()).await;
    assert!(ok && err.is_empty(), "{err}");
    // Packets arrive as they are captured, so neighbours have nearly equal
    // times. Seven seconds include a sender report in mid-stream.
    let mut last = [None::<f64>; 2];
    for line in out.lines() {
        let mut f = line.split(',');
        let (Some(Ok(i)), Some(Ok(t))) = (f.next().map(str::parse::<usize>), f.next().map(str::parse::<f64>))
        else {
            continue;
        };
        assert!(last[i].is_none_or(|l| t > l), "time runs backwards: {line}");
        last[i] = Some(t);
        if let [Some(v), Some(a)] = last {
            assert!((v - a).abs() < 0.12, "video at {v}, audio at {a}");
        }
    }
    assert!(last[0].is_some_and(|t| t > 5.0) && last[1].is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_password_is_refused() {
    let Some(s) = start_clip("auth", "s3cret", ALL).await else { return };
    for login in ["cam:wrong@", "x:s3cret@", ""] {
        let url = format!("rtsp://{login}{}/h264_aac.sdp", s.addr);
        let (ok, _, err) = run("ffprobe", &["-v", "error", "-rtsp_transport", "tcp", &url]).await;
        assert!(!ok && err.contains("401"), "{err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn poorer_sources() {
    let has = Has { h264: false, aac: false, microphone: true };
    let Some(s) = start_clip("jpeg-only", "", has).await else { return };
    // No H.264 and no AAC encoder: both fall back, within HA's 5 s read timeout.
    let url = format!("rtsp://{}/h264_aac.sdp", s.addr);
    let t = std::time::Instant::now();
    let mut c = Client::connect(s.addr).await;
    let (status, sdp) = c.request("DESCRIBE", &url, "").await;
    assert!(status == 200 && sdp.contains("JPEG/90000") && t.elapsed() < Duration::from_millis(4900));
    assert_eq!(codecs("tcp", &url).await, "mjpeg,640 pcm_mulaw,8000,1");
    decodes("tcp", &url).await;

    let Some(s) = start_clip("mute", "", Has { microphone: false, ..ALL }).await else { return };
    assert_eq!(codecs("udp", &format!("rtsp://{}/h264_aac.sdp", s.addr)).await, "h264,640");
}

/// Minimal client for what ffmpeg never does.
struct Client {
    stream: TcpStream,
    cseq: u32,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        Self { stream: TcpStream::connect(addr).await.unwrap(), cseq: 0 }
    }
    async fn request(&mut self, method: &str, uri: &str, headers: &str) -> (u16, String) {
        self.cseq += 1;
        let req = format!("{method} {uri} RTSP/1.0\r\nCSeq: {}\r\n{headers}\r\n", self.cseq);
        self.stream.write_all(req.as_bytes()).await.unwrap();
        self.reply().await
    }
    /// Skips interleaved media, then reads one reply.
    async fn reply(&mut self) -> (u16, String) {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let b = self.stream.read_u8().await.unwrap();
            if head.is_empty() && b == b'$' {
                self.stream.read_u8().await.unwrap();
                let mut skip = vec![0; self.stream.read_u16().await.unwrap() as usize];
                self.stream.read_exact(&mut skip).await.unwrap();
                continue;
            }
            head.push(b);
        }
        let mut text = String::from_utf8(head).unwrap();
        let len =
            text.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |l| l.parse().unwrap());
        let mut body = vec![0; len];
        self.stream.read_exact(&mut body).await.unwrap();
        text.push_str(std::str::from_utf8(&body).unwrap());
        (text.split(' ').nth(1).unwrap().parse().unwrap(), text)
    }
}

fn header<'a>(reply: &'a str, name: &str) -> &'a str {
    reply.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": ")).unwrap_or("")
}

fn give_params(hub: &Hub) {
    hub.set_h264_params(ipcam_core::media::H264Params {
        sps: vec![0x67, 0x42, 0xc0, 0x1e, 1].into(),
        pps: vec![0x68, 1].into(),
        width: 64,
        height: 64,
    });
}

#[tokio::test]
async fn session_life() {
    let s = start("").await;
    give_params(&s.hub);
    let url = format!("rtsp://{}/h264_none.sdp", s.addr);
    let track = format!("{url}/trackID=0");
    let mut c = Client::connect(s.addr).await;
    let tcp = "Transport: RTP/AVP/TCP;unicast;interleaved=4-5\r\n";
    assert!(c.request("OPTIONS", "*", "").await.1.contains("Public: OPTIONS, DESCRIBE"));
    assert_eq!(c.request("PLAY", &url, "").await.0, 455);
    assert_eq!(c.request("DESCRIBE", &url.replace("h264", "h266"), "").await.0, 404);
    assert_eq!(c.request("SETUP", &track, "Transport: RTP/AVP;multicast\r\n").await.0, 461);
    assert_eq!(c.request("SETUP", &format!("{url}/trackID=1"), tcp).await.0, 404);
    assert_eq!(c.request("SETUP", &format!("{url}/trackID=7"), tcp).await.0, 404);
    let (status, r) = c.request("SETUP", &track, tcp).await;
    assert_eq!(status, 200);
    assert!(header(&r, "Transport").contains("interleaved=4-5"));
    let session = format!("Session: {}\r\n", header(&r, "Session"));
    assert_eq!(c.request("PLAY", &url, "Session: 123\r\n").await.0, 454);
    assert_eq!(c.request("PLAY", &url, &session).await.0, 200);
    assert_eq!(s.device.0.load(Ordering::Relaxed), 1);

    // Nothing before the first keyframe; then a report, the parameters, the picture.
    let frame = |keyframe, pts_us| ipcam_core::media::H264Frame {
        nals: vec![vec![if keyframe { 0x65 } else { 0x41 }, 9].into()],
        keyframe,
        pts_us,
    };
    s.hub.push_h264(frame(false, 0));
    s.hub.push_h264(frame(true, 40_000));
    let mut kinds = Vec::new();
    for _ in 0..3 {
        let mut head = [0; 4];
        c.stream.read_exact(&mut head).await.unwrap();
        let mut p = vec![0; u16::from_be_bytes([head[2], head[3]]) as usize];
        c.stream.read_exact(&mut p).await.unwrap();
        kinds.push((head[1], if head[1] == 5 { p[1] } else { p[12] }));
    }
    assert_eq!(kinds, [(5, 200), (4, 0x78), (4, 0x65)]);

    // A receiver report, then a keepalive.
    c.stream.write_all(b"$\x05\x00\x04abcd").await.unwrap();
    assert_eq!(c.request("GET_PARAMETER", &url, &session).await.0, 200);
    assert_eq!(c.request("SETUP", &track, tcp).await.0, 455);
    assert_eq!(c.request("PAUSE", &url, &session).await.0, 200);
    assert_eq!(c.request("PLAY", &url, &session).await.0, 200);
    assert_eq!(c.request("RECORD", &url, &session).await.0, 405);
    assert_eq!(c.request("FOO", &url, &session).await.0, 501);
    assert_eq!(c.request("TEARDOWN", &url, &session).await.0, 200);
    assert_eq!(s.hub.demand().borrow().h264, 0);
    assert_eq!(c.request("TEARDOWN", &url, &session).await.0, 454);
}

#[tokio::test]
async fn slow_client_resumes_at_a_keyframe() {
    let s = start("").await;
    give_params(&s.hub);
    let url = format!("rtsp://{}/h264_none.sdp", s.addr);
    let mut c = Client::connect(s.addr).await;
    assert_eq!(c.request("SETUP", &url, "Transport: RTP/AVP/TCP;unicast\r\n").await.0, 200);
    assert_eq!(c.request("PLAY", &url, "").await.0, 200);
    let frame = |n: u32| ipcam_core::media::H264Frame {
        nals: vec![
            [&[if n.is_multiple_of(200) { 0x65 } else { 0x41 }][..], &n.to_be_bytes()].concat().into(),
        ],
        keyframe: n.is_multiple_of(200),
        pts_us: n as u64 * 40_000,
    };
    // The single-threaded runtime cannot run the connection in between, so 380
    // frames in one go overflow the hub's buffer.
    (0..380).for_each(|n| s.hub.push_h264(frame(n)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    (380..405).for_each(|n| s.hub.push_h264(frame(n)));
    let mut first = None;
    while first.is_none() {
        let mut head = [0; 4];
        c.stream.read_exact(&mut head).await.unwrap();
        let mut p = vec![0; u16::from_be_bytes([head[2], head[3]]) as usize];
        c.stream.read_exact(&mut p).await.unwrap();
        if head[1] == 0 && p[12] & 0x1f != 24 {
            first = Some(u32::from_be_bytes(p[13..17].try_into().unwrap()));
        }
    }
    assert_eq!(first, Some(400));
}

#[tokio::test]
async fn udp_goes_to_the_peer_only() {
    let s = start("").await;
    give_params(&s.hub);
    let url = format!("rtsp://{}/h264_none.sdp", s.addr);
    let mine = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = mine.local_addr().unwrap().port();
    let mut c = Client::connect(s.addr).await;
    let t = format!("Transport: RTP/AVP;unicast;destination=192.0.2.7;client_port={port}-{}\r\n", port ^ 1);
    let (status, r) = c.request("SETUP", &url, &t).await;
    assert_eq!(status, 200);
    assert!(!r.contains("192.0.2.7"));
    let ports = header(&r, "Transport").split("server_port=").nth(1).unwrap().split(';').next().unwrap();
    let (a, b) = ports.split_once('-').unwrap();
    let (a, b): (u16, u16) = (a.parse().unwrap(), b.parse().unwrap());
    assert!(a % 2 == 0 && b == a + 1);
    assert_eq!(c.request("PLAY", &url, "").await.0, 200);
    s.hub.push_h264(ipcam_core::media::H264Frame {
        nals: vec![vec![0x65, 1].into()],
        keyframe: true,
        pts_us: 0,
    });
    let mut buf = [0; 2000];
    let got = tokio::time::timeout(Duration::from_secs(5), mine.recv_from(&mut buf)).await.unwrap().unwrap();
    assert_eq!(got.1.port(), a);
}

#[tokio::test]
async fn hostile_connections() {
    let s = start("s3cret").await;
    let url = format!("rtsp://{}/h264_aac.sdp", s.addr);
    // Sign-in is required for all but OPTIONS, and guessing ends the connection.
    let mut c = Client::connect(s.addr).await;
    assert_eq!(c.request("OPTIONS", &url, "").await.0, 200);
    for m in ["DESCRIBE", "SETUP", "PLAY", "PAUSE", "GET_PARAMETER", "SET_PARAMETER", "TEARDOWN", "FOO"] {
        let (status, r) = c.request(m, &url, "").await;
        assert!(status == 401 && r.contains("Digest realm") && r.contains("Basic realm"));
    }
    for _ in 0..5 {
        assert_eq!(c.request("DESCRIBE", &url, "Authorization: Basic eDp5\r\n").await.0, 401);
    }
    assert_eq!(c.stream.read(&mut [0; 10]).await.unwrap(), 0);

    // Each starts like RTSP, or the shared port would treat it as HTTP.
    let endless = [&b"PLAY rtsp://h/ RTSP/1.0\r\nX: "[..], &[b'A'; 9000]].concat();
    for (junk, status) in [
        (&endless[..], "400"),
        (b"PLAY rtsp://h/ RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 4294967295\r\n\r\n", "413"),
        (b"PLAY rtsp://h/ RTSP/1.0\r\n\x00\x01\r\n\r\n", "400"),
    ] {
        let mut c = Client::connect(s.addr).await;
        c.stream.write_all(junk).await.unwrap();
        let mut got = Vec::new();
        // A reset is fine too: the server closes with input unread.
        let _ = c.stream.read_to_end(&mut got).await;
        assert!(got.is_empty() || got.starts_with(format!("RTSP/1.0 {status}").as_bytes()));
    }
}

/// Sets up and starts an interleaved session.
async fn play_tcp(s: &Server) -> Client {
    give_params(&s.hub);
    let url = format!("rtsp://{}/h264_none.sdp", s.addr);
    let mut c = Client::connect(s.addr).await;
    assert_eq!(c.request("SETUP", &url, "Transport: RTP/AVP/TCP;unicast\r\n").await.0, 200);
    assert_eq!(c.request("PLAY", &url, "").await.0, 200);
    c
}

fn keyframe() -> ipcam_core::media::H264Frame {
    ipcam_core::media::H264Frame { nals: vec![vec![0x65, 1].into()], keyframe: true, pts_us: 0 }
}

#[tokio::test]
async fn silent_client_without_media_is_dropped() {
    // Also after a pause, when media was written before but is not any more.
    for paused_before in [false, true] {
        let s = start("").await;
        let mut c = play_tcp(&s).await;
        if paused_before {
            s.hub.push_h264(keyframe());
            assert_eq!(c.stream.read_u8().await.unwrap(), b'$');
            c.stream.read_exact(&mut [0; 3]).await.unwrap();
            // Swallow the rest: a report, the parameters and the picture.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = c.stream.try_read(&mut [0; 4096]);
            assert_eq!(c.request("PAUSE", "*", "").await.0, 200);
            assert_eq!(c.request("PLAY", "*", "").await.0, 200);
        }
        assert_eq!(s.hub.demand().borrow().h264, 1);
        tokio::time::pause();
        let end = tokio::time::timeout(Duration::from_secs(120), c.stream.read(&mut [0; 10])).await;
        assert_eq!(end.expect("holds its slot for ever").unwrap(), 0);
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(s.hub.demand().borrow().h264, 0);
    }
}

#[tokio::test]
async fn silent_client_with_media_is_kept() {
    let s = start("").await;
    let mut c = play_tcp(&s).await;
    s.hub.push_h264(keyframe());
    assert_eq!(c.stream.peek(&mut [0]).await.unwrap(), 1);
    tokio::time::pause();
    // Reports keep going out, and the client never says anything.
    let quiet = async {
        loop {
            assert_ne!(c.stream.read(&mut [0; 4096]).await.unwrap(), 0, "dropped");
        }
    };
    assert!(tokio::time::timeout(Duration::from_secs(300), quiet).await.is_err());
    assert_eq!(s.hub.demand().borrow().h264, 1);
}
