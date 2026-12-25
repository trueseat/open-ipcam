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
    /// No credentials yet, or an expired nonce: not a failed guess.
    Challenge {
        stale: bool,
    },
    Wrong,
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
        if self.accepted.as_deref() == Some(nonce) {
            return if ok { Verdict::Granted } else { Verdict::Wrong };
        }
        if !nonce_valid(nonce, self.peer, clock()) {
            return Verdict::Challenge { stale: ok };
        }
        if !ok {
            return Verdict::Wrong;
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

/// Seconds since the first use; unaffected by wall clock changes.
fn clock() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs() as u32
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

fn nonce_valid(nonce: &str, peer: IpAddr, now: u32) -> bool {
    let Some(at) = nonce.get(..8).and_then(|t| u32::from_str_radix(t, 16).ok()) else {
        return false;
    };
    same(make_nonce(peer, at).as_bytes(), nonce.as_bytes())
        && now.checked_sub(at).is_some_and(|age| age as u64 <= NONCE_LIFE.as_secs())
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
        // Not a nonce of ours, or issued to someone else.
        let other = make_nonce("192.0.2.9".parse().unwrap(), clock());
        for n in ["", "00000000", "zz\u{e9}zzzzzz", &other] {
            assert_eq!(
                Auth::new(PEER).check(&c, &request(&digest(n, "s3cret", URI, false))),
                Verdict::Challenge { stale: true }
            );
        }
    }

    #[test]
    fn nonces_expire() {
        let n = make_nonce(PEER, 1000);
        assert!(nonce_valid(&n, PEER, 1000) && nonce_valid(&n, PEER, 1300));
        assert!(!nonce_valid(&n, PEER, 1301) && !nonce_valid(&n, PEER, 999));
    }

    #[test]
    fn params() {
        let p = parse_params(r#" Username="a\"b,c", x=1 , junk, y="open"#);
        let p: Vec<_> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(p, [("username", "a\"b,c"), ("x", "1"), ("y", "open")]);
        assert!(parse_params("=,=,\"").len() <= 2);
    }
}
