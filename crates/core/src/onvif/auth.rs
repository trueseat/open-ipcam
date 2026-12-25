//! WS-Security UsernameToken.
use super::xml::{child, child_text, parse_time, soap_part, unix_now};
use crate::Config;
use base64::{Engine, engine::general_purpose::STANDARD};
use roxmltree::Document;
use sha1::{Digest, Sha1};
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Accepted difference between a token's `Created` and the expected time.
const WINDOW: i64 = 600;
pub const WRONG: &str = "wrong user name or password";
const MAX_SEEN: usize = 4096;
const CLIENT_CLOCK_IDLE: Duration = Duration::from_secs(3600);

type Hash = [u8; 20];

/// Clock of the client that is furthest ahead, learned from valid tokens.
struct ClientClock {
    created: i64,
    at: Instant,
    used: Instant,
}

#[derive(Default)]
struct Seen {
    digests: BTreeSet<(i64, Hash)>,
    clock: Option<ClientClock>,
}

#[derive(Default)]
pub struct Auth {
    seen: Mutex<Seen>,
}

/// Time depends on the length of `b` only, never on where the two differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (i, y) in b.iter().enumerate() {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ y);
    }
    std::hint::black_box(diff) == 0
}

impl Auth {
    /// `Err` holds the reason for the log, not for the client.
    pub fn check(&self, config: &Config, doc: &Document<'_>) -> Result<(), &'static str> {
        let token = soap_part(doc, "Header")
            .and_then(|h| child(h, "Security"))
            .and_then(|s| child(s, "UsernameToken"))
            .ok_or("no credentials")?;
        let user_ok =
            same(child_text(token, "Username").unwrap_or("").as_bytes(), config.username.as_bytes());
        let password = child(token, "Password").ok_or("no password")?;
        // Not trimmed: a password may begin or end with a space.
        let given = password.text().unwrap_or("");
        if !password.attribute("Type").is_some_and(|t| t.ends_with("#PasswordDigest")) {
            let ok = same(given.as_bytes(), config.password.as_bytes());
            return if ok & user_ok { Ok(()) } else { Err(WRONG) };
        }

        let nonce = child_text(token, "Nonce").unwrap_or("");
        let created = child_text(token, "Created").unwrap_or("");
        if nonce.is_empty() || created.is_empty() {
            return Err("digest without nonce or creation time");
        }
        let nonce = STANDARD.decode(nonce).map_err(|_| "invalid nonce")?;
        let hash = Sha1::new()
            .chain_update(nonce)
            .chain_update(created.as_bytes())
            .chain_update(config.password.as_bytes())
            .finalize();
        let given = STANDARD.decode(given.trim()).unwrap_or_default();
        if !(same(&given, &hash) & user_ok) {
            return Err(WRONG);
        }
        let created = parse_time(created).ok_or("invalid creation time")?;
        self.fresh(created, hash.into(), unix_now(), Instant::now())
    }

    /// Replay protection that works although tablet clocks can be years off and
    /// Home Assistant does not compensate. Good is: near our own clock, or not much
    /// older than the newest valid token, since recorded messages are always old.
    fn fresh(&self, created: i64, hash: Hash, now: i64, at: Instant) -> Result<(), &'static str> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        // A client that corrected its clock backwards gets in again after a while.
        if seen.clock.as_ref().is_some_and(|c| at.saturating_duration_since(c.used) > CLIENT_CLOCK_IDLE) {
            seen.clock = None;
        }
        let expected =
            seen.clock.as_ref().map(|c| c.created + at.saturating_duration_since(c.at).as_secs() as i64);
        let client_ok = expected.is_none_or(|e| created >= e - WINDOW);
        if !client_ok && (created - now).abs() > WINDOW {
            return Err("token is too old; compare the clocks of client and camera");
        }
        if !seen.digests.insert((created, hash)) {
            return Err("token was used before");
        }
        match &mut seen.clock {
            Some(c) if expected.is_some_and(|e| created <= e) => {
                if client_ok {
                    c.used = at;
                }
            }
            clock => *clock = Some(ClientClock { created, at, used: at }),
        }
        let oldest = expected.map_or(now, |e| e.min(now)) - WINDOW;
        while seen.digests.len() > MAX_SEEN
            || seen.digests.first().is_some_and(|d| d.0 < oldest && d.0 != created)
        {
            seen.digests.pop_first();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison() {
        assert!(same(b"abc", b"abc") && same(b"", b""));
        assert!(!same(b"abc", b"abd") && !same(b"ab", b"abc") && !same(b"abc", b"ab") && !same(b"", b"\0"));
    }

    #[test]
    fn replay_and_skew() {
        let a = Auth::default();
        let t = Instant::now();
        // The camera thinks it is 1970, the client knows better.
        let real = 1_800_000_000;
        assert!(a.fresh(real, [1; 20], 100, t).is_ok());
        assert!(a.fresh(real, [1; 20], 100, t).is_err());
        assert!(a.fresh(real + 5, [2; 20], 105, t + Duration::from_secs(5)).is_ok());
        assert!(a.fresh(real - 3600, [3; 20], 105, t + Duration::from_secs(5)).is_err());
        // A second client in line with the camera's clock is fine as well.
        assert!(a.fresh(105, [4; 20], 105, t + Duration::from_secs(5)).is_ok());
        assert!(a.fresh(105, [4; 20], 105, t + Duration::from_secs(5)).is_err());
        // Much later the old token is still refused.
        let later = t + Duration::from_secs(3000);
        assert!(a.fresh(real + 3000, [5; 20], 3100, later).is_ok());
        assert!(a.fresh(real, [1; 20], 3100, later).is_err());
    }

    #[test]
    fn memory_is_bounded() {
        let a = Auth::default();
        let t = Instant::now();
        for i in 0..6000u32 {
            let mut h = [0; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            a.fresh(1000 + i64::from(i / 100), h, 1000, t).unwrap();
        }
        assert!(a.seen.lock().unwrap().digests.len() <= MAX_SEEN);
    }
}
