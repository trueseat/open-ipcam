//! Pull-point subscriptions fed from the `motion_active` sensor.
use crate::State;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

/// Home Assistant holds one; leftovers of a crashed client expire.
const MAX_SUBSCRIPTIONS: usize = 16;
const MAX_QUEUE: usize = 64;
const MAX_WAIT: Duration = Duration::from_secs(60);
const SAMPLE: Duration = Duration::from_millis(200);
/// A subscription nobody has pulled for this long may be replaced by a new one.
const ABANDONED: Duration = Duration::from_secs(90);
pub const DEFAULT_LIFE: Duration = Duration::from_secs(60);
const MIN_LIFE: Duration = Duration::from_secs(10);
const MAX_LIFE: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    pub active: bool,
    pub unix: i64,
    /// Current state sent on request rather than a change.
    pub initial: bool,
}

struct Subscription {
    expires: Instant,
    last_used: Instant,
    /// False if the client's filter excludes motion.
    wanted: bool,
    sync: bool,
    queue: VecDeque<Motion>,
    /// Number of the newest PullMessages; older ones give up, since their client
    /// may be gone and would swallow the event.
    pull: u32,
}

#[derive(Default)]
struct Inner {
    subs: BTreeMap<String, Subscription>,
    last: bool,
    sampling: bool,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    changed: Notify,
}

#[derive(Default)]
pub struct Events {
    shared: Arc<Shared>,
}

/// Messages and the remaining life of the subscription.
pub type Pulled = (Vec<Motion>, Duration);

fn lock(s: &Shared) -> MutexGuard<'_, Inner> {
    let mut g = s.inner.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.subs.retain(|_, s| s.expires > now);
    g
}

fn motion(state: &State) -> Motion {
    let sensor = state.sensors().remove("motion_active");
    Motion {
        active: sensor.as_ref().is_some_and(|s| s.value != 0.0),
        unix: sensor.map_or_else(super::xml::unix_now, |s| (s.unix_ms / 1000) as i64),
        initial: false,
    }
}

/// Runs only while there are subscriptions, so an idle camera does nothing.
async fn sample(shared: Weak<Shared>, state: Arc<State>) {
    loop {
        tokio::time::sleep(SAMPLE).await;
        let Some(shared) = shared.upgrade() else { return };
        let now = motion(&state);
        let mut g = lock(&shared);
        if g.subs.is_empty() {
            g.sampling = false;
            return;
        }
        if g.last != now.active {
            g.last = now.active;
            for s in g.subs.values_mut().filter(|s| s.wanted) {
                if s.queue.len() == MAX_QUEUE {
                    s.queue.pop_front();
                }
                s.queue.push_back(now);
            }
            shared.changed.notify_waiters();
        }
    }
}

impl Events {
    /// `None` when all places are taken by active clients.
    pub fn create(&self, state: &Arc<State>, id: String, life: Duration, wanted: bool) -> Option<Duration> {
        let mut g = lock(&self.shared);
        let now = Instant::now();
        if g.subs.len() >= MAX_SUBSCRIPTIONS {
            let (id, idle) = g
                .subs
                .iter()
                .map(|(id, s)| (id.clone(), now.duration_since(s.last_used)))
                .max_by_key(|(_, idle)| *idle)?;
            if idle < ABANDONED {
                return None;
            }
            g.subs.remove(&id);
        }
        let life = life.clamp(MIN_LIFE, MAX_LIFE);
        let sub = Subscription {
            expires: now + life,
            last_used: now,
            wanted,
            sync: true,
            queue: VecDeque::new(),
            pull: 0,
        };
        g.subs.insert(id, sub);
        if !g.sampling {
            g.sampling = true;
            g.last = motion(state).active;
            tokio::spawn(sample(Arc::downgrade(&self.shared), state.clone()));
        }
        Some(life)
    }

    pub fn renew(&self, id: &str, life: Duration) -> Option<Duration> {
        let life = life.clamp(MIN_LIFE, MAX_LIFE);
        let mut g = lock(&self.shared);
        let s = g.subs.get_mut(id)?;
        s.last_used = Instant::now();
        s.expires = s.last_used + life;
        Some(life)
    }

    /// Makes the next pull report the current state.
    pub fn synchronize(&self, id: &str) -> Option<()> {
        lock(&self.shared).subs.get_mut(id)?.sync = true;
        self.shared.changed.notify_waiters();
        Some(())
    }

    pub fn remove(&self, id: &str) -> Option<()> {
        lock(&self.shared).subs.remove(id)?;
        self.shared.changed.notify_waiters();
        Some(())
    }

