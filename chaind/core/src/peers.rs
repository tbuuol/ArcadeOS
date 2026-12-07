//! The peers of a chain, and who may connect to which, the same for every chain.
//!
//! Why: a peer whose inbound slots are full (as Core nodes often are) makes room for a new connection by evicting the
//! YOUNGEST connection of the network group that has the MOST connections to it. A node that opens many connections to
//! the same few peers, and opens a new one at once whenever one is dropped, is that group: it evicts itself, again
//! and again (measured 2026-11-30 on Litecoin testnet: every connection dropped within 2-7 s). So:
//!
//! - at most `per_peer` connections to one peer at a time (all threads of the chain together: headers, downloads,
//!   relay); a thread that finds no free peer waits;
//! - a peer that could not be reached, or sent something wrong, rests for `pause`;
//! - an address is tried again only RETRY_AFTER (10 min) after the last attempt, as Core does (net.cpp
//!   ThreadOpenConnections: "only consider very recently tried nodes after 30 failed attempts"); only when no other
//!   address is free, the one tried longest ago goes (Core's fallback after 30 draws). Without it a node whose slots are
//!   full evicted us, we came back at once as its youngest connection and were evicted again by the next newcomer
//!   (Litecoin testnet 2026-12-07: 160 connects, 149 drops in 5 min, every node full; Core evicts the youngest
//!   unprotected inbound, node/eviction.cpp);
//! - more peers than the DNS seeds give: what peers tell in `addr` (public IPv4, the chain's port), up to `max`, collected on
//!   every connection on the way (Core answers getaddr on its own schedule, on average after 30 s).
//!
//! A connection is held as a `Lease`: taking it reserves the peer, dropping it gives the peer back (and starts the pause
//! if the connection failed).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};


#[derive(Default)]
struct Inner {
    addrs: Vec<String>,
    conns: HashMap<String, usize>,
    paused: HashMap<String, Instant>,
    connects: u64,
    drops: u64,
    /// peers a connection to has ever come up with: they are tried first
    good: std::collections::HashSet<String>,
    /// unreachable in a row (never up): two of those and a peer that never worked leaves the book
    misses: HashMap<String, u32>,
    /// left the book as dead: not taken in again from addr
    dead: std::collections::HashSet<String>,
    /// good only from the file of an earlier run (not up yet in this one): if unreachable, it may leave like any other
    kept: std::collections::HashSet<String>,
    /// the peers the book was made with (the chain's conf or its parameters): one that left as dead comes back every
    /// REVIVE, so a small network whose nodes were all down is found again when they are back (Kotia, 2026-11-30)
    fixed: Vec<String>,
    revived: Option<Instant>,
    /// block requests in a row a peer answered with nothing at all (it closed the connection or let the request run
    /// out): it rests longer each time (pause, 2x, 4x .. EMPTY_MAX); one block that comes clears it
    empty: HashMap<String, u32>,
    /// when a connection to an address was last attempted (Core: CAddrInfo::m_last_try)
    last_try: HashMap<String, Instant>,
}
/// an address is taken again this long after its last attempt (Core: 10 min), unless no other is free
pub const RETRY_AFTER: Duration = Duration::from_secs(600);
/// the longest rest of a peer that keeps answering block requests with nothing
pub const EMPTY_MAX: Duration = Duration::from_secs(600);
/// how often fixed peers that left the book are taken in again
pub const REVIVE: Duration = Duration::from_secs(600);


pub struct PeerBook {
    inner: Mutex<Inner>,
    /// where the good peers are kept over a restart (one address per line); None: nowhere
    good_file: Mutex<Option<std::path::PathBuf>>,
    pub per_peer: usize,
    pub max: usize,
    pub pause: Duration,
}

/// What the book says about itself (for the status line and the RPC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerStats {
    pub known: usize,
    pub connected: usize,
    pub paused: usize,
    pub connects: u64,
    pub drops: u64,
}

