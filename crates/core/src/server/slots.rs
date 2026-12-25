//! Which connections may stay when there are many.
//!
//! With a password, only connections that have not logged in are limited per
//! address, and a new one replaces the oldest of them. Someone without the password
//! can thus fill nothing for long, and never displaces somebody who has it.
//! Without a password nobody can be told apart, so nothing running is ended;
//! instead no address gets all the room.
use super::guard;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

tokio::task_local! {
    /// Set while a task serves a connection.
    pub static CURRENT: Arc<Slot>;
}

/// Called wherever a password turns out right. Protocol handlers need no handle to
/// their slot as long as they check passwords in the connection's own task.
pub fn logged_in() {
    let _ = CURRENT.try_with(|s| s.logged_in());
}

struct Entry {
    network: IpAddr,
    logged_in: bool,
    evict: Arc<Notify>,
}

#[derive(Default)]
struct Table {
    next: u64,
    /// By age, oldest first.
    open: BTreeMap<u64, Entry>,
}

pub struct Slots {
    max: usize,
    per_network: usize,
    /// Whether connections can log in at all.
    logins: bool,
    table: Mutex<Table>,
}

impl Slots {
    pub fn new(max: usize, logins: bool) -> Arc<Self> {
        Arc::new(Self { max, per_network: per_network(max), logins, table: Mutex::default() })
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `None`: no room.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Arc<Slot>> {
        let network = guard::network(ip);
        let mut table = self.table();
        let anonymous = || table.open.iter().filter(|(_, e)| !e.logged_in);
        let from_here = || anonymous().filter(|(_, e)| e.network == network);
        let crowded = from_here().count() >= self.per_network;
        if crowded || table.open.len() >= self.max {
            if !self.logins {
                return None;
            }
            let oldest = if crowded { from_here().next() } else { anonymous().next() };
            let id = *oldest?.0;
            if let Some(e) = table.open.remove(&id) {
                e.evict.notify_one();
            }
        }
        let id = table.next;
        table.next += 1;
        let evict = Arc::new(Notify::new());
        table.open.insert(id, Entry { network, logged_in: false, evict: evict.clone() });
        Some(Arc::new(Slot { id, slots: self.clone(), known: AtomicBool::new(false), evict }))
    }
}

/// Half of all, but enough for Home Assistant and a recorder on one host; and
/// always some left for others.
fn per_network(max: usize) -> usize {
    (max / 2).max(12).min(max - max / 4)
}

/// One connection's place, free again when dropped.
pub struct Slot {
    id: u64,
    slots: Arc<Slots>,
    known: AtomicBool,
    evict: Arc<Notify>,
}

impl Slot {
    fn logged_in(&self) {
        if !self.known.swap(true, Ordering::Relaxed)
            && let Some(e) = self.slots.table().open.get_mut(&self.id)
        {
            e.logged_in = true;
        }
    }

    /// Whether the client has shown the password, or none is needed.
    pub fn trusted(&self) -> bool {
        !self.slots.logins || self.known.load(Ordering::Relaxed)
    }

    /// Resolves when the connection has to make room.
    pub async fn evicted(&self) {
        self.evict.notified().await;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.slots.table().open.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares() {
        for (max, want) in [(1, 1), (2, 2), (4, 3), (8, 6), (16, 12), (32, 16), (100, 50)] {
            assert_eq!(per_network(max), want, "{max}");
        }
    }

    #[test]
    fn oldest_stranger_makes_room() {
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let slots = Slots::new(4, true);
        let evicted = |s: &Slot| !slots.table().open.contains_key(&s.id);
        let owner = slots.admit(ip(1)).unwrap();
        owner.logged_in();
        let strangers: Vec<_> = (2..5).map(|n| slots.admit(ip(n)).unwrap()).collect();
        let next = slots.admit(ip(5)).unwrap();
        assert!(evicted(&strangers[0]) && !evicted(&strangers[1]) && !evicted(&owner));
        // Everybody known: nobody has to go.
        for s in [&strangers[1], &strangers[2], &next] {
            s.logged_in();
        }
        assert!(slots.admit(ip(6)).is_none());
        drop(owner);
        assert!(slots.admit(ip(6)).is_some());
        // Late login or drop of an evicted connection changes nothing.
        strangers[0].logged_in();
        drop(strangers);
        assert_eq!(slots.table().open.len(), 1);
    }

    #[test]
    fn one_network_counts_as_one() {
        let slots = Slots::new(32, false);
        let ip = |n: u16| IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, n]);
        let _open: Vec<_> = (0..16).map(|n| slots.admit(ip(n)).unwrap()).collect();
        assert!(slots.admit(ip(99)).is_none());
        assert!(slots.admit(IpAddr::from([0x2001, 0xdb8, 0, 1, 0, 0, 0, 1])).is_some());
    }
}
