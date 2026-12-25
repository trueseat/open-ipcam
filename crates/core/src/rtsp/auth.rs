//! Digest (RFC 2069/2617, MD5) and Basic authentication.
use super::msg::{Request, Target};
use crate::Config;
use base64::{Engine, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const REALM: &str = "open-ipcam";
const NONCE_LIFE: Duration = Duration::from_secs(300);

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Granted,
    /// No credentials yet, or the right ones with an expired nonce (`stale`):
    /// not a failed guess.
    Challenge {
        stale: bool,
    },
    /// A guess, to be counted.
    Wrong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nonce {
    Fresh,
    Expired,
    /// Not issued by this process to this address.
    Foreign,
}

/// Authentication state of one connection.
pub struct Auth {
    peer: IpAddr,
    /// A nonce once used successfully stays valid for this connection, because
    /// clients send keepalives without looking at the reply.
    accepted: Option<String>,
}

impl Auth {
    pub fn new(peer: IpAddr) -> Self {
        Self { peer, accepted: None }
    }

    /// Values for `WWW-Authenticate`, strongest first.
    pub fn challenges(&self, stale: bool) -> [String; 2] {
        let nonce = make_nonce(self.peer, clock());
        let stale = if stale { ", stale=true" } else { "" };
        [
            format!("Digest realm=\"{REALM}\", nonce=\"{nonce}\", algorithm=MD5{stale}"),
            format!("Basic realm=\"{REALM}\""),
        ]
    }

    pub fn check(&mut self, config: &Config, req: &Request) -> Verdict {
        if !config.auth_enabled() {
            return Verdict::Granted;
        }
        let Some(header) = req.header("authorization") else {
            return Verdict::Challenge { stale: false };
        };
        let (scheme, rest) = header.split_once(' ').unwrap_or((header, ""));
        if scheme.eq_ignore_ascii_case("basic") {
            let given = STANDARD.decode(rest.trim()).unwrap_or_default();
            let want = format!("{}:{}", config.username, config.password);
            return if same(&given, want.as_bytes()) { Verdict::Granted } else { Verdict::Wrong };
        }
        if !scheme.eq_ignore_ascii_case("digest") {
            return Verdict::Wrong;
        }
        let params = parse_params(rest);
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap_or("");
        let (nonce, uri, qop) = (get("nonce"), get("uri"), get("qop"));
        let kind = match &self.accepted {
            Some(a) if a == nonce => Nonce::Fresh,
            _ => nonce_kind(nonce, self.peer, clock()),
        };
        // Not even looked at, right or wrong: any difference in the answer, or in
        // what gets counted, would tell a guesser about the password. A client
        // that remembers a nonce from before a restart spends one failure, which
        // its next request with the new nonce clears.
        if kind == Nonce::Foreign {
            return Verdict::Wrong;
        }
        let Some(want) = expected_response(
            &config.username,
            &config.password,
            &req.method,
            [nonce, uri, qop, get("nc"), get("cnonce")],
        ) else {
            return Verdict::Wrong;
        };
        // Clients disagree on which form of the URL they sign, but it must be
        // for the same stream.
        let same_stream = Target::parse(uri).stream == Target::parse(&req.uri).stream;
        let algorithm = get("algorithm");
        let ok = same(want.as_bytes(), get("response").to_ascii_lowercase().as_bytes())
            & same(get("username").as_bytes(), config.username.as_bytes())
            & (get("realm") == REALM)
            & same_stream
            & (algorithm.is_empty() || algorithm.eq_ignore_ascii_case("md5"));
        if !ok {
            return Verdict::Wrong;
        }
        if kind == Nonce::Expired {
            return Verdict::Challenge { stale: true };
        }
        self.accepted = Some(nonce.to_string());
        Verdict::Granted
    }
}

fn expected_response(user: &str, pass: &str, method: &str, params: [&str; 5]) -> Option<String> {
    let [nonce, uri, qop, nc, cnonce] = params;
    let ha1 = md5_hex(&[user, REALM, pass]);
    let ha2 = md5_hex(&[method, uri]);
    match qop {
        "" => Some(md5_hex(&[&ha1, nonce, &ha2])),
        "auth" => Some(md5_hex(&[&ha1, nonce, nc, cnonce, qop, &ha2])),
        _ => None,
    }
}

fn md5_hex(parts: &[&str]) -> String {
    hex(&Md5::digest(parts.join(":")))
}

pub fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Equality whose duration depends only on the lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y))) == 0
}