pub struct Lease {
    book: Arc<PeerBook>,
    addr: String,
    failed: bool,
    /// the connection came up (a later failure is a drop, not an unreachable peer)
    up: std::cell::Cell<bool>,
    /// the peer sent something wrong (bad headers, refused data): it rests whatever happened before
    bad: bool,
    /// a block request on this connection got nothing at all (see Inner.empty)
    empty: bool,
    /// this connection gave at least one block: a run of empty answers is over
    delivered: bool,
}

impl Lease {
    pub fn addr(&self) -> &str {
        &self.addr
    }
    /// The connection is up (counted).
    pub fn connected(&self) {
        self.up.set(true);
        self.book.inner.lock().unwrap().connects += 1;
    }
    /// The connection failed: if it never came up, the peer (unreachable) rests when the lease is given back; if it was up,
    /// the peer dropped us (Core evicts the youngest connection when its slots are full, nothing personal): no rest, but
    /// like every address it is taken again only RETRY_AFTER its last attempt while another is free.
    pub fn failed(&mut self) {
        self.failed = true;
    }
    /// The peer sent something wrong (a bad header, refused data): it rests, whether the connection was up or not.
    pub fn bad(&mut self) {
        self.failed = true;
        self.bad = true;
    }
    /// A block request got nothing at all, also when the peer only closed the connection: a node over its upload limit
    /// for old blocks (Core -maxuploadtarget) does that to every request (Litecoin main 46.246.92.40, 2026-11-30: 72 times
    /// in 25 min, taken again at once each time). It rests, longer with each such answer in a row (unless this connection
    /// gave blocks before: then it is an ordinary drop).
    pub fn empty(&mut self) {
        self.failed = true;
        self.empty = true;
    }
    /// The peer gave at least one block on this connection.
    pub fn delivered(&mut self) {
        self.delivered = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut g = self.book.inner.lock().unwrap();
        let mut save = false;
        if let Some(n) = g.conns.get_mut(&self.addr) {
            *n = n.saturating_sub(1);
        }
        if self.up.get() && g.dead.contains(&self.addr) {
            // forgotten while this connection was up (no MWEB): it stays out of the good peers and their file
        } else if self.up.get() {
            let was_kept = g.kept.remove(&self.addr);
            if g.good.insert(self.addr.clone()) && !was_kept {
                // a new good peer: kept over a restart
                save = true;
            }
            g.misses.remove(&self.addr);
        } else if self.failed && !self.bad {
            // never answered: two misses in a row and a peer that never worked is taken out (addr gives many dead ones)
            let m = g.misses.entry(self.addr.clone()).or_insert(0);
            *m += 1;
            if *m >= 2 && (!g.good.contains(&self.addr) || g.kept.contains(&self.addr)) && g.addrs.len() > 1 {
                let a = self.addr.clone();
                g.addrs.retain(|x| x != &a);
                g.misses.remove(&a);
                save |= g.good.remove(&a);
                g.kept.remove(&a);
                g.dead.insert(a);
            }
        }
        if self.delivered {
            g.empty.remove(&self.addr);
        }
        if self.failed {
            g.drops += 1;
            // a peer that never answered, or sent something wrong, rests; one that dropped a working connection does not,
            // unless it gave nothing at all: then pause, 2x, 4x .. EMPTY_MAX with every such answer in a row
            if self.empty && !self.delivered {
                let n = g.empty.entry(self.addr.clone()).or_insert(0);
                *n += 1;
                let rest = (self.book.pause * (1u32 << (*n - 1).min(16))).min(EMPTY_MAX.max(self.book.pause));
                g.paused.insert(self.addr.clone(), Instant::now() + rest);
            } else if self.bad || !self.up.get() {
                g.paused.insert(self.addr.clone(), Instant::now() + self.book.pause);
            }
        }
        if save {
            let list: Vec<String> = g.good.iter().cloned().collect();
            drop(g);
            if let Some(f) = self.book.good_file.lock().unwrap().as_ref() {
                let _ = std::fs::write(f, list.join("\n") + "\n");
            }
        }
    }
}

