//! The HTTP paths of `docs/protocol.md`.
use super::body::{self, AudioSource, Body};
use super::guard::{self, Login};
use super::slots::CURRENT;
use super::{App, Ctx};
use crate::Command;
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::json;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::AsyncSeekExt;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;

const PAGE: &str = include_str!("index.html");
const MAX_SOAP: usize = 64 * 1024;
const TEXT: &str = "text/plain; charset=utf-8";

type Reply = Response<Body>;

pub async fn handle(
    ctx: &Arc<Ctx>,
    req: Request<Incoming>,
    peer: SocketAddr,
    local: SocketAddr,
    secure: bool,
) -> Response<Body> {
    let (method, path) = (req.method().clone(), req.uri().path().to_owned());
    let mut r = route(ctx, req, peer, local, secure).await;
    tracing::debug!(%peer, %method, path, status = r.status().as_u16(), "http");
    // Asking again and again without a password must not keep a connection. ONVIF
    // clients rightly start with a question that needs none; that one succeeds.
    let trusted = CURRENT.try_with(|s| s.trusted()).unwrap_or(true);
    if !trusted && !r.status().is_success() {
        set(&mut r, header::CONNECTION, "close");
    }
    set(&mut r, header::CACHE_CONTROL, "no-store");
    set(&mut r, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    r
}

async fn route(
    ctx: &Arc<Ctx>,
    req: Request<Incoming>,
    peer: SocketAddr,
    local: SocketAddr,
    secure: bool,
) -> Reply {
    let app = &ctx.app;
    let headers = req.headers();
    let host = match headers.get(header::HOST).map(|h| h.to_str()) {
        Some(Ok(h)) if guard::valid_host(h) => h.to_owned(),
        Some(_) => return fail(StatusCode::BAD_REQUEST, "bad Host header"),
        None => local.to_string(),
    };
    if guard::rebinding(&app.config, &host) {
        return fail(
            StatusCode::FORBIDDEN,
            "This camera has no password, so it answers only to its IP address, local names and allowed_hosts.",
        );
    }
    if secure && req.uri().path() == "/identity" {
        return identity(app, req.uri().query().unwrap_or_default()).await;
    }
    let login = app.logins.login(&app.config, peer.ip(), headers);
    let path = req.uri().path();

    if path.starts_with("/onvif/") {
        if !app.config.onvif_enabled() {
            return fail(StatusCode::NOT_FOUND, "ONVIF is turned off");
        }
        if req.method() != Method::POST {
            return wrong_method("POST");
        }
        // Not asking for proof: some ONVIF clients call themselves "Mozilla".
        if !guard::same_origin(headers, &host, false) {
            return foreign();
        }
        let too_large = || fail(StatusCode::PAYLOAD_TOO_LARGE, "request too large");
        if req.body().size_hint().lower() > MAX_SOAP as u64 {
            return too_large();
        }
        let path = path.to_owned();
        let soap = match timeout(ctx.limits.body, Limited::new(req.into_body(), MAX_SOAP).collect()).await {
            Ok(Ok(b)) => b.to_bytes(),
            Ok(Err(e)) if e.is::<http_body_util::LengthLimitError>() => return too_large(),
            Ok(Err(_)) => return fail(StatusCode::BAD_REQUEST, "incomplete request"),
            Err(_) => return fail(StatusCode::REQUEST_TIMEOUT, "request took too long"),
        };
        let r = app.onvif.handle(app, peer.ip(), &path, &host, login == Login::Ok, &soap).await;
        let status = StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return reply(status, "application/soap+xml; charset=utf-8", r.body);
    }

    match login {
        Login::Ok => {}
        Login::Missing | Login::Wrong => {
            let mut r = fail(StatusCode::UNAUTHORIZED, "user name and password needed");
            set(&mut r, header::WWW_AUTHENTICATE, "Basic realm=\"open-ipcam\", charset=\"UTF-8\"");
            return r;
        }
        Login::Braked => {
            let mut r = fail(StatusCode::TOO_MANY_REQUESTS, "too many wrong passwords, wait a few seconds");
            set(&mut r, header::RETRY_AFTER, "5");
            return r;
        }
    }

    if let Some(change) = Change::parse(path, req.uri().query().unwrap_or_default()) {
        let allowed = match change {
            Ok(Change::Delete(_)) => req.method() == Method::POST,
            _ => req.method() == Method::GET || req.method() == Method::POST,
        };
        if !allowed {
            return wrong_method(if matches!(change, Ok(Change::Delete(_))) { "POST" } else { "GET, POST" });
        }
        if !guard::same_origin(headers, &host, true) {
            return foreign();
        }
        // On its own thread the change is completed even if the client goes away.
        let ctx = ctx.clone();
        let done = change.map(|c| tokio::task::spawn_blocking(move || c.apply(&ctx)));
        return match done {
            Err(e) => fail(StatusCode::BAD_REQUEST, &e),
            Ok(task) => match task.await {
                Ok(Ok(())) => reply(StatusCode::OK, TEXT, "Ok"),
                Ok(Err((status, e))) => fail(status, &e),
                Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
            },
        };
    }

    if req.method() != Method::GET && req.method() != Method::HEAD {
        return wrong_method("GET, HEAD");
    }
    match path {
        "/" | "/index.html" => page(app),
        "/video" => {
            let sub = app.hub.subscribe_jpeg();
            reply(StatusCode::OK, body::MJPEG_TYPE, body::mjpeg(sub, ctx.shutdown.clone(), &ctx.limits))
        }
        "/shot.jpg" | "/photo.jpg" => shot(ctx).await,
        "/audio.wav" | "/audio.aac" => audio(ctx, path == "/audio.wav"),
        "/status.json" => {
            let avail = query(req.uri().query().unwrap_or_default(), "show_avail").is_some_and(|v| v != "0");
            json_reply(&status(app, avail))
        }
        "/sensors.json" => json_reply(&sensors(app)),
        "/recordings.json" => {
            let recorder = app.recorder.clone();
            match tokio::task::spawn_blocking(move || json!(recorder.list())).await {
                Ok(list) => json_reply(&list),
                Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
            }
        }
        _ => match path.strip_prefix("/recordings/").and_then(recording_name) {
            Some(name) => download(app, name, headers).await,
            None => fail(StatusCode::NOT_FOUND, "not found"),
        },
    }
}

/// Requests that change something.
enum Change {
    Set { key: String, value: String },
    Record { on: bool, tag: Option<String> },
    Delete(String),
}

type Refused = (StatusCode, String);

impl Change {
    /// `None`: the path is not a command.
    fn parse(path: &str, q: &str) -> Option<Result<Self, String>> {
        let set = |key: &str, value: &str| Self::Set { key: key.into(), value: value.into() };
        Some(Ok(match path {
            "/enabletorch" => set("torch", "on"),
            "/disabletorch" => set("torch", "off"),
            "/focus" => set("focus", "on"),
            "/nofocus" => set("focus", "off"),
            "/startvideo" => Self::Record { on: true, tag: query(q, "tag").filter(|t| !t.is_empty()) },
            "/stopvideo" => Self::Record { on: false, tag: None },
            "/settings/ptz" => match query(q, "zoom") {
                Some(z) => set("zoom", &z),
                None => return Some(Err("zoom is missing".into())),
            },
            _ => {
                if let Some(name) = path.strip_prefix("/recordings/").and_then(|p| p.strip_suffix("/delete"))
                {
                    let name = recording_name(name).ok_or_else(|| "bad name".to_owned());
                    return Some(name.map(Self::Delete));
                }
                let key = decode(path.strip_prefix("/settings/")?, false)?;
                match (query(q, "set"), key.as_str()) {
                    (None, _) => return Some(Err("set is missing".into())),
                    (Some(v), "video_recording") if v == "on" || v == "off" => {
                        Self::Record { on: v == "on", tag: None }
                    }
                    (Some(_), "video_recording") => return Some(Err("value must be on or off".into())),
                    (Some(value), _) => Self::Set { key, value },
                }
            }
        }))
    }

    fn apply(self, ctx: &Ctx) -> Result<(), Refused> {
        let app = &ctx.app;
        let bad = |e| (StatusCode::BAD_REQUEST, e);
        let conflict = |e| (StatusCode::CONFLICT, e);
        let _one_at_a_time = ctx.changes.lock().unwrap_or_else(|e| e.into_inner());
        match self {
            Self::Set { key, value } => {
                app.state.check(&key, &value).map_err(bad)?;
                let command = match key.as_str() {
                    // Handled by the core; the device knows nothing about them.
                    "motion_detect" | "motion_limit" => None,
                    "torch" => Some(Command::Torch(value == "on")),
                    "focus" => Some(Command::Focus(value == "on")),
                    "zoom" => {
                        Some(Command::Zoom(value.parse().map_err(|_| bad("zoom is a percentage".into()))?))
                    }
                    _ => Some(Command::Setting { key: key.clone(), value: value.clone() }),
                };
                if let Some(command) = command {
                    app.device.command(&command).map_err(conflict)?;
                }
                app.state.set(&key, &value).map_err(bad)
            }
            Self::Record { on: true, tag } => app.recorder.start(tag.as_deref()).map_err(conflict),
            Self::Record { on: false, .. } => app.recorder.stop().map_err(conflict),
            Self::Delete(name) => app.recorder.delete(&name).map_err(|e| (StatusCode::NOT_FOUND, e)),
        }
    }
}

fn page(app: &App) -> Reply {
    let mut random = [0u8; 16];
    if getrandom::fill(&mut random).is_err() {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "no random numbers");
    }
    let nonce = format!("{:032x}", u128::from_ne_bytes(random));
    let flag = |b| if b { "1" } else { "" };
    let html = PAGE
        .replace("{{nonce}}", &nonce)
        .replace("{{auth}}", flag(app.config.auth_enabled()))
        .replace("{{onvif}}", flag(app.config.onvif_enabled()))
        .replace("{{recordings}}", flag(app.config.recordings_dir.is_some()));
    let mut r = reply(StatusCode::OK, "text/html; charset=utf-8", html);
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; img-src 'self' data:; \
         media-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    set(&mut r, header::CONTENT_SECURITY_POLICY, &csp);
    set(&mut r, header::REFERRER_POLICY, "same-origin");
    r
}

