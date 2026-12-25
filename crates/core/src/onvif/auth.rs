//! WS-Security UsernameToken.
use super::xml::{child, child_text, parse_time, soap_part, unix_now};
use crate::Config;
use base64::{Engine, engine::general_purpose::STANDARD};
use roxmltree::Document;
use sha1::{Digest, Sha1};
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Instant;

/// Accepted difference between a token's `Created` and the expected time.
const WINDOW: i64 = 600;
pub const WRONG: &str = "wrong user name or password";
const MAX_SEEN: usize = 4096;
/// 2026-12-24. No clock that shows an earlier time can be right, and no token that
/// is older can be fresh. May be moved forward with a release.
const RELEASED: i64 = 1_798_070_400;
pub const STALE: &str = "token is too old; is the clock of the camera ahead of the client's?";

type Hash = [u8; 20];

/// Clock of a client that is ahead of ours, learned from valid tokens.
struct ClientClock {
    created: i64,
    at: Instant,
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

    /// Replay protection. A token must be near our own clock, unless that clock is
    /// clearly wrong: it shows a time before this program existed, or a valid token
    /// comes from its future, which no recording can if the clock is right. Then the
    /// newest valid token sets the time. Tablets with an empty battery start years
    /// behind, and Home Assistant does not compensate, so they must work.
    ///
    /// What remains: a camera whose clock is behind accepts, after a restart and until
    /// the first real login, one replay of each token recorded since `RELEASED` (or
    /// since the time it shows). With a right clock that shrinks to the last
    /// `WINDOW` seconds, or to tokens of a client whose own clock was ahead. A camera
    /// clock that is *ahead* by more than `WINDOW` keeps clients out, as their tokens
    /// look just like recordings; the log says so.
    fn fresh(&self, created: i64, hash: Hash, now: i64, at: Instant) -> Result<(), &'static str> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let expected =
            seen.clock.as_ref().map(|c| c.created + at.saturating_duration_since(c.at).as_secs() as i64);
        let near = (created - now).abs() <= WINDOW;
        let ahead = created > now && created >= RELEASED && expected.is_none_or(|e| created >= e - WINDOW);
        if !near && !ahead {
            return Err(STALE);
        }
        if !seen.digests.insert((created, hash)) {
            return Err("token was used before");
        }
        if !near && expected.is_none_or(|e| created > e) {
            seen.clock = Some(ClientClock { created, at });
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
    use std::time::Duration;

    #[test]
    fn comparison() {
        assert!(same(b"abc", b"abc") && same(b"", b""));
        assert!(!same(b"abc", b"abd") && !same(b"ab", b"abc") && !same(b"abc", b"ab") && !same(b"", b"\0"));
    }

    /// Some time after the release, 2027-01-15.
    const REAL: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    #[test]
    fn recorded_tokens_are_refused_after_a_restart() {
        let t = Instant::now();
        for age in [WINDOW + 1, 3600, DAY, 400 * DAY] {
            assert!(Auth::default().fresh(REAL - age, [1; 20], REAL, t).is_err(), "{age} s old");
        }
        assert!(Auth::default().fresh(REAL - 60, [1; 20], REAL, t).is_ok());
    }

    #[test]
    fn recorded_tokens_are_refused_after_a_quiet_time() {
        let hours = |h: u64| Duration::from_secs(h * 3600);
        let t = Instant::now();
        let a = Auth::default();
        assert!(a.fresh(REAL, [1; 20], REAL, t).is_ok());
        assert!(a.fresh(REAL, [1; 20], REAL + 7200, t + hours(2)).is_err());
        // The same with a camera that thinks it is 1970.
        let a = Auth::default();
        assert!(a.fresh(REAL, [1; 20], 100, t).is_ok());
        assert!(a.fresh(REAL, [1; 20], 7300, t + hours(2)).is_err());
        assert!(a.fresh(REAL, [2; 20], 7300, t + hours(2)).is_err());
        assert!(a.fresh(REAL + 7200, [3; 20], 7300, t + hours(2)).is_ok());
    }

    #[test]
    fn slow_camera_clocks_do_not_lock_clients_out() {
        let t = Instant::now();
        let later = t + Duration::from_secs(5);
        // 1970 after an empty battery, and a day behind.
        for now in [100, REAL - DAY] {
            let a = Auth::default();
            assert!(a.fresh(REAL, [1; 20], now, t).is_ok());
            assert!(a.fresh(REAL, [1; 20], now, t).is_err());
            assert!(a.fresh(REAL + 5, [2; 20], now + 5, later).is_ok());
            assert!(a.fresh(REAL - 3600, [3; 20], now + 5, later).is_err());
            // Another client in line with the camera's clock is fine as well.
            assert!(a.fresh(now, [4; 20], now + 5, later).is_ok());
            assert!(a.fresh(now, [4; 20], now + 5, later).is_err());
        }
        // Older than this program, so certainly recorded or nonsense.
        assert!(Auth::default().fresh(REAL - 400 * DAY, [1; 20], 100, t).is_err());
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