    /// Waits for messages, at most `wait`. `None` if there is no such subscription.
    pub async fn pull(&self, state: &State, id: &str, wait: Duration, limit: usize) -> Option<Pulled> {
        let deadline = Instant::now() + wait.min(MAX_WAIT);
        let mut mine = None;
        loop {
            // Registered before looking, so that no change is missed.
            let changed = self.shared.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut g = lock(&self.shared);
                let s = g.subs.get_mut(id)?;
                let now = Instant::now();
                if mine.is_none() {
                    s.pull = s.pull.wrapping_add(1);
                    self.shared.changed.notify_waiters();
                    changed.set(self.shared.changed.notified());
                    changed.as_mut().enable();
                }
                let mine = *mine.get_or_insert(s.pull);
                s.last_used = now;
                // Must outlive this wait and the way to the next request.
                s.expires = s.expires.max(deadline + MIN_LIFE);
                let left = s.expires - now;
                if s.pull != mine {
                    return Some((Vec::new(), left));
                }
                let limit = limit.max(1);
                let mut out: Vec<Motion> = Vec::new();
                while out.len() < limit
                    && let Some(m) = s.queue.pop_front()
                {
                    out.push(m);
                }
                if s.sync && out.len() < limit {
                    s.sync = false;
                    if s.wanted {
                        out.push(Motion { initial: true, ..motion(state) });
                    }
                }
                if !out.is_empty() || now >= deadline {
                    return Some((out, left));
                }
            }
            let _ = timeout_at(deadline, changed).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIFE: Duration = Duration::from_secs(600);
    const WAIT: Duration = Duration::from_secs(60);

    fn setup() -> (Arc<Events>, Arc<State>) {
        let e = Arc::new(Events::default());
        let s = Arc::new(State::default());
        e.create(&s, "a".into(), LIFE, true).unwrap();
        (e, s)
    }

    #[tokio::test(start_paused = true)]
    async fn initial_state_then_changes() {
        let (e, s) = setup();
        let (m, _) = e.pull(&s, "a", WAIT, 10).await.unwrap();
        assert!(m.len() == 1 && m[0].initial && !m[0].active);

        let (e2, s2) = (e.clone(), s.clone());
        let waiting = tokio::spawn(async move { e2.pull(&s2, "a", WAIT, 10).await.unwrap().0 });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waiting.is_finished());
        s.set_sensor("motion_active", "", 1.0);
        let m = waiting.await.unwrap();
        assert!(m.len() == 1 && !m[0].initial && m[0].active);

        // A short movement between two pulls is not lost.
        s.set_sensor("motion_active", "", 0.0);
        tokio::time::sleep(Duration::from_millis(500)).await;
        s.set_sensor("motion_active", "", 1.0);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let m = e.pull(&s, "a", WAIT, 10).await.unwrap().0;
        assert_eq!(m.iter().map(|m| m.active).collect::<Vec<_>>(), [false, true]);

        e.synchronize("a").unwrap();
        let m = e.pull(&s, "a", WAIT, 10).await.unwrap().0;
        assert!(m.len() == 1 && m[0].initial && m[0].active);

        let t = Instant::now();
        assert!(e.pull(&s, "a", WAIT * 100, 10).await.unwrap().0.is_empty());
        assert_eq!(t.elapsed(), MAX_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn newer_pull_takes_over() {
        let (e, s) = setup();
        e.pull(&s, "a", WAIT, 10).await.unwrap();
        let pull = || {
            let (e, s) = (e.clone(), s.clone());
            tokio::spawn(async move { e.pull(&s, "a", WAIT, 10).await })
        };
        let old = pull();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let new = pull();
        assert!(old.await.unwrap().unwrap().0.is_empty());
        s.set_sensor("motion_active", "", 1.0);
        assert_eq!(new.await.unwrap().unwrap().0.len(), 1);
        let gone = pull();
        tokio::time::sleep(Duration::from_secs(1)).await;
        e.remove("a").unwrap();
        assert!(gone.await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn expiry_and_limit() {
        let (e, s) = setup();
        for i in 1..MAX_SUBSCRIPTIONS {
            assert!(e.create(&s, i.to_string(), LIFE, true).is_some());
        }
        assert!(e.create(&s, "x".into(), LIFE, true).is_none());
        tokio::time::sleep(ABANDONED).await;
        e.renew("a", LIFE).unwrap();
        assert!(e.create(&s, "x".into(), LIFE, true).is_some());
        assert!(e.renew("a", LIFE).is_some());
        tokio::time::sleep(LIFE + SAMPLE * 2).await;
        assert!(e.renew("a", LIFE).is_none() && e.pull(&s, "a", WAIT, 1).await.is_none());
        assert!(!lock(&e.shared).sampling, "sampling stops with the last subscription");
    }
}