/// Before a login, since its answer decides whether the client may send one.
async fn identity(app: &Arc<App>, q: &str) -> Reply {
    #[cfg(feature = "tls")]
    if let Some(tls) = app.tls.clone() {
        let Some(nonce) = query(q, "nonce").and_then(|n| bytes32(&n)) else {
            return fail(StatusCode::BAD_REQUEST, "nonce must be 64 hexadecimal digits");
        };
        return match tokio::task::spawn_blocking(move || tls.proof(&nonce)).await {
            Ok(Some(p)) => json_reply(&json!({
                "salt": p.salt, "iterations": crate::tls::ITERATIONS, "proof": p.proof,
            })),
            Ok(None) => fail(StatusCode::NOT_FOUND, "this camera has no password"),
            Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        };
    }
    let _ = (app, q);
    fail(StatusCode::NOT_FOUND, "not found")
}

#[cfg(feature = "tls")]
fn bytes32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; 32];
    for (o, pair) in out.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

async fn shot(ctx: &Ctx) -> Reply {
    let mut sub = ctx.app.hub.subscribe_jpeg();
    let fresh = timeout(ctx.limits.shot, async {
        loop {
            match sub.recv().await {
                Ok(f) => return Some(f),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    });
    match fresh.await {
        Ok(Some(f)) => reply(StatusCode::OK, "image/jpeg", f.data.clone()),
        _ => fail(StatusCode::SERVICE_UNAVAILABLE, "the camera delivers no picture"),
    }
}

fn audio(ctx: &Ctx, wav: bool) -> Reply {
    let hub = &ctx.app.hub;
    let current = hub.audio_format();
    let format = *current.borrow();
    let Some(format) = format else { return fail(StatusCode::NOT_FOUND, "no microphone") };
    let src = AudioSource { format, current, shutdown: ctx.shutdown.clone() };
    if wav {
        reply(StatusCode::OK, "audio/wav", body::wav(hub.subscribe_pcm(), src, &ctx.limits))
    } else if crate::audio::adts_header(format, 0).is_some() {
        reply(StatusCode::OK, "audio/aac", body::aac(hub.subscribe_aac(), src, &ctx.limits))
    } else {
        fail(StatusCode::NOT_FOUND, "AAC cannot carry this audio format")
    }
}

fn status(app: &App, show_avail: bool) -> serde_json::Value {
    let demand = *app.hub.demand().borrow();
    let (w, h) = match app.hub.latest_jpeg() {
        Some(f) => (f.width, f.height),
        None => app.hub.h264_params().borrow().as_ref().map_or((0, 0), |p| (p.width, p.height)),
    };
    let mut v = json!({
        "name": app.config.name,
        "device_id": app.config.device_id,
        "video_connections": demand.video(),
        "audio_connections": demand.audio(),
        "video_size": format!("{w}x{h}"),
        "h264": app.hub.has_h264(),
        "curvals": app.state.values(),
    });
    if show_avail {
        v["avail"] = json!(app.state.avail());
    }
    v
}

fn sensors(app: &App) -> serde_json::Value {
    app.state
        .sensors()
        .into_iter()
        .filter(|(_, s)| s.value.is_finite())
        .map(|(name, s)| (name, json!({ "unit": s.unit, "data": [[s.unix_ms, [s.value]]] })))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

async fn download(app: &App, name: String, headers: &HeaderMap) -> Reply {
    let missing = || fail(StatusCode::NOT_FOUND, "no such recording");
    let recorder = app.recorder.clone();
    let wanted = name.clone();
    let Ok(Some(path)) = tokio::task::spawn_blocking(move || recorder.path(&wanted)).await else {
        return missing();
    };
    let Ok(mut file) = tokio::fs::File::open(&path).await else { return missing() };
    let len = match file.metadata().await {
        Ok(m) if m.is_file() => m.len(),
        _ => return missing(),
    };
    // No validators are sent, so `If-Range` can never match: send everything.
    let range = headers
        .get(header::RANGE)
        .filter(|_| !headers.contains_key(header::IF_RANGE))
        .and_then(|r| r.to_str().ok())
        .map_or(Range::All, |r| Range::parse(r, len));
    let (status, start, size) = match range {
        Range::All => (StatusCode::OK, 0, len),
        Range::Part(start, size) => (StatusCode::PARTIAL_CONTENT, start, size),
        Range::Outside => {
            let mut r = fail(StatusCode::RANGE_NOT_SATISFIABLE, "range outside the file");
            set(&mut r, header::CONTENT_RANGE, &format!("bytes */{len}"));
            return r;
        }
    };
    if start > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
        return missing();
    }
    let kind = match name.rsplit_once('.').map(|(_, e)| e) {
        Some("mp4") => "video/mp4",
        Some("avi") => "video/x-msvideo",
        Some("mkv") => "video/x-matroska",
        _ => "application/octet-stream",
    };
    let mut r = reply(status, kind, body::file(file, size));
    set(&mut r, header::ACCEPT_RANGES, "bytes");
    set(&mut r, header::CONTENT_LENGTH, &size.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        set(&mut r, header::CONTENT_RANGE, &format!("bytes {start}-{}/{len}", start + size - 1));
    }
    r
}

#[derive(Debug, PartialEq, Eq)]
enum Range {
    All,
    /// Start and size.
    Part(u64, u64),
    Outside,
}

impl Range {
    /// Anything but one well-formed range is ignored, as RFC 9110 allows.
    fn parse(value: &str, len: u64) -> Self {
        let Some((from, to)) = value.strip_prefix("bytes=").and_then(|r| r.trim().split_once('-')) else {
            return Self::All;
        };
        let last = len.saturating_sub(1);
        let (start, end) = match (from.parse::<u64>(), to.parse::<u64>()) {
            (Ok(a), Ok(b)) if a <= b => (a, b.min(last)),
            (Ok(a), Err(_)) if to.is_empty() => (a, last),
            (Err(_), Ok(0)) if from.is_empty() => return Self::Outside,
            (Err(_), Ok(n)) if from.is_empty() => (len.saturating_sub(n), last),
            _ => return Self::All,
        };
        if start >= len { Self::Outside } else { Self::Part(start, end - start + 1) }
    }
}

/// One harmless path component. The recorder checks again.
fn recording_name(raw: &str) -> Option<String> {
    let name = decode(raw, false)?;
    let bad = name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name.contains(|c: char| c == '/' || c == '\\' || c.is_control());
    (!bad).then_some(name)
}

fn query(q: &str, key: &str) -> Option<String> {
    q.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (decode(k, true)? == key).then(|| decode(v, true)).flatten()
    })
}

