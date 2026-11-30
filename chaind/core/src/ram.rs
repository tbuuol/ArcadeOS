//! ONE memory pool for the whole process. The process reserves its budget once; every chain takes bytes from it
//! and gives them back, by need. What a chain uses is counted here (blocks in flight, an indexer's cache), not
//! what the allocator holds.
//!
//! Fairness without a fixed split: a chain that is `active` (it has work: downloading, indexing) is guaranteed a
//! floor of `total / (2 * active chains)`. Beyond its floor a chain may use whatever is free, but never so much
//! that another active chain could no longer reach its own floor. An idle chain holds nothing back: its floor
//! counts for nobody while it is not active.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Inner {
    used: HashMap<String, u64>,
    /// who says the chain has work: "core" (downloading), "module" (indexing); active while any does
    active: HashMap<String, HashSet<&'static str>>,
}

pub struct Pool {
    total: u64,
    inner: Mutex<Inner>,
    freed: Condvar,
}

impl Pool {
    pub fn new(total: u64) -> Pool {
        Pool { total, inner: Mutex::new(Inner::default()), freed: Condvar::new() }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn used(&self) -> u64 {
        self.inner.lock().unwrap().used.values().sum()
    }

    pub fn used_by(&self, chain: &str) -> u64 {
        self.inner.lock().unwrap().used.get(chain).copied().unwrap_or(0)
    }

    /// A chain says whether it has work now (it counts for the floors only while it does).
    pub fn set_active(&self, chain: &str, who: &'static str, active: bool) {
        let mut g = self.inner.lock().unwrap();
        let e = g.active.entry(chain.to_string()).or_default();
        if active {
            e.insert(who);
        } else {
            e.remove(who);
        }
        drop(g);
        self.freed.notify_all();
    }

    /// Chain gone: its entries leave the pool (what it held is given back).
    pub fn forget(&self, chain: &str) {
        let mut g = self.inner.lock().unwrap();
        g.used.remove(chain);
        g.active.remove(chain);
        drop(g);
        self.freed.notify_all();
    }

    fn floor(&self, g: &Inner) -> u64 {
        let n = g.active.values().filter(|a| !a.is_empty()).count().max(1) as u64;
        self.total / (2 * n)
    }

    /// How much this chain could take right now.
    fn room_locked(&self, g: &Inner, chain: &str) -> u64 {
        let floor = self.floor(g);
        let all: u64 = g.used.values().sum();
        // what the other active chains still lack to reach their floors is not for this one
        let reserved: u64 = g
            .active
            .iter()
            .filter(|(c, a)| !a.is_empty() && c.as_str() != chain)
            .map(|(c, _)| floor.saturating_sub(g.used.get(c).copied().unwrap_or(0)))
            .sum();
        self.total.saturating_sub(all).saturating_sub(reserved)
    }

    pub fn room(&self, chain: &str) -> u64 {
        let g = self.inner.lock().unwrap();
        self.room_locked(&g, chain)
    }

    /// Take `bytes` if the pool has them for this chain now.
    pub fn try_take(&self, chain: &str, bytes: u64) -> bool {
        let mut g = self.inner.lock().unwrap();
        if self.room_locked(&g, chain) < bytes {
            return false;
        }
        *g.used.entry(chain.to_string()).or_insert(0) += bytes;
        true
    }

    /// Take `bytes`, waiting until the pool has them (or `wait` has passed: false). A request bigger than the
    /// whole pool is never granted.
    pub fn take(&self, chain: &str, bytes: u64, wait: Duration) -> bool {
        if bytes > self.total {
            return false;
        }
        let mut g = self.inner.lock().unwrap();
        let end = std::time::Instant::now() + wait;
        loop {
            if self.room_locked(&g, chain) >= bytes {
                *g.used.entry(chain.to_string()).or_insert(0) += bytes;
                return true;
            }
            let now = std::time::Instant::now();
            if now >= end {
                return false;
            }
            g = self.freed.wait_timeout(g, end - now).unwrap().0;
        }
    }

    /// Count bytes that are already there (a block that came in): never refused; the chain will wait for room before
    /// it asks for more.
    pub fn charge(&self, chain: &str, bytes: u64) {
        *self.inner.lock().unwrap().used.entry(chain.to_string()).or_insert(0) += bytes;
    }

    pub fn give_back(&self, chain: &str, bytes: u64) {
        let mut g = self.inner.lock().unwrap();
        let u = g.used.entry(chain.to_string()).or_insert(0);
        *u = u.saturating_sub(bytes);
        drop(g);
        self.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn one_chain_may_use_everything() {
        let p = Pool::new(100 * MB);
        p.set_active("a", "core", true);
        assert!(p.try_take("a", 100 * MB));
        assert!(!p.try_take("a", 1));
        p.give_back("a", 40 * MB);
        assert!(p.try_take("a", 40 * MB));
    }

    #[test]
    fn second_active_chain_keeps_its_floor() {
        let p = Pool::new(100 * MB);
        p.set_active("a", "core", true);
        p.set_active("b", "core", true);
        // floor = 100 / (2*2) = 25 MB each: a can take at most 75
        assert!(p.try_take("a", 75 * MB));
        assert!(!p.try_take("a", 1));
        assert!(p.try_take("b", 25 * MB));
        assert!(!p.try_take("b", 1));
    }

    #[test]
    fn idle_chain_holds_nothing_back() {
        let p = Pool::new(100 * MB);
        p.set_active("a", "core", true);
        p.set_active("b", "core", false);
        assert!(p.try_take("a", 100 * MB));
    }

    #[test]
    fn memory_follows_need() {
        let p = Pool::new(100 * MB);
        p.set_active("a", "core", true);
        assert!(p.try_take("a", 90 * MB));
        p.set_active("b", "core", true); // b becomes busy: a keeps what it has, but gets no more
        assert!(!p.try_take("a", 1));
        assert!(!p.try_take("b", 20 * MB)); // only 10 MB free
        p.give_back("a", 60 * MB); // a is done with a part: b can use it
        assert!(p.try_take("b", 60 * MB));
    }

    #[test]
    fn take_waits_for_room_and_gives_up() {
        let p = std::sync::Arc::new(Pool::new(10 * MB));
        p.set_active("a", "core", true);
        assert!(p.try_take("a", 10 * MB));
        assert!(!p.take("a", MB, Duration::from_millis(30)));
        let p2 = p.clone();
        let t = std::thread::spawn(move || p2.take("a", 5 * MB, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(50));
        p.give_back("a", 5 * MB);
        assert!(t.join().unwrap());
        assert!(!p.take("a", 11 * MB, Duration::from_millis(1))); // bigger than the pool
    }

    #[test]
    fn forget_returns_everything() {
        let p = Pool::new(10 * MB);
        p.set_active("a", "core", true);
        p.charge("a", 8 * MB);
        assert_eq!(p.used(), 8 * MB);
        p.forget("a");
        assert_eq!(p.used(), 0);
    }
}