/// Seconds that only move forward, whatever happens to the wall clock. Starts
/// late enough for an expired nonce to have a time.
fn clock() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    (2 * NONCE_LIFE + START.get_or_init(Instant::now).elapsed()).as_secs() as u32
}

/// Nonces carry their time and a keyed hash, so nothing is stored for clients
/// that have not authenticated.
fn make_nonce(peer: IpAddr, now: u32) -> String {
    static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
    let secret = SECRET.get_or_init(super::random);
    let mut h = Md5::new();
    h.update(secret);
    h.update(now.to_be_bytes());
    h.update(peer.to_string());
    h.update(secret);
    format!("{now:08x}{}", hex(&h.finalize()))
}

fn nonce_kind(nonce: &str, peer: IpAddr, now: u32) -> Nonce {
    let at = nonce.get(..8).and_then(|t| u32::from_str_radix(t, 16).ok());
    match at.filter(|at| same(make_nonce(peer, *at).as_bytes(), nonce.as_bytes())) {
        Some(at) if now.saturating_sub(at) as u64 <= NONCE_LIFE.as_secs() => Nonce::Fresh,
        Some(_) => Nonce::Expired,
        None => Nonce::Foreign,
    }
}

/// `key=value, key="quoted \" value"` with keys in lower case.
fn parse_params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut it = s.chars().peekable();
    loop {
        while it.next_if(|c| c.is_whitespace() || *c == ',').is_some() {}
        let mut key = String::new();
        while let Some(c) = it.next_if(|c| *c != '=' && *c != ',') {
            key.push(c.to_ascii_lowercase());
        }
        if it.next_if_eq(&'=').is_none() {
            if it.peek().is_none() {
                return out;
            }
            continue;
        }
        let mut value = String::new();
        if it.next_if_eq(&'"').is_some() {
            while let Some(c) = it.next().filter(|c| *c != '"') {
                value.extend(if c == '\\' { it.next() } else { Some(c) });
            }
        } else {
            while let Some(c) = it.next_if(|c| *c != ',') {
                value.push(c);
            }
            value.truncate(value.trim_end().len());
        }
        out.push((key.trim().to_string(), value));
    }
}