impl PeerBook {
    pub fn new(addrs: Vec<String>, per_peer: usize, max: usize, pause: Duration) -> Arc<PeerBook> {
        let mut seen = std::collections::HashSet::new();
        let addrs: Vec<String> = addrs.into_iter().filter(|a| seen.insert(a.clone())).collect();
        let fixed = addrs.clone();
        Arc::new(PeerBook { inner: Mutex::new(Inner { addrs, fixed, revived: Some(Instant::now()), ..Default::default() }), good_file: Mutex::new(None), per_peer: per_peer.max(1), max: max.max(1), pause })
    }

    fn free(&self, g: &Inner, a: &str, now: Instant) -> bool {
        g.conns.get(a).copied().unwrap_or(0) < self.per_peer && g.paused.get(a).is_none_or(|t| now >= *t)
    }

    fn lease(self: &Arc<Self>, g: &mut Inner, a: String) -> Lease {
        *g.conns.entry(a.clone()).or_insert(0) += 1;
        g.last_try.insert(a.clone(), Instant::now());
        Lease { book: self.clone(), addr: a, failed: false, up: std::cell::Cell::new(false), bad: false, empty: false, delivered: false }
    }

    /// Fixed peers that left the book as dead come back, every REVIVE (with a clean slate: no misses, not dead).
    fn revive(g: &mut Inner, now: Instant, every: Duration) {
        if g.revived.is_some_and(|t| now.duration_since(t) < every) {
            return;
        }
        g.revived = Some(now);
        let back: Vec<String> = g.fixed.iter().filter(|a| !g.addrs.contains(a)).cloned().collect();
        for a in back {
            g.dead.remove(&a);
            g.misses.remove(&a);
            g.addrs.push(a);
        }
    }

    /// A peer with room, looking from position `start` on (threads start at different places). Only addresses not
    /// attempted for RETRY_AFTER (Core's rule; a peer with a live connection counts as not re-attempted): one that has worked before first, then one never tried, then the others.
    /// If every free address was attempted more recently, the one attempted longest ago (Core's fallback). None: none
    /// free now.
    pub fn take(self: &Arc<Self>, start: usize) -> Option<Lease> {
        let mut g = self.inner.lock().unwrap();
        let now = Instant::now();
        Self::revive(&mut g, now, REVIVE);
        let n = g.addrs.len();
        let order: Vec<String> = (0..n).map(|i| g.addrs[(start + i) % n].clone()).filter(|a| self.free(&g, a, now)).collect();
        let tier = |a: &String| if g.good.contains(a) { 0 } else if !g.misses.contains_key(a) { 1 } else { 2 };
        // a peer with a live connection now is no re-attempt (Core never opens a second one; chaind's per_peer may)
        let recent = |a: &String| {
            g.conns.get(a).copied().unwrap_or(0) == 0 && g.last_try.get(a).is_some_and(|t| now.duration_since(*t) < RETRY_AFTER)
        };
        let a = match order.iter().filter(|a| !recent(a)).min_by_key(|a| tier(a)) {
            Some(a) => a.clone(),
            None => order.iter().min_by_key(|a| (g.last_try.get(*a).copied(), tier(a))).cloned()?,
        };
        Some(self.lease(&mut g, a))
    }

    /// Tests: the last attempt at `a` was `ago` earlier
    #[cfg(test)]
    fn tried_ago(&self, a: &str, ago: Duration) {
        let mut g = self.inner.lock().unwrap();
        g.last_try.insert(a.to_string(), Instant::now() - ago);
    }

    /// This peer, if it has room.
    pub fn take_addr(self: &Arc<Self>, a: &str) -> Option<Lease> {
        let mut g = self.inner.lock().unwrap();
        if !g.addrs.iter().any(|x| x == a) || !self.free(&g, a, Instant::now()) {
            return None;
        }
        Some(self.lease(&mut g, a.to_string()))
    }

    /// New addresses (from `addr`): those not known yet, up to `max` in all. Returns how many were added.
    pub fn add(&self, new: impl IntoIterator<Item = String>) -> usize {
        let mut g = self.inner.lock().unwrap();
        let mut added = 0;
        for a in new {
            if g.addrs.len() >= self.max {
                break;
            }
            if !g.addrs.contains(&a) && !g.dead.contains(&a) {
                g.addrs.push(a);
                added += 1;
            }
        }
        added
    }

