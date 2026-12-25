//! RTSP 1.0 server.
//!
//! One task per connection does everything: it reads requests, takes media from
//! the hub and writes both to the client. A client too slow to keep up makes
//! that task fall behind the hub, which then drops media for this client only.
//! A connection has at most one session, and the session ends with it.
use crate::server::{App, Login, Stream};
use crate::state::Command;
use bytes::Bytes;
use media::{Audio, Media, Unit, Video};
use msg::{Fatal, Item, Parser, Request, Target, Transport};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, interval, sleep, sleep_until, timeout};

mod auth;
mod g711;
mod jpeg;
mod media;
mod msg;
mod rtp;

/// Announced to clients; enforced with some grace.
const SESSION_TIMEOUT: u64 = 60;
const SESSION_GRACE: Duration = Duration::from_secs(SESSION_TIMEOUT + 15);
/// For connections that have not set up a session.
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const REPORT_INTERVAL: Duration = Duration::from_secs(5);
const MAX_AUTH_FAILURES: u32 = 5;
const METHODS: &str = "OPTIONS, DESCRIBE, SETUP, PLAY, PAUSE, GET_PARAMETER, SET_PARAMETER, TEARDOWN";
const VIDEO: usize = 0;
const AUDIO: usize = 1;
/// 20 ms of G.711.
const G711_PACKET: usize = 160;

/// Handles one RTSP connection.
pub async fn handle(app: Arc<App>, stream: Stream, peer: SocketAddr) -> io::Result<()> {
    let local = stream.local();
    let mut conn = Conn {
        app,
        stream,
        peer,
        local,
        parser: Parser::default(),
        auth: auth::Auth::new(peer.ip()),
        auth_failures: 0,
        media: None,
        session: None,
        tracks: [None, None],
        playing: false,
        sending: false,
        last_active: Instant::now(),
        need_keyframe: true,
        keyframe_asked: None,
        clock: None,
        cname: auth::hex(&random::<8>()),
    };
    conn.run().await
}

/// Unpredictable bytes for session ids, nonces and stream identifiers.
fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    // Guessable identifiers would be worse than a failed connection.
    getrandom::fill(&mut b).expect("system random numbers");
    b
}

enum Link {
    Tcp(u8, u8),
    Udp { rtp: UdpSocket, rtcp: UdpSocket },
}

struct Track {
    link: Link,
    rtp: rtp::Stream,
    samples: rtp::SampleClock,
}

/// Where media time stands relative to the wall clock.
#[derive(Clone, Copy)]
struct ClockMap {
    pts_us: u64,
    at: Instant,
    wall_us: u64,
}

impl ClockMap {
    fn new(pts_us: u64) -> Self {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Self { pts_us, at: Instant::now(), wall_us: wall.as_micros() as u64 }
    }
    fn now(&self) -> u64 {
        self.pts_us.saturating_add(self.at.elapsed().as_micros() as u64)
    }
    fn wall(&self, pts_us: u64) -> u64 {
        self.wall_us.saturating_add(pts_us).saturating_sub(self.pts_us)
    }
}

struct Conn {
    app: Arc<App>,
    stream: Stream,
    peer: SocketAddr,
    local: SocketAddr,
    parser: Parser,
    auth: auth::Auth,
    auth_failures: u32,
    media: Option<Media>,
    session: Option<String>,
    tracks: [Option<Track>; 2],
    playing: bool,
    /// Media went out since PLAY; from then on reports do so regularly.
    sending: bool,
    last_active: Instant,
    need_keyframe: bool,
    keyframe_asked: Option<Instant>,
    clock: Option<ClockMap>,
    cname: String,
}

enum Event {
    Read(io::Result<usize>),
    Media(usize, Result<Unit, RecvError>),
    Rtcp,
    Report,
    Timeout,
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
    close: bool,
}

impl Reply {
    fn new(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: String::new(), close: false }
    }
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