#[cfg(test)]
mod tests {
    use super::super::msg::{Item, Parser};
    use super::*;

    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));

    fn config() -> Config {
        Config { username: "cam".into(), password: "s3cret".into(), ..Default::default() }
    }
    fn request(auth: &str) -> Request {
        let mut p = Parser::default();
        let a = if auth.is_empty() { String::new() } else { format!("Authorization: {auth}\r\n") };
        p.buf.extend_from_slice(
            format!("DESCRIBE rtsp://h/h264_aac.sdp RTSP/1.0\r\nCSeq: 1\r\n{a}\r\n").as_bytes(),
        );
        match p.next() {
            Ok(Some(Item::Request(r))) => r,
            other => panic!("{other:?}"),
        }
    }
    fn digest(nonce: &str, pass: &str, uri: &str, qop: bool) -> String {
        let q = if qop { ["auth", "00000001", "abc"] } else { ["", "", ""] };
        let r = expected_response("cam", pass, "DESCRIBE", [nonce, uri, q[0], q[1], q[2]]).unwrap();
        let extra = if qop { ", qop=auth, nc=00000001, cnonce=\"abc\"" } else { "" };
        format!(
            "Digest username=\"cam\", realm=\"{REALM}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{r}\"{extra}"
        )
    }
    const URI: &str = "rtsp://h/h264_aac.sdp";

    #[test]
    fn known_digest() {
        // Independently computed with md5sum.
        assert_eq!(md5_hex(&["a", "b"]), "d8160c9b3dc20d4e931aeb4f45262155");
    }

    #[test]
    fn basic() {
        let c = config();
        let mut a = Auth::new(PEER);
        assert_eq!(a.check(&c, &request("")), Verdict::Challenge { stale: false });
        let b = |s: &str| request(&format!("Basic {}", STANDARD.encode(s)));
        assert_eq!(a.check(&c, &b("cam:s3cret")), Verdict::Granted);
        for bad in ["cam:s3cre", "cam:s3cretx", "", "Cam:s3cret"] {
            assert_eq!(a.check(&c, &b(bad)), Verdict::Wrong);
        }
        assert_eq!(a.check(&c, &request("Basic !!")), Verdict::Wrong);
        assert_eq!(a.check(&c, &request("Bearer x")), Verdict::Wrong);
        assert_eq!(a.check(&Config::default(), &request("")), Verdict::Granted);
    }

    #[test]
    fn digest_checks() {
        let c = config();
        let nonce = make_nonce(PEER, clock());
        for qop in [false, true] {
            let mut a = Auth::new(PEER);
            assert_eq!(a.check(&c, &request(&digest(&nonce, "nope", URI, qop))), Verdict::Wrong);
            assert_eq!(a.check(&c, &request(&digest(&nonce, "s3cret", URI, qop))), Verdict::Granted);
            // Signed for another stream.
            assert_eq!(
                a.check(&c, &request(&digest(&nonce, "s3cret", "rtsp://h/jpeg_none.sdp", qop))),
                Verdict::Wrong
            );
        }
    }

    #[test]
    fn invalid_nonces_are_no_password_oracle() {
        let c = config();
        let verdict = |n: &str, pass| Auth::new(PEER).check(&c, &request(&digest(n, pass, URI, false)));
        // Not a nonce of ours, or issued to someone else: always the same answer.
        let other = make_nonce("192.0.2.9".parse().unwrap(), clock());
        for n in ["", "00000000", "zz\u{e9}zzzzzz", &other] {
            assert_eq!(verdict(n, "s3cret"), Verdict::Wrong);
            assert_eq!(verdict(n, "nope"), Verdict::Wrong);
        }
        let expired = make_nonce(PEER, clock() - 301);
        assert_eq!(verdict(&expired, "s3cret"), Verdict::Challenge { stale: true });
        assert_eq!(verdict(&expired, "nope"), Verdict::Wrong);
    }

    #[test]
    fn nonces_expire() {
        let n = make_nonce(PEER, 1000);
        assert_eq!(
            [1000, 1300, 1301].map(|t| nonce_kind(&n, PEER, t)),
            [Nonce::Fresh, Nonce::Fresh, Nonce::Expired]
        );
        // The time is covered by the keyed hash.
        let forged = format!("{:08x}{}", 1200, &n[8..]);
        assert_eq!(nonce_kind(&forged, PEER, 1301), Nonce::Foreign);
    }

    #[test]
    fn params() {
        let p = parse_params(r#" Username="a\"b,c", x=1 , junk, y="open"#);
        let p: Vec<_> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(p, [("username", "a\"b,c"), ("x", "1"), ("y", "open")]);
        assert!(parse_params("=,=,\"").len() <= 2);
    }

    mod over_tcp {
        use super::*;
        use crate::{Command, Device, Hub, State, onvif::Onvif, record::Recorder, server};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};
        use tokio::sync::watch;

        const LOCAL: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

        struct NoControls;
        impl Device for NoControls {
            fn command(&self, _: &Command) -> Result<(), String> {
                Ok(())
            }
        }

        async fn serve() -> (std::net::SocketAddr, watch::Sender<bool>) {
            let (config, hub, state) = (config(), Arc::new(Hub::new()), Arc::new(State::default()));
            let recorder = Recorder::new(&config, hub.clone(), state.clone());
            let app = server::App {
                config,
                hub,
                state,
                device: Arc::new(NoControls),
                recorder,
                onvif: Onvif::new(),
                tls: None,
                logins: Default::default(),
            };
            let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (running, shutdown) = watch::channel(false);
            tokio::spawn(server::serve(Arc::new(app), listener, shutdown));
            (addr, running)
        }

        /// Signs for a stream that does not exist: 404 means signed in.
        async fn describe(c: &mut TcpStream, nonce: &str, pass: &str) -> String {
            let uri = "rtsp://h/nope.sdp";
            let auth = digest(nonce, pass, uri, false);
            let req = format!("DESCRIBE {uri} RTSP/1.0\r\nCSeq: 1\r\nAuthorization: {auth}\r\n\r\n");
            c.write_all(req.as_bytes()).await.unwrap();
            let mut reply = Vec::new();
            while !reply.ends_with(b"\r\n\r\n") {
                reply.push(c.read_u8().await.unwrap());
            }
            String::from_utf8(reply).unwrap()
        }

        fn status(reply: &str) -> &str {
            reply.split(' ').nth(1).unwrap()
        }

        fn nonce(reply: &str) -> &str {
            reply.split("nonce=\"").nth(1).unwrap().split('"').next().unwrap()
        }

        /// Guesses until the brake answers; returns the number of guesses checked.
        async fn guesses(nonce: String) -> usize {
            let (addr, _running) = serve().await;
            let mut done = 0;
            while done < 40 {
                let mut c = TcpStream::connect(addr).await.unwrap();
                for _ in 0..5 {
                    let r = describe(&mut c, &nonce, "nope").await;
                    if status(&r) == "503" {
                        // Now even the right password has to wait.
                        let mut c = TcpStream::connect(addr).await.unwrap();
                        let fresh = make_nonce(LOCAL, clock());
                        assert_eq!(status(&describe(&mut c, &fresh, "s3cret").await), "503");
                        return done;
                    }
                    assert!(status(&r) == "401" && !r.contains("stale"), "{r}");
                    done += 1;
                }
            }
            done
        }

        #[tokio::test]
        async fn brake_stops_guessing_with_a_foreign_nonce() {
            assert_eq!(guesses("made up".into()).await, 10);
        }

        #[tokio::test]
        async fn brake_stops_guessing_with_an_expired_nonce() {
            assert_eq!(guesses(make_nonce(LOCAL, clock() - 301)).await, 10);
        }

        #[tokio::test]
        async fn brake_stops_guessing_with_a_valid_nonce() {
            assert_eq!(guesses(make_nonce(LOCAL, clock())).await, 10);
        }

        #[tokio::test]
        async fn foreign_nonce_reveals_nothing_and_does_not_lock_out() {
            let (addr, _running) = serve().await;
            // More rounds than the brake allows failures: a client that remembers
            // a nonce from before a restart gets in with the next request.
            for _ in 0..12 {
                let mut c = TcpStream::connect(addr).await.unwrap();
                let right = describe(&mut c, "from before the restart", "s3cret").await;
                assert_eq!(status(&right), "401");
                let wrong = describe(&mut c, "from before the restart", "nope").await;
                assert_eq!(right.replace(nonce(&right), ""), wrong.replace(nonce(&wrong), ""));
                assert_eq!(status(&describe(&mut c, nonce(&wrong), "s3cret").await), "404");
            }
        }

        #[tokio::test]
        async fn expired_nonce_is_renewed_without_being_counted() {
            let (addr, _running) = serve().await;
            let expired = make_nonce(LOCAL, clock() - 301);
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut last = String::new();
            for _ in 0..12 {
                last = describe(&mut c, &expired, "s3cret").await;
                assert!(status(&last) == "401" && last.contains("stale=true"));
            }
            assert_eq!(status(&describe(&mut c, nonce(&last), "s3cret").await), "404");
        }
    }
}