    pub fn addrs(&self) -> Vec<String> {
        self.inner.lock().unwrap().addrs.clone()
    }

    /// Worth asking a peer for more addresses (fewer than `max` known)?
    pub fn want_discovery(&self) -> bool {
        self.inner.lock().unwrap().addrs.len() < self.max
    }

    /// Keep the good peers in `path` over a restart, and take in those kept there before: they go first in the book and
    /// count as good at once (after a restart the threads go straight to peers that worked, not to dead addresses).
    pub fn remember_in(&self, path: &std::path::Path) -> usize {
        let kept: Vec<String> = std::fs::read_to_string(path).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mut g = self.inner.lock().unwrap();
        for a in kept.iter().rev() {
            g.addrs.retain(|x| x != a);
            g.addrs.insert(0, a.clone());
            g.good.insert(a.clone());
            g.kept.insert(a.clone());
        }
        let n = g.addrs.len();
        if n > self.max {
            g.addrs.truncate(self.max);
        }
        drop(g);
        *self.good_file.lock().unwrap() = Some(path.to_path_buf());
        kept.len()
    }

    /// A peer this chain cannot use (e.g. no MWEB for an MWEB chain): out of the book, not taken in again from addr, and
    /// out of the kept good peers.
    pub fn forget(&self, a: &str) {
        let mut g = self.inner.lock().unwrap();
        g.addrs.retain(|x| x != a);
        g.misses.remove(a);
        g.kept.remove(a);
        g.empty.remove(a);
        g.dead.insert(a.to_string());
        if g.good.remove(a) {
            let list: Vec<String> = g.good.iter().cloned().collect();
            drop(g);
            if let Some(f) = self.good_file.lock().unwrap().as_ref() {
                let _ = std::fs::write(f, list.join("\n") + "\n");
            }
        }
    }

    pub fn stats(&self) -> PeerStats {
        let g = self.inner.lock().unwrap();
        let now = Instant::now();
        PeerStats {
            known: g.addrs.len(),
            connected: g.conns.values().sum(),
            paused: g.paused.values().filter(|t| now < **t).count(),
            connects: g.connects,
            drops: g.drops,
        }
    }
}