impl Conn {
    async fn run(&mut self) -> io::Result<()> {
        let mut report = interval(REPORT_INTERVAL);
        report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            match self.event(&mut report).await {
                Event::Read(n) => {
                    if n? == 0 || !self.input().await? {
                        return Ok(());
                    }
                }
                Event::Media(_, Err(RecvError::Closed)) => return Ok(()),
                Event::Media(track, Err(RecvError::Lagged(_))) => {
                    if track == VIDEO {
                        self.need_keyframe = true;
                    }
                }
                Event::Media(_, Ok(unit)) => {
                    if !self.unit(unit).await? {
                        return Ok(());
                    }
                }
                Event::Rtcp => self.last_active = Instant::now(),
                Event::Report => self.reports().await?,
                Event::Timeout => {
                    tracing::debug!(peer = %self.peer, "RTSP connection timed out");
                    return Ok(());
                }
            }
        }
    }

    /// `None` while interleaved media flows: there, a dead client shows as a
    /// write that fails or does not finish. Until the first write, for instance
    /// while the camera delivers nothing, only the client can show it is alive.
    fn deadline(&self) -> Option<Instant> {
        let tcp = self.tracks.iter().flatten().all(|t| matches!(t.link, Link::Tcp(..)));
        match (&self.session, self.playing && self.sending && tcp) {
            (_, true) => None,
            (Some(_), _) => Some(self.last_active + SESSION_GRACE),
            (None, _) => Some(self.last_active + IDLE_TIMEOUT),
        }
    }

    async fn event(&mut self, report: &mut tokio::time::Interval) -> Event {
        let deadline = self.deadline();
        let playing = self.playing;
        let Self { stream, parser, media, tracks, .. } = self;
        let (video, audio) = match media {
            Some(m) if playing => (m.video.as_mut(), m.audio.as_mut().map(|(a, _)| a)),
            _ => (None, None),
        };
        let (has_video, has_audio) = (video.is_some(), audio.is_some());
        let video = async {
            match video {
                Some(v) => v.recv().await,
                None => std::future::pending().await,
            }
        };
        let audio = async {
            match audio {
                Some(a) => a.recv().await,
                None => std::future::pending().await,
            }
        };
        let [t0, t1] = tracks;
        parser.buf.reserve(4096);
        tokio::select! {
            n = stream.read_buf(&mut parser.buf) => Event::Read(n),
            u = video, if has_video => Event::Media(VIDEO, u),
            u = audio, if has_audio => Event::Media(AUDIO, u),
            _ = rtcp_input(t0) => Event::Rtcp,
            _ = rtcp_input(t1) => Event::Rtcp,
            _ = report.tick(), if playing => Event::Report,
            _ = async { sleep_until(deadline.unwrap_or_else(Instant::now)).await }, if deadline.is_some() =>
                Event::Timeout,
        }
    }

    /// Handles everything complete in the buffer; `false` ends the connection.
    async fn input(&mut self) -> io::Result<bool> {
        loop {
            let (cseq, reply) = match self.parser.next() {
                Ok(None) => return Ok(true),
                Ok(Some(Item::Interleaved)) => continue,
                Ok(Some(Item::Request(req))) => {
                    // Echoed, so only a plain number will do.
                    let cseq = req
                        .header("cseq")
                        .filter(|c| (1..=10).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_digit()));
                    match cseq {
                        Some(c) => (Some(c.to_string()), self.request(&req).await),
                        None => (None, Reply::new(400)),
                    }
                }
                Err(Fatal(status)) => (None, Reply { close: true, ..Reply::new(status) }),
            };
            self.send_reply(cseq, &reply).await?;
            if reply.close {
                return Ok(false);
            }
        }
    }

    async fn send_reply(&mut self, cseq: Option<String>, r: &Reply) -> io::Result<()> {
        let mut head = format!("RTSP/1.0 {} {}\r\nServer: open-ipcam\r\n", r.status, msg::reason(r.status));
        for (k, v) in cseq.iter().map(|c| ("CSeq", c)).chain(r.headers.iter().map(|(k, v)| (*k, v))) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if !r.body.is_empty() {
            head.push_str(&format!("Content-Length: {}\r\n", r.body.len()));
        }
        head.push_str("\r\n");
        head.push_str(&r.body);
        write(&mut self.stream, head.as_bytes()).await
    }

    async fn request(&mut self, req: &Request) -> Reply {
        if self.session.is_some() {
            self.last_active = Instant::now();
        }
        if let Some(option) = req.header("require") {
            return Reply::new(551).with("Unsupported", option);
        }
        if req.method == "OPTIONS" {
            return Reply::new(200).with("Public", METHODS);
        }
        let mut verdict = auth::Verdict::Wrong;
        let mut check = || {
            verdict = self.auth.check(&self.app.config, req);
            match verdict {
                auth::Verdict::Granted => Some(true),
                auth::Verdict::Challenge { .. } => None,
                auth::Verdict::Wrong => Some(false),
            }
        };
        // Somebody else guessing from the same address must not end a running stream.
        let login = if self.session.is_some() {
            check();
            None
        } else {
            Some(self.app.logins.attempt(self.peer.ip(), check))
        };
        if login == Some(Login::Braked) {
            return Reply { close: true, ..Reply::new(503).with("Retry-After", "5") };
        }
        match verdict {
            auth::Verdict::Granted => self.last_active = Instant::now(),
            verdict => {
                let wrong = verdict == auth::Verdict::Wrong;
                if wrong {
                    self.auth_failures += 1;
                    tracing::warn!(peer = %self.peer, "RTSP sign-in failed");
                    sleep(Duration::from_millis(300)).await;
                }
                let [digest, basic] =
                    self.auth.challenges(verdict == auth::Verdict::Challenge { stale: true });
                let close = self.auth_failures >= MAX_AUTH_FAILURES;
                let r = Reply::new(401).with("WWW-Authenticate", digest).with("WWW-Authenticate", basic);
                return Reply { close, ..r };
            }
        }
        // Only an id that is wrong is refused; some clients leave it out.
        if let Some(given) = req.header("session")
            && Some(given.split(';').next().unwrap_or_default().trim()) != self.session.as_deref()
        {
            return Reply::new(454);
        }
        let target = Target::parse(&req.uri);
        match req.method.as_str() {
            "DESCRIBE" => self.describe(target).await,
            "SETUP" => self.setup(req, target).await,
            "PLAY" => self.play(&target),
            "PAUSE" => match self.session_header() {
                None => Reply::new(455),
                Some(s) => {
                    self.playing = false;
                    Reply::new(200).with("Session", s)
                }
            },
            "SET_PARAMETER" if req.body_len > 0 => Reply::new(451),
            "GET_PARAMETER" | "SET_PARAMETER" => {
                let r = Reply::new(200);
                match self.session_header() {
                    Some(s) => r.with("Session", s),
                    None => r,
                }
            }
            "TEARDOWN" => {
                let known = self.session.is_some();
                self.end_session();
                Reply::new(if known { 200 } else { 454 })
            }
            "ANNOUNCE" | "RECORD" | "REDIRECT" => Reply::new(405).with("Allow", METHODS),
            _ => Reply::new(501).with("Allow", METHODS),
        }
    }

    fn session_header(&self) -> Option<String> {
        self.session.as_ref().map(|s| format!("{s};timeout={SESSION_TIMEOUT}"))
    }

    fn end_session(&mut self) {
        self.media = None;
        self.session = None;
        self.tracks = [None, None];
        self.playing = false;
    }

    async fn describe(&mut self, target: Target) -> Reply {
        if self.session.is_some() {
            return Reply::new(455);
        }
        // Dropped only after opening, so that the encoders keep running.
        let old = self.media.take();
        let opened = Media::open(&self.app.hub, &target.stream).await;
        drop(old);
        self.last_active = Instant::now();
        let media = match opened {
            Ok(m) => m,
            Err(status) => return Reply::new(status),
        };
        let ip = self.local.ip().to_canonical();
        let family = if ip.is_ipv4() { "IP4" } else { "IP6" };
        let id = u32::from_be_bytes(random());
        let any = if ip.is_ipv4() { "0.0.0.0" } else { "::" };
        let body = format!(
            "v=0\r\no=- {id} 1 IN {family} {ip}\r\ns=open-ipcam\r\nc=IN {family} {any}\r\nt=0 0\r\n\
             a=control:*\r\na=range:npt=now-\r\n{}",
            media.sdp
        );
        let base = self.base_url(&target.origin, &target.stream);
        self.media = Some(media);
        let r = Reply::new(200).with("Content-Type", "application/sdp").with("Content-Base", base);
        Reply { body, ..r }
    }

    /// Ends in a slash, so that relative track names resolve below it.
    fn base_url(&self, origin: &str, stream: &str) -> String {
        let stream = if stream.is_empty() { "h264_aac" } else { stream };
        match origin {
            "" => {
                let local = SocketAddr::new(self.local.ip().to_canonical(), self.local.port());
                format!("rtsp://{local}/{stream}.sdp/")
            }
            o => format!("{o}/{stream}.sdp/"),
        }
    }

    async fn setup(&mut self, req: &Request, target: Target) -> Reply {
        if self.playing {
            return Reply::new(455);
        }
        let Some(wanted) = req.header("transport").and_then(msg::parse_transport) else {
            return Reply::new(461);
        };
        if self.media.as_ref().is_none_or(|m| m.stream != target.stream) {
            if self.session.is_some() {
                return Reply::new(455);
            }
            self.media = match Media::open(&self.app.hub, &target.stream).await {
                Ok(m) => Some(m),
                Err(status) => return Reply::new(status),
            };
            self.last_active = Instant::now();
        }
        let track = target.track.unwrap_or(VIDEO);
        let payload = self.media.as_ref().and_then(|m| match track {
            VIDEO => m.video.as_ref().map(Video::payload),
            AUDIO => m.audio.as_ref().map(|(a, f)| a.payload(*f)),
            _ => None,
        });
        let Some((pt, clock)) = payload else {
            return Reply::new(404);
        };
        let rtp = rtp::Stream::new(pt, clock);
        let (link, transport) = match wanted {
            Transport::Tcp(channels) => {
                let taken = match self.tracks.get(1 - track) {
                    Some(Some(Track { link: Link::Tcp(a, b), .. })) => vec![*a, *b],
                    _ => vec![],
                };
                let (a, b) = channels
                    .into_iter()
                    .chain([0, 2].map(|c| (c, c + 1)))
                    .chain([(4, 5)])
                    .find(|(a, b)| !taken.contains(a) && !taken.contains(b))
                    .unwrap_or((6, 7));
                (Link::Tcp(a, b), format!("RTP/AVP/TCP;unicast;interleaved={a}-{b};ssrc={:08X}", rtp.ssrc))
            }
            // Would go over the network unencrypted.
            Transport::Udp(..) if self.stream.secure() => return Reply::new(461),
            Transport::Udp(a, b) => match self.udp_pair(a, b).await {
                Ok((sockets, port)) => {
                    let ssrc = rtp.ssrc;
                    let port2 = port + 1;
                    (
                        sockets,
                        format!(
                            "RTP/AVP;unicast;client_port={a}-{b};server_port={port}-{port2};ssrc={ssrc:08X}"
                        ),
                    )
                }
                Err(e) => {
                    tracing::warn!("no UDP ports for RTP: {e}");
                    return Reply::new(461);
                }
            },
        };
        self.tracks[track] = Some(Track { link, rtp, samples: Default::default() });
        self.session.get_or_insert_with(|| auth::hex(&random::<12>()));
        let session = self.session_header().unwrap_or_default();
        Reply::new(200).with("Transport", transport).with("Session", session)
    }

    /// Binds an even/odd port pair and ties it to the peer's own address.
    async fn udp_pair(&self, rtp_port: u16, rtcp_port: u16) -> io::Result<(Link, u16)> {
        let at = |mut a: SocketAddr, port| {
            a.set_port(port);
            a
        };
        let mut last = io::ErrorKind::AddrInUse.into();
        for _ in 0..32 {
            let first = UdpSocket::bind(at(self.local, 0)).await?;
            let port = first.local_addr()?.port();
            let second = match UdpSocket::bind(at(self.local, port ^ 1)).await {
                Ok(s) => s,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            let (rtp, rtcp) = if port & 1 == 0 { (first, second) } else { (second, first) };
            rtp.connect(at(self.peer, rtp_port)).await?;
            rtcp.connect(at(self.peer, rtcp_port)).await?;
            return Ok((Link::Udp { rtp, rtcp }, port & !1));
        }
        Err(last)
    }

    fn play(&mut self, target: &Target) -> Reply {
        let (Some(session), Some(media)) = (self.session_header(), self.media.as_mut()) else {
            return Reply::new(455);
        };
        if !target.stream.is_empty() && target.stream != media.stream {
            return Reply::new(404);
        }
        if !self.playing {
            // Stop encoding what this client did not ask for.
            if self.tracks[VIDEO].is_none() {
                media.video = None;
            }
            if self.tracks[AUDIO].is_none() {
                media.audio = None;
            }
            // Start live, not with what piled up since DESCRIBE.
            if let Some(v) = &mut media.video {
                v.rewind();
            }
            if let Some((a, _)) = &mut media.audio {
                a.rewind();
            }
            self.playing = true;
            self.sending = false;
            self.need_keyframe = true;
            self.clock = None;
        }
        let stream = media.stream.clone();
        let base = self.base_url(&target.origin, &stream);
        let info: Vec<_> = (self.tracks.iter().enumerate())
            .filter_map(|(i, t)| Some(format!("url={base}trackID={i};seq={}", t.as_ref()?.rtp.seq)))
            .collect();
        self.ask_keyframe();
        Reply::new(200).with("Session", session).with("Range", "npt=0.000-").with("RTP-Info", info.join(","))
    }

    fn ask_keyframe(&mut self) {
        let h264 = matches!(self.media.as_ref().and_then(|m| m.video.as_ref()), Some(Video::H264(_)));
        if h264 && self.keyframe_asked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            self.keyframe_asked = Some(Instant::now());
            let _ = self.app.device.command(&Command::RequestKeyframe);
        }
    }

    /// Sends one media unit; `false` ends the connection.
    async fn unit(&mut self, unit: Unit) -> io::Result<bool> {
        let (index, pts) = match &unit {
            Unit::H264(f) => (VIDEO, f.pts_us),
            Unit::Jpeg(f) => (VIDEO, f.pts_us),
            Unit::Aac(f) => (AUDIO, f.pts_us),
            Unit::Pcm(c) => (AUDIO, c.pts_us),
        };
        if let Unit::H264(f) = &unit {
            if self.need_keyframe && !f.keyframe {
                self.ask_keyframe();
                return Ok(true);
            }
            self.need_keyframe = false;
        }
        // Re-anchor if the source restarted its clock.
        let clock = match self.clock {
            Some(c) if c.now().abs_diff(pts) < 2_000_000 => c,
            _ => *self.clock.insert(ClockMap::new(pts)),
        };
        let (Some(media), Some(track)) = (&mut self.media, &mut self.tracks[index]) else {
            return Ok(true);
        };
        if index == AUDIO
            && let Some((_, described)) = media.audio
            && self.app.hub.audio_format().borrow().is_some_and(|f| f != described)
        {
            // The description no longer holds; the client has to ask again.
            return Ok(false);
        }
        let first = !track.rtp.started();
        let report = first.then(|| track.rtp.sender_report(pts, clock.wall(pts), &self.cname));
        let params = self.app.hub.h264_params();
        let mut out = Vec::new();
        match &unit {
            Unit::H264(f) => {
                let params = params.borrow().clone().filter(|p| {
                    f.keyframe && [&p.sps, &p.pps].iter().all(|b| (1..=u16::MAX as usize).contains(&b.len()))
                });
                let ts = track.rtp.timestamp(pts);
                rtp::h264(&mut track.rtp, &mut out, ts, &f.nals, params.as_ref());
            }
            Unit::Jpeg(f) => match jpeg::parse(&f.data) {
                Ok(scan) => {
                    let ts = track.rtp.timestamp(pts);
                    jpeg::packetise(&mut track.rtp, &mut out, ts, &scan);
                }
                Err(why) => tracing::debug!("JPEG frame skipped: {why}"),
            },
            Unit::Aac(f) => {
                if let Some((_, format)) = &media.audio {
                    let at = track.samples.stamp(pts, 1024, format.sample_rate);
                    let ts = track.rtp.timestamp(at);
                    rtp::aac(&mut track.rtp, &mut out, ts, &f.data);
                }
            }
            Unit::Pcm(c) => pcm(track, &mut media.audio, &c.data, pts, &mut out),
        }
        if out.is_empty() {
            return Ok(true);
        }
        track.send(&mut self.stream, report.as_deref(), &out).await?;
        self.sending = true;
        Ok(true)
    }

    async fn reports(&mut self) -> io::Result<()> {
        let Some(clock) = self.clock else { return Ok(()) };
        for track in self.tracks.iter().flatten().filter(|t| t.rtp.started()) {
            let now = clock.now();
            let sr = track.rtp.sender_report(now, clock.wall(now), &self.cname);
            track.send(&mut self.stream, Some(&sr), &[]).await?;
        }
        Ok(())
    }
}

