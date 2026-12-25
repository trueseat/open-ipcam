//! Who may do what: HTTP Basic, the brake on password guessing, and protection
//! against other web sites using a visitor's browser to reach the camera.
use crate::Config;
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::header::{AUTHORIZATION, HeaderMap, ORIGIN, REFERER, USER_AGENT};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Ok,
    /// No credentials, or not HTTP Basic.
    Missing,
    Wrong,
    /// Not even checked: too many wrong ones from this address.
    Braked,
}

const FREE_FAILURES: u32 = 10;
/// For all addresses of an IPv6 /64 together, since one host can use any of them.
const FREE_NET_FAILURES: u32 = 30;
/// Short, because Home Assistant may share the address with whoever is guessing.
const PAUSE: Duration = Duration::from_secs(5);
const FORGET: Duration = Duration::from_secs(60);
const MAX_TRACKED: usize = 1024;
const KNOWN_FOR: Duration = Duration::from_secs(24 * 3600);
const MAX_KNOWN: usize = 64;

struct Failures {
    count: u32,
    last: Instant,
    paused_until: Option<Instant>,
}

#[derive(Default)]
struct Counter(HashMap<IpAddr, Failures>);

impl Counter {
    fn paused(&self, ip: IpAddr, now: Instant) -> bool {
        self.0.get(&ip).and_then(|f| f.paused_until).is_some_and(|until| now < until)
    }

    fn fail(&mut self, ip: IpAddr, now: Instant, free: u32) {
        let map = &mut self.0;
        if map.len() >= MAX_TRACKED && !map.contains_key(&ip) {
            map.retain(|_, f| now.duration_since(f.last) < FORGET);
            if map.len() >= MAX_TRACKED
                && let Some(oldest) = map.iter().min_by_key(|(_, f)| f.last).map(|(ip, _)| *ip)
            {
                map.remove(&oldest);
            }
        }
        let f = map.entry(ip).or_insert(Failures { count: 0, last: now, paused_until: None });
        if now.duration_since(f.last) >= FORGET {
            f.count = 0;
        }
        f.count += 1;
        f.last = now;
        f.paused_until = None;
        if f.count >= free {
            f.count = free / 2;
            f.paused_until = Some(now + PAUSE);
            tracing::warn!(%ip, "too many wrong passwords, pausing logins from this address");
        }
    }
}

#[derive(Default)]
struct Logins {
    hosts: Counter,
    /// IPv6 networks.
    nets: Counter,
    /// Addresses that have logged in, and when last. The pause of a whole network
    /// does not apply to them, so a neighbour cannot lock out Home Assistant. Only
    /// a right password adds an entry, so guessing cannot push one out.
    known: HashMap<IpAddr, Instant>,
}

/// Counts wrong passwords per address, for HTTP, ONVIF and RTSP together.
#[derive(Default)]
pub struct Brake(Mutex<Logins>);

impl Brake {
    pub fn login(&self, config: &Config, ip: IpAddr, headers: &HeaderMap) -> Login {
        if !config.auth_enabled() {
            return Login::Ok;
        }
        let Some(given) = basic(headers) else { return Login::Missing };
        self.attempt(ip, || Some(same(&given, format!("{}:{}", config.username, config.password).as_bytes())))
    }

    /// `check` says whether the credentials are right; `None` means that none were
    /// given, which does not count as a guess. It runs under the lock, so parallel
    /// guesses cannot slip past the count.
    ///
    /// Success also marks the connection that the calling task serves as logged in,
    /// see [`super::slots`].
    pub fn attempt(&self, ip: IpAddr, check: impl FnOnce() -> Option<bool>) -> Login {
        let login = self.attempt_at(ip, Instant::now(), check);
        if login == Login::Ok {
            super::slots::logged_in();
        }
        login
    }