fn decode(s: &str, plus_is_space: bool) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            b'+' if plus_is_space => b' ',
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}

trait IntoBody {
    fn into_body(self) -> Body;
}
impl IntoBody for Body {
    fn into_body(self) -> Body {
        self
    }
}
impl IntoBody for bytes::Bytes {
    fn into_body(self) -> Body {
        body::full(self)
    }
}
impl IntoBody for String {
    fn into_body(self) -> Body {
        body::full(self)
    }
}
impl IntoBody for &'static str {
    fn into_body(self) -> Body {
        body::full(self)
    }
}

fn reply(status: StatusCode, kind: &'static str, body: impl IntoBody) -> Reply {
    let mut r = Response::new(body.into_body());
    *r.status_mut() = status;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    r
}

fn set(r: &mut Reply, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        r.headers_mut().insert(name, v);
    }
}

fn json_reply(v: &serde_json::Value) -> Reply {
    reply(StatusCode::OK, "application/json", v.to_string())
}

/// Home Assistant's client takes any answer containing "Ok" for success.
fn fail(status: StatusCode, message: &str) -> Reply {
    reply(status, TEXT, message.replace("Ok", "ok"))
}

fn wrong_method(allow: &'static str) -> Reply {
    let mut r = fail(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    set(&mut r, header::ALLOW, allow);
    r
}

fn foreign() -> Reply {
    fail(
        StatusCode::FORBIDDEN,
        "Refused: a browser sent this from another site or did not say from where. Use the camera's own page.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        use Range::*;
        for (v, want) in [
            ("bytes=0-0", Part(0, 1)),
            ("bytes=5-", Part(5, 5)),
            ("bytes=2-99", Part(2, 8)),
            ("bytes=-3", Part(7, 3)),
            ("bytes=-99", Part(0, 10)),
            ("bytes=10-", Outside),
            ("bytes=-0", Outside),
            ("bytes=5-2", All),
            ("bytes=0-1,3-4", All),
            ("bytes=-", All),
            ("lines=1-2", All),
            ("bytes=99999999999999999999999-", All),
        ] {
            assert_eq!(Range::parse(v, 10), want, "{v}");
        }
        assert_eq!(Range::parse("bytes=0-", 0), Outside);
        assert_eq!(Range::parse("bytes=-5", 0), Outside);
    }

    #[test]
    fn decoding() {
        assert_eq!(query("force=1&tag=a%20b+c", "tag").as_deref(), Some("a b c"));
        assert_eq!(query("show_avail", "show_avail").as_deref(), Some(""));
        for bad in ["%", "%4", "%zz", "%ff"] {
            assert_eq!(decode(bad, false), None);
        }
        for bad in ["..", "%2e%2e%2fx", "a%2fb", "a%5cb", ".hidden", "", "a%00"] {
            assert_eq!(recording_name(bad), None, "{bad}");
        }
        assert_eq!(recording_name("a%20b.mp4").as_deref(), Some("a b.mp4"));
    }
}