fn pcm(
    track: &mut Track,
    audio: &mut Option<(Audio, crate::media::AudioFormat)>,
    data: &Bytes,
    pts: u64,
    out: &mut Vec<Vec<u8>>,
) {
    match audio {
        Some((Audio::L16(_), f)) => {
            let frame = 2 * f.channels as usize;
            let at = track.samples.stamp(pts, data.len() / frame, f.sample_rate);
            let mut ts = track.rtp.timestamp(at);
            let whole = &data[..data.len() / frame * frame];
            for chunk in whole.chunks(rtp::MAX_PAYLOAD / frame * frame) {
                let big: Vec<u8> = chunk.chunks_exact(2).flat_map(|s| [s[1], s[0]]).collect();
                track.rtp.packet(out, ts, false, &[&big]);
                ts = ts.wrapping_add((chunk.len() / frame) as u32);
            }
        }
        Some((Audio::G711 { encode, resampler, carry, .. }, _)) => {
            let held_us = carry.len() as u64 * 125;
            let mut samples = Vec::new();
            resampler.push(data, &mut samples);
            carry.extend(samples.into_iter().map(*encode));
            let whole = carry.len() / G711_PACKET * G711_PACKET;
            if whole == 0 {
                return;
            }
            let at = track.samples.stamp(pts.saturating_sub(held_us), whole, g711::RATE);
            let mut ts = track.rtp.timestamp(at);
            for chunk in carry[..whole].chunks(G711_PACKET) {
                track.rtp.packet(out, ts, false, &[chunk]);
                ts = ts.wrapping_add(G711_PACKET as u32);
            }
            carry.drain(..whole);
        }
        _ => {}
    }
}