    fn attempt_at(&self, ip: IpAddr, now: Instant, check: impl FnOnce() -> Option<bool>) -> Login {
        let ip = ip.to_canonical();
        let Logins { hosts, nets, known } = &mut *self.0.lock().unwrap_or_else(|e| e.into_inner());
        let stranger = known.get(&ip).is_none_or(|t| now.duration_since(*t) >= KNOWN_FOR);
        let net = (ip.is_ipv6() && stranger).then(|| network(ip));
        if hosts.paused(ip, now) || net.is_some_and(|n| nets.paused(n, now)) {
            return Login::Braked;
        }
        match check() {
            Some(true) => {
                hosts.0.remove(&ip);
                if known.len() >= MAX_KNOWN
                    && !known.contains_key(&ip)
                    && let Some(oldest) = known.iter().min_by_key(|(_, t)| **t).map(|(ip, _)| *ip)
                {
                    known.remove(&oldest);
                }
                known.insert(ip, now);
                Login::Ok
            }
            None => Login::Missing,
            Some(false) => {
                hosts.fail(ip, now, FREE_FAILURES);
                if let Some(net) = net {
                    nets.fail(net, now, FREE_NET_FAILURES);
                }
                Login::Wrong
            }
        }
    }
}

/// An IPv4 address or an IPv6 /64, all of which may belong to one host.
pub fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(a) => {
            let s = a.segments();
            Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0).into()
        }
        v4 => v4,
    }
}