/// The addresses of an `addr` answer worth keeping: public IPv4 on the chain's own port, as "ip:port".
pub fn usable(addrs: &[(std::net::SocketAddr, u32)], port: u16) -> Vec<String> {
    addrs
        .iter()
        .filter(|(a, _)| a.is_ipv4() && a.port() == port && arcade_chain::p2p::public_ip(&a.ip()))
        .map(|(a, _)| a.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(n: usize, per_peer: usize) -> Arc<PeerBook> {
        PeerBook::new((0..n).map(|i| format!("10.0.0.{i}:1")).collect(), per_peer, 10, Duration::from_millis(200))
    }

    #[test]
    fn at_most_per_peer_connections_to_one_peer() {
        let b = book(2, 1);
        let l1 = b.take(0).unwrap();
        let l2 = b.take(0).unwrap();
        assert_ne!(l1.addr(), l2.addr()); // the second goes elsewhere
        assert!(b.take(0).is_none()); // both busy: the thread waits
        drop(l1);
        assert!(b.take(0).is_some()); // given back: free again
        let b = book(1, 2);
        let (_a, _b2) = (b.take(0).unwrap(), b.take(0).unwrap());
        assert!(b.take(0).is_none());
    }

    #[test]
    fn an_unreachable_peer_rests() {
        let b = book(1, 1);
        let mut l = b.take(0).unwrap();
        l.failed(); // never came up
        drop(l);
        assert!(b.take(0).is_none()); // resting
        assert_eq!(b.stats().paused, 1);
        std::thread::sleep(Duration::from_millis(250));
        assert!(b.take(0).is_some()); // rested
    }

    #[test]
    fn a_peer_that_dropped_a_working_connection_does_not_rest() {
        let b = book(1, 1);
        let mut l = b.take(0).unwrap();
        l.connected();
        l.failed(); // Core evicted us: nothing personal
        drop(l);
        assert!(b.take(0).is_some()); // the only address: Core's fallback takes it again
        let s = b.stats();
        assert_eq!((s.connects, s.drops, s.paused), (1, 1, 0));
    }

    #[test]
    fn a_dropped_peer_is_tried_again_only_after_ten_minutes_while_others_are_free() {
        let b = PeerBook::new(vec!["1.1.1.1:1".into(), "2.2.2.2:1".into()], 1, 10, Duration::ZERO);
        let mut l = b.take_addr("1.1.1.1:1").unwrap();
        l.connected();
        l.failed(); // evicted
        drop(l);
        // 1 was attempted just now: the next connection goes to 2, wherever the thread starts
        let l2 = b.take(0).unwrap();
        assert_eq!(l2.addr(), "2.2.2.2:1");
        drop(l2);
        // both attempted just now: the one attempted longest ago (Core's fallback after 30 draws)
        b.tried_ago("1.1.1.1:1", Duration::from_secs(5));
        assert_eq!(b.take(1).unwrap().addr(), "1.1.1.1:1");
        // ten minutes after its last attempt 1 is an ordinary candidate again (and as the proven one goes first)
        b.tried_ago("1.1.1.1:1", RETRY_AFTER);
        b.tried_ago("2.2.2.2:1", Duration::from_secs(1));
        assert_eq!(b.take(1).unwrap().addr(), "1.1.1.1:1");
    }

    #[test]
    fn a_second_connection_to_a_live_peer_is_no_re_attempt() {
        // per_peer 2 (Kotia downloads): while the first connection lives, a second may go to the same peer at once
        let b = PeerBook::new(vec!["1.1.1.1:1".into(), "2.2.2.2:1".into()], 2, 10, Duration::ZERO);
        let l1 = b.take_addr("1.1.1.1:1").unwrap();
        l1.connected();
        b.tried_ago("2.2.2.2:1", Duration::from_secs(1)); // 2 was just dropped
        assert_eq!(b.take(1).unwrap().addr(), "1.1.1.1:1");
    }

    #[test]
    fn a_peer_that_sent_something_wrong_rests() {
        let b = book(1, 1);
        let mut l = b.take(0).unwrap();
        l.connected();
        l.bad();
        drop(l);
        assert!(b.take(0).is_none());
        assert_eq!(b.stats().paused, 1);
    }

    #[test]
    fn a_good_connection_given_back_does_not_rest() {
        let b = book(1, 1);
        let l = b.take(0).unwrap();
        drop(l);
        assert!(b.take(0).is_some());
        assert_eq!(b.stats().drops, 0);
    }

    #[test]
    fn a_peer_that_worked_comes_first_then_untried_ones() {
        let b = PeerBook::new(vec!["1.1.1.1:1".into(), "2.2.2.2:1".into(), "3.3.3.3:1".into()], 1, 10, Duration::ZERO);
        // 3 has worked before
        let l = b.take_addr("3.3.3.3:1").unwrap();
        l.connected();
        drop(l);
        // 1 was tried and never answered (no pause here: pause 0)
        let mut l = b.take_addr("1.1.1.1:1").unwrap();
        l.failed();
        drop(l);
        // both attempts were long ago (RETRY_AFTER): the order of the tiers decides
        b.tried_ago("3.3.3.3:1", RETRY_AFTER);
        b.tried_ago("1.1.1.1:1", RETRY_AFTER);
        let l1 = b.take(0).unwrap();
        assert_eq!(l1.addr(), "3.3.3.3:1"); // the proven one, wherever the thread starts
        let l3 = b.take(0).unwrap(); // 3 is busy now (per_peer 1): next is the untried 2, not the failed 1
        assert_eq!(l3.addr(), "2.2.2.2:1");
    }

    #[test]
    fn a_dead_address_leaves_the_book_and_does_not_come_back() {
        let b = PeerBook::new(vec!["1.1.1.1:1".into(), "9.9.9.9:1".into()], 1, 10, Duration::ZERO);
        for _ in 0..2 {
            let mut l = b.take_addr("9.9.9.9:1").unwrap();
            l.failed(); // never up
            drop(l);
        }
        assert_eq!(b.addrs(), vec!["1.1.1.1:1".to_string()]);
        assert_eq!(b.add(["9.9.9.9:1".to_string()]), 0); // addr brings it again: not taken
        // a peer that once worked is never taken out for misses
        let l = b.take_addr("1.1.1.1:1").unwrap();
        l.connected();
        drop(l);
        for _ in 0..3 {
            let mut l = b.take_addr("1.1.1.1:1").unwrap();
            l.failed();
            drop(l);
        }
        assert_eq!(b.addrs().len(), 1);
    }

    #[test]
    fn take_addr_and_rotation() {
        let b = book(3, 1);
        let l = b.take_addr("10.0.0.1:1").unwrap();
        assert!(b.take_addr("10.0.0.1:1").is_none());
        assert!(b.take_addr("10.9.9.9:1").is_none()); // not known
        assert_eq!(b.take(1).unwrap().addr(), "10.0.0.2:1"); // from position 1 on, 1 is busy
        drop(l);
    }

    #[test]
    fn new_addresses_up_to_max_and_no_doubles() {
        let b = PeerBook::new(vec!["1.1.1.1:9".into(), "1.1.1.1:9".into()], 1, 3, Duration::ZERO);
        assert_eq!(b.stats().known, 1);
        assert_eq!(b.add(["1.1.1.1:9".to_string(), "2.2.2.2:9".to_string(), "3.3.3.3:9".to_string(), "4.4.4.4:9".to_string()]), 2);
        assert_eq!(b.stats().known, 3);
        assert!(!b.want_discovery()); // full
    }

    #[test]
    fn only_public_ipv4_on_the_chain_port() {
        let a = |s: &str| (s.parse::<std::net::SocketAddr>().unwrap(), 0u32);
        let got = usable(&[a("8.8.8.8:19335"), a("8.8.8.8:1"), a("10.0.0.1:19335"), a("127.0.0.1:19335"), a("[2001:4860::1]:19335")], 19335);
        assert_eq!(got, vec!["8.8.8.8:19335".to_string()]);
    }

    #[test]
    fn good_peers_kept_over_restart() {
        let dir = std::env::temp_dir().join(format!("peers-good-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("peers.good");
        let _ = std::fs::remove_file(&f);
        // run 1: b comes up, c never answers
        let book = PeerBook::new(vec!["a:1".into(), "b:1".into(), "c:1".into()], 1, 8, Duration::ZERO);
        assert_eq!(book.remember_in(&f), 0);
        let l = book.take_addr("b:1").unwrap();
        l.connected();
        drop(l);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "b:1\n");
        // run 2: b is first and good; d is in the file too but dead now: two misses and it leaves, the file with it
        std::fs::write(&f, "b:1\nd:1\n").unwrap();
        let book = PeerBook::new(vec!["a:1".into(), "c:1".into()], 1, 8, Duration::ZERO);
        assert_eq!(book.remember_in(&f), 2);
        assert_eq!(book.addrs()[0], "b:1");
        assert_eq!(book.take(0).unwrap().addr(), "b:1");
        for _ in 0..2 {
            let mut l = book.take_addr("d:1").unwrap();
            l.failed();
        }
        assert!(!book.addrs().contains(&"d:1".to_string()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "b:1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn our_own_address_is_never_taken_in() {
        // relay.rs forgets our own public address as soon as peers agree on it (2026-12-04); addr then brings it in vain
        let b = PeerBook::new(vec!["1.2.3.4:46174".into()], 1, 100, Duration::from_secs(60));
        b.forget("84.174.251.125:46174");
        assert_eq!(b.add(vec!["84.174.251.125:46174".to_string(), "5.6.7.8:46174".to_string()]), 1);
        assert_eq!(b.addrs(), vec!["1.2.3.4:46174".to_string(), "5.6.7.8:46174".to_string()]);
    }

    #[test]
    fn forgotten_peer_leaves_and_stays_out() {
        let dir = std::env::temp_dir().join(format!("peers-forget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("peers.good");
        std::fs::write(&f, "a:1\nb:1\n").unwrap();
        let book = PeerBook::new(vec!["c:1".into()], 1, 8, Duration::ZERO);
        book.remember_in(&f);
        book.forget("a:1");
        assert!(!book.addrs().contains(&"a:1".to_string()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "b:1\n");
        assert_eq!(book.add(vec!["a:1".to_string()]), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fixed_peer_that_left_as_dead_comes_back_one_from_addr_does_not() {
        let book = PeerBook::new(vec!["fix:1".into(), "fix:2".into()], 1, 8, Duration::ZERO);
        book.add(vec!["learned:1".to_string()]);
        for a in ["fix:1", "learned:1"] {
            for _ in 0..2 {
                let mut l = book.take_addr(a).unwrap();
                l.failed();
            }
        }
        assert_eq!(book.addrs(), vec!["fix:2".to_string()]);
        // not yet: the round has not come
        PeerBook::revive(&mut book.inner.lock().unwrap(), Instant::now(), REVIVE);
        assert!(!book.addrs().contains(&"fix:1".to_string()));
        // the round: the fixed one is back with a clean slate, the learned one stays out (and addr cannot bring it)
        PeerBook::revive(&mut book.inner.lock().unwrap(), Instant::now(), Duration::ZERO);
        assert!(book.addrs().contains(&"fix:1".to_string()));
        assert!(!book.addrs().contains(&"learned:1".to_string()));
        assert_eq!(book.add(vec!["learned:1".to_string()]), 0);
    }

    #[test]
    fn a_peer_that_gives_nothing_rests_longer_each_time() {
        // 46.246.92.40 on Litecoin main (2026-11-30): connection up, request, closed at once with no block
        let b = book(1, 1);
        let empty = |b: &Arc<PeerBook>| {
            let mut l = b.take(0).unwrap();
            l.connected();
            l.empty();
        };
        empty(&b);
        assert!(b.take(0).is_none()); // rests (pause 200 ms) although the connection was up
        std::thread::sleep(Duration::from_millis(250));
        empty(&b); // second in a row: 400 ms
        std::thread::sleep(Duration::from_millis(250));
        assert!(b.take(0).is_none());
        std::thread::sleep(Duration::from_millis(200));
        let mut l = b.take(0).unwrap();
        l.connected();
        l.delivered(); // one block came: the run is over
        l.empty(); // and a later drop on this connection is an ordinary one
        drop(l);
        assert!(b.take(0).is_some());
        assert!(b.inner.lock().unwrap().empty.is_empty());
    }

    #[test]
    fn the_rest_for_empty_answers_has_a_ceiling() {
        let b = PeerBook::new(vec!["a:1".to_string()], 1, 10, Duration::from_secs(10));
        b.inner.lock().unwrap().empty.insert("a:1".to_string(), 40);
        let mut l = b.take(0).unwrap();
        l.connected();
        l.empty();
        drop(l);
        let until = *b.inner.lock().unwrap().paused.get("a:1").unwrap();
        assert!(until <= Instant::now() + EMPTY_MAX);
        assert!(until > Instant::now() + EMPTY_MAX - Duration::from_secs(5));
    }

    #[test]
    fn a_peer_forgotten_while_connected_does_not_come_back_as_good() {
        let dir = std::env::temp_dir().join(format!("peers-forget-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("peers.good");
        let b = PeerBook::new(vec!["a:1".to_string(), "b:1".to_string()], 1, 10, Duration::from_millis(200));
        b.remember_in(&f);
        let l = b.take_addr("a:1").unwrap();
        l.connected();
        b.forget("a:1"); // no MWEB: found out on this very connection
        drop(l);
        assert!(!b.inner.lock().unwrap().good.contains("a:1"));
        assert!(!std::fs::read_to_string(&f).unwrap_or_default().contains("a:1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