impl Track {
    /// Sends an optional RTCP packet, then RTP packets.
    async fn send(&self, stream: &mut Stream, rtcp: Option<&[u8]>, packets: &[Vec<u8>]) -> io::Result<()> {
        match &self.link {
            Link::Tcp(rtp_channel, rtcp_channel) => {
                let mut buf = Vec::with_capacity(packets.iter().map(|p| p.len() + 4).sum::<usize>() + 100);
                let rtp = packets.iter().map(|p| (rtp_channel, p.as_slice()));
                for (channel, p) in rtcp.map(|p| (rtcp_channel, p)).into_iter().chain(rtp) {
                    buf.extend_from_slice(&[b'$', *channel]);
                    buf.extend_from_slice(&(p.len() as u16).to_be_bytes());
                    buf.extend_from_slice(p);
                }
                write(stream, &buf).await
            }
            // Errors here mean lost packets or a closed client port. The client
            // ends the session over TCP, or it times out.
            Link::Udp { rtp, rtcp: control } => {
                let all = async {
                    if let Some(p) = rtcp {
                        let _ = control.send(p).await;
                    }
                    for (i, p) in packets.iter().enumerate() {
                        // Spread keyframes out a little for small receive buffers.
                        if i > 0 && i % 24 == 0 {
                            sleep(Duration::from_millis(1)).await;
                        }
                        let _ = rtp.send(p).await;
                    }
                };
                let _ = timeout(WRITE_TIMEOUT, all).await;
                Ok(())
            }
        }
    }
}

/// Completes when the client sent something valid to its RTCP socket. The
/// contents do not matter: only the peer can reach a connected socket, and any
/// packet proves it is still there.
async fn rtcp_input(track: &Option<Track>) {
    let Some(Track { link: Link::Udp { rtcp, .. }, .. }) = track else {
        return std::future::pending().await;
    };
    let mut buf = [0; 64];
    // An error is a port-unreachable notice, which is no sign of life.
    while rtcp.recv(&mut buf).await.is_err() {
        tokio::task::yield_now().await;
    }
}

async fn write(stream: &mut Stream, data: &[u8]) -> io::Result<()> {
    let all = async {
        stream.write_all(data).await?;
        // Encrypted data may wait in a buffer of ours.
        stream.flush().await
    };
    timeout(WRITE_TIMEOUT, all).await?
}