fn basic(headers: &HeaderMap) -> Option<Vec<u8>> {
    let (scheme, value) = headers.get(AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    // Undecodable counts as a wrong password.
    Some(STANDARD.decode(value.trim()).unwrap_or_default())
}

/// Takes the same time wherever the first difference is.
fn same(given: &[u8], expected: &[u8]) -> bool {
    let mut diff = given.len() ^ expected.len();
    for (i, e) in expected.iter().enumerate() {
        diff |= usize::from(std::hint::black_box(given.get(i).copied().unwrap_or(0) ^ e));
    }
    std::hint::black_box(diff) == 0
}

fn text(headers: &HeaderMap, name: impl hyper::header::AsHeaderName) -> Option<&str> {
    // A header that is present but unreadable must not count as absent.
    headers.get(name).map(|v| v.to_str().unwrap_or("?"))
}

fn authority(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

fn looks_like_browser(headers: &HeaderMap) -> bool {
    headers.contains_key("sec-fetch-site")
        || headers.contains_key(ORIGIN)
        || text(headers, USER_AGENT).is_some_and(|a| a.contains("Mozilla/"))
}

/// May this request change something? `needs_proof` also refuses browsers that do
/// not show where the request comes from: over plain HTTP they send neither
/// `Sec-Fetch-Site` nor `Origin` with a GET, so `<img src="http://camera/enabletorch">`
/// on any web site would otherwise pass. `POST` always carries `Origin`.
pub fn same_origin(headers: &HeaderMap, host: &str, needs_proof: bool) -> bool {
    let site = text(headers, "sec-fetch-site");
    let origin = text(headers, ORIGIN);
    if site.is_some_and(|s| s != "same-origin" && s != "none")
        || origin.is_some_and(|o| !authority(o).eq_ignore_ascii_case(host))
    {
        return false;
    }
    if site.is_some() || origin.is_some() || !needs_proof {
        return true;
    }
    match text(headers, REFERER) {
        Some(r) => authority(r).eq_ignore_ascii_case(host),
        None => !looks_like_browser(headers),
    }
}

/// DNS rebinding: a foreign site points its own name at the camera, which makes it
/// "same origin", so it can read everything and set any header. Browsers send no
/// password to such a name, so only an open camera is at risk; that one answers only
/// to names no outsider can control. No header can tell who is a browser here.
pub fn rebinding(config: &Config, host: &str) -> bool {
    !config.auth_enabled() && !is_local_name(host) && {
        let name = host_name(host);
        !config.allowed_hosts.iter().any(|a| a.trim_end_matches('.').eq_ignore_ascii_case(name))
    }
}

/// Without port and final dot.
fn host_name(host: &str) -> &str {
    host.rsplit_once(':').map_or(host, |(n, _)| n).trim_end_matches('.')
}

fn is_local_name(host: &str) -> bool {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split(']').next().is_some_and(|a| a.parse::<Ipv6Addr>().is_ok());
    }
    let name = host_name(host).to_ascii_lowercase();
    !name.contains('.')
        || name.parse::<std::net::Ipv4Addr>().is_ok()
        || [".local", ".lan", ".home", ".internal", ".localdomain", ".home.arpa", ".localhost", ".fritz.box"]
            .iter()
            .any(|s| name.ends_with(s))
}

/// The authority the client used, if it is safe to put into generated documents.
pub fn valid_host(host: &str) -> bool {
    (1..=255).contains(&host.len())
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&'static str, &str)]) -> HeaderMap {
        list.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    #[test]
    fn brake_pauses_and_releases() {
        let brake = Brake::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t = Instant::now();
        for _ in 0..50 {
            assert_eq!(brake.attempt_at(ip, t, || None), Login::Missing);
        }
        for _ in 0..FREE_FAILURES {
            assert_eq!(brake.attempt_at(ip, t, || Some(false)), Login::Wrong);
        }
        assert_eq!(brake.attempt_at(ip, t, || Some(true)), Login::Braked);
        assert_eq!(brake.attempt_at("192.0.2.2".parse().unwrap(), t, || Some(true)), Login::Ok);
        // Requests during the pause do not extend it.
        assert_eq!(brake.attempt_at(ip, t + PAUSE / 2, || Some(false)), Login::Braked);
        assert_eq!(brake.attempt_at(ip, t + PAUSE, || Some(true)), Login::Ok);
        assert_eq!(brake.attempt_at(ip, t + PAUSE, || Some(false)), Login::Wrong);
    }

    #[test]
    fn ipv6_neighbours() {
        let ip = |host: u32| IpAddr::V6((0x2001_0db8_u128 << 96 | u128::from(host)).into());
        let (hub, newcomer) = (ip(1), ip(2));
        let brake = Brake::default();
        let t = Instant::now();
        // One neighbour guessing pauses only itself.
        for _ in 0..FREE_FAILURES {
            assert_eq!(brake.attempt_at(ip(3), t, || Some(false)), Login::Wrong);
        }
        assert_eq!(brake.attempt_at(ip(3), t, || Some(true)), Login::Braked);
        assert_eq!(brake.attempt_at(hub, t, || Some(true)), Login::Ok);
        // A new address for every guess does not help for long ...
        let guesses = (100..1100).filter(|i| brake.attempt_at(ip(*i), t, || Some(false)) == Login::Wrong);
        assert!(guesses.count() < 40);
        assert_eq!(brake.attempt_at(newcomer, t, || Some(true)), Login::Braked);
        // ... and does not touch an address that has logged in before.
        assert_eq!(brake.attempt_at(hub, t, || Some(true)), Login::Ok);
        assert_eq!(brake.attempt_at(newcomer, t + PAUSE, || Some(true)), Login::Ok);
    }

    #[test]
    fn brake_memory_is_bounded() {
        let brake = Brake::default();
        for i in 0..3000u32 {
            brake.attempt_at(IpAddr::V4(i.into()), Instant::now(), || Some(false));
        }
        assert!(brake.0.lock().unwrap().hosts.0.len() <= MAX_TRACKED);
    }

    #[test]
    fn compares_whole_value() {
        assert!(same(b"a:b", b"a:b"));
        for bad in [&b"a:c"[..], b"a:", b"a:bb", b"", b"a:b\0"] {
            assert!(!same(bad, b"a:b"));
        }
    }

    #[test]
    fn origin_rules() {
        const BROWSER: (&str, &str) = ("user-agent", "Mozilla/5.0");
        let h = "10.0.0.5:8080";
        let ok = |l: &[(&'static str, &str)]| same_origin(&headers(l), h, true);
        assert!(ok(&[]) && ok(&[("user-agent", "HomeAssistant/2026.1 aiohttp")]));
        assert!(ok(&[BROWSER, ("origin", "http://10.0.0.5:8080")]));
        assert!(ok(&[BROWSER, ("referer", "http://10.0.0.5:8080/")]));
        assert!(ok(&[BROWSER, ("sec-fetch-site", "none")]));
        assert!(!ok(&[BROWSER]));
        assert!(!ok(&[("sec-fetch-site", "cross-site")]) && !ok(&[("sec-fetch-site", "same-site")]));
        assert!(!ok(&[("origin", "null")]) && !ok(&[("origin", "http://10.0.0.5:9000")]));
        assert!(!ok(&[("referer", "http://evil.example/?http://10.0.0.5:8080/")]));
        assert!(same_origin(&headers(&[BROWSER]), h, false));
    }

    #[test]
    fn local_names() {
        for n in ["10.0.0.5:8080", "[::1]:80", "camera", "cam.local:8080", "cam.fritz.box.", "localhost:1"] {
            assert!(is_local_name(n), "{n}");
        }
        for n in ["evil.example:8080", "10.0.0.5.evil.example", "local.evil.com", "[evil.example]"] {
            assert!(!is_local_name(n), "{n}");
        }
    }
}
