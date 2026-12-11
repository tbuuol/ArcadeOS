//! What every chain does the same: find peers, follow the best chain's headers (proof of work on all cores, then the
//! rules that need the chain under them), and put the raw blocks on disk, checked only against their headers
//! (parses, merkle root, shape). Nothing here knows a coin: the parameters come in as data (`ChainParams`).
//!
//! Threads per chain: one for the headers, a few downloaders, one writer that puts blocks to disk in order. The
//! memory they hold (blocks in flight) is counted in the process' one pool; the init slot says whether this chain
//! may do its first big download now.

use crate::config::ChainConf;
use crate::log::log;
use crate::module::Progress;
use crate::peers::{Lease, PeerBook};
use crate::ram::Pool;
use crate::slot::InitSlot;

/// Litecoin's service bit for a node that serves blocks and transactions with their MWEB data (protocol.h NODE_MWEB)
const NODE_MWEB: u64 = 1 << 24;

use crate::store::ChainStore;
use arcade_chain::p2p::{HeaderEntry, Peer};
use arcade_chain::params::{check_auxpow_rules, check_context, rule_version, too_easy, ChainParams, PowCheck, MEDIAN_TIME_SPAN};
use arcade_chain::pow::{meets_target, pow_hash, target_from_bits, try_pow_hash, PowAlgo, U256};
use arcade_chain::{Block, Hash256, Header};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Blocks the downloaders may run ahead of what is on disk.
/// Live: how long one header peer may answer "nothing newer" before the next peer is asked (2026-12-04).
const HEADER_PEER_QUIET: Duration = Duration::from_secs(600);

/// Live, the header peer answered "nothing newer": Some(reason) when the next peer is to be asked instead. Peers tell a
/// height above our headers (network, the median of their versions): this one is behind or stuck, and its answer must
/// not confirm our tip. Or it has had nothing newer for HEADER_PEER_QUIET: another one is asked all the same.
fn leave_header_peer(network: Option<u32>, htip: u32, quiet_for: Duration) -> Option<String> {
    if let Some(n) = network.filter(|n| *n > htip) {
        return Some(format!("nothing newer, but peers tell height {n}"));
    }
    if quiet_for >= HEADER_PEER_QUIET {
        return Some(format!("nothing newer for {} min", HEADER_PEER_QUIET.as_secs() / 60));
    }
    None
}
const WINDOW: u32 = 4000;
/// Free pool memory a downloader wants before it asks for the next batch.
const MIN_ROOM: u64 = 8 << 20;
/// A branch with only as much work as ours replaces it when the next block of ours did not come for this long ...
const STALL_AFTER: Duration = Duration::from_secs(300);
/// ... from this many different peers (tBTC 2026-12-02: headers 164389..164393 of a sibling branch whose blocks no peer
/// had; the network's branch with the same work was ignored, so the chain stood at 164388 although its blocks were there)
const STALL_PEERS: usize = 3;
/// Live: new blocks up to this many above what is on disk come over the lasting connection that announced their headers
/// (net.rs, plan /state/log/header-relay-plan-2026-12-11.md); further behind, the downloaders fetch as before
pub(crate) const RELAY_BLOCKS: u32 = 16;
/// ... and for this long after such headers came, the downloaders leave the new heights to that connection
const RELAY_HOLD: Duration = Duration::from_secs(2);

/// What became of headers a lasting connection brought (`Chain::headers_from_peer`)
#[derive(Debug, PartialEq)]
pub(crate) enum Relayed {
    /// on the best chain now (`tip`); `full`: a whole answer of 2000, more are coming
    Applied { tip: u32, full: bool },
    /// the first one's parent is unknown here: we are further behind, ask that peer with our locator
    NotConnected,
    /// nothing to do here (Init, or nothing new)
    Ignored,
    /// a header broke the proof of work or a rule: the peer is wrong
    Bad(String),
}

struct Sched {
    next: u32,
    requeue: VecDeque<Vec<(u32, Hash256)>>,
    /// headers came over a lasting connection at this time: the new heights are its to fetch for RELAY_HOLD
    relay_hold: Option<Instant>,
}

/// The next height to put on disk did not come: since when, and from which peers.
struct Stall {
    height: u32,
    since: Instant,
    peers: HashSet<SocketAddr>,
}

enum Msg {
    Block { height: u32, id: Hash256, ok: Result<(), String>, raw: Vec<u8> },
}

pub struct Chain {
    /// itself, for the answers of our outbound connections (`serving`)
    me: std::sync::Weak<Chain>,
    pub name: String,
    pub params: &'static ChainParams,
    pub store: Arc<ChainStore>,
    pub progress: Arc<Progress>,
    mem: Arc<Pool>,
    slot: Arc<InitSlot>,
    /// the peers and who may connect to which (peers.rs)
    book: Arc<PeerBook>,
    /// the lasting peer connections for transactions and block announcements (net.rs); in Live also new headers and blocks
    pub net: Arc<crate::net::Net>,
    downloaders: usize,
    batch: u32,
    /// Init: the next height whose header gets its proof of work checked (samples), and the range of the gap
    next_sample: std::sync::atomic::AtomicU32,
    sample_gap: (u32, u32),
    /// when the state was last written (headers stream: at most every 10 s)
    last_persist: Mutex<Instant>,
    /// one change of the header chain at a time
    hdr: Mutex<()>,
    sched: Mutex<Sched>,
    cv: Condvar,
    block_hint: AtomicBool,
    peer_heights: Mutex<VecDeque<u32>>,
    /// A downloader had blocks to fetch and found no free peer (all at per_peer or resting). The relay gives its
    /// connections up while this holds and blocks are missing (Kotia 2026-12-01: one live peer, per_peer 3, header 1 +
    /// relay 2 = 3; the downloaders never got a place, silently, for 11 hours).
    starved: AtomicBool,
    /// when "no free peer" was last logged (once, then every 5 minutes)
    starved_logged: Mutex<Option<Instant>>,
    /// the next height to put on disk that peers did not give us (a branch of as much work may then replace ours)
    stall: Mutex<Option<Stall>>,
    /// to the writer: blocks fetched over the lasting connections (net.rs) go the same way as the downloaders'
    to_writer: Mutex<Option<Sender<Msg>>>,
}

/// The proof of work of a header (its own hash, or its AuxPoW parent's): the expensive part, done in parallel.
pub fn pow_ok(params: &ChainParams, id: &Hash256, e: &HeaderEntry) -> Result<(), String> {
    let h = &e.header;
    if params.format.has_auxpow(h) {
        let a = e.auxpow.as_ref().ok_or("AuxPoW flag without data")?;
        let chain_id = params.auxpow_chain_id.unwrap_or(h.chain_id());
        a.check(*id, chain_id, params.auxpow_strict_chain_id).map_err(|x| x.to_string())?;
        if !meets_target(&pow_hash(PowAlgo::Scrypt, &a.parent.encode()), h.bits) {
            return Err("AuxPoW parent misses its target".into());
        }
        return Ok(());
    }
    let algo = params.pow.algo(h.version, u32::MAX).ok_or("unknown mining algorithm")?;
    let Some(algo) = algo else { return Ok(()) };
    match try_pow_hash(algo, &h.encode()) {
        Some(ph) if meets_target(&ph, h.bits) => Ok(()),
        Some(_) if matches!(params.pow, arcade_chain::pow::PowRule::PowThenStake { .. }) => Ok(()),
        Some(_) => Err("proof of work misses its target".into()),
        None => Ok(()),
    }
}

/// The rules that need the chain under a header: link, checkpoint, bits, version, difficulty, time.
/// `at(h)`: (bits, time) of the block at height h on the branch the header builds on (for the exact difficulty,
/// arcade_chain::retarget: Bitcoin and Litecoin chains, testnet minimum-difficulty rule, BIP94).
pub fn header_rules(p: &ChainParams, h: &Header, parent: &Header, height: u32, below: &[Header], at: &dyn Fn(u32) -> Option<(u32, u32)>) -> Result<(), String> {
    if h.prev != p.block_id(parent) {
        return Err("does not build on its parent".into());
    }
    if let Some(cp) = p.checkpoint_at(height) {
        if p.block_id(h) != cp {
            return Err("not the checkpoint's block".into());
        }
    }
    match target_from_bits(h.bits) {
        Some(t) if t != U256::ZERO => {}
        _ => return Err("bad bits".into()),
    }
    check_auxpow_rules(p, h, height).map_err(|e| e.to_string())?;
    if let Some(br) = p.block_rules.filter(|b| b.enforced) {
        let (got, want) = (rule_version(p, h.version), (br.min_version)(height));
        if got < want {
            return Err(format!("block version {got} too old (bad-version, at least {want})"));
        }
        if let Some(Err(why)) = br.version_rule.map(|f| f(height, h.version)) {
            return Err(why);
        }
    }
    p.pow.algo(h.version, height).ok_or("unknown mining algorithm")?;
    if p.max_easier && too_easy(p, h.bits, parent.bits) {
        return Err("difficulty drops too far".into());
    }
    arcade_chain::retarget::check(p, height, h.bits, h.time, at)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    check_context(p, h, height, below, now).map_err(|e| e.to_string())
}

/// What can be checked of a block alone: it parses, its id, merkle root and shape, its AuxPoW.
pub fn check_raw(params: &ChainParams, id: Hash256, raw: &[u8]) -> Result<(), String> {
    let b = Block::parse_with(raw, &params.format).map_err(|e| format!("does not parse: {e}"))?;
    if b.id != id {
        return Err("id differs".into());
    }
    arcade_chain::params::check_block_body(params, &b).map_err(|e| e.to_string())?;
    if let Some(a) = &b.auxpow {
        let chain_id = params.auxpow_chain_id.unwrap_or(b.header.chain_id());
        a.check(id, chain_id, params.auxpow_strict_chain_id).map_err(|x| x.to_string())?;
        if !meets_target(&pow_hash(PowAlgo::Scrypt, &a.parent.encode()), b.header.bits) {
            return Err("AuxPoW parent misses its target".into());
        }
    }
    Ok(())
}

impl Chain {
    pub fn open(
        name: &str, params: &'static ChainParams, dir: &std::path::Path, conf: &ChainConf, mem: Arc<Pool>, slot: Arc<InitSlot>, progress: Arc<Progress>,
    ) -> Result<Arc<Chain>, String> {
        let store = Arc::new(ChainStore::open(dir)?);
        let (mut htip, mut stored, mut live, mut live_at) = store.read_state();
        // genesis is height 0; it is not downloaded
        match store.id_at(0) {
            Some(id) if id == params.genesis_hash() => {}
            _ => {
                let g = params.genesis_header().ok_or("this chain's genesis header is not in its parameters")?;
                store.put_header(0, &params.genesis_hash(), &g)?;
                htip = 0;
                live = false;
                live_at = 0;
                stored = 0;
            }
        }
        // what the state claims must be on disk; else go back to what is
        while htip > 0 && store.id_at(htip).is_none() {
            htip -= 1;
        }
        stored = stored.min(htip);
        while stored > 0 && store.block(stored).is_none() {
            stored -= 1;
        }
        store.load_ids(htip);
        progress.htip.store(htip, Ordering::SeqCst);
        progress.stored.store(stored, Ordering::SeqCst);
        progress.live.store(live, Ordering::SeqCst);
        progress.live_at.store(live_at, Ordering::SeqCst);
        let peers = match conf.get("peers") {
            Some(p) => p.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            None => default_peers(params),
        };
        // at most per_peer connections to one peer (3), an unreachable or bad peer rests peer_pause_s (10), more peers from
        // addr up to max_peers (64)
        let book = PeerBook::new(peers, conf.get_u64("per_peer", 3) as usize, conf.get_u64("max_peers", 64) as usize,
            Duration::from_secs(conf.get_u64("peer_pause_s", 10)));
        // peers that worked are kept next to the core's files: after a restart the threads go to them first
        let kept = book.remember_in(&dir.join("peers.good"));
        if kept > 0 {
            log(name, &format!("{kept} good peers from the last run"));
        }
        let (outbound, block_relay) = (conf.get_u64("outbound", crate::net::OUTBOUND as u64) as usize, conf.get_u64("block_relay", crate::net::BLOCK_RELAY as u64) as usize);
        Ok(Arc::new_cyclic(|me| Chain {
            net: crate::net::Net::new(me.clone(), name, params.magic, &book, outbound, block_relay),
            me: me.clone(),
            name: name.to_string(),
            params,
            store,
            progress,
            mem,
            slot,
            book,
            downloaders: conf.get_u64("downloaders", 6) as usize,
            batch: conf.get_u64("batch", 64) as u32,
            next_sample: std::sync::atomic::AtomicU32::new(0),
            sample_gap: (conf.get_u64("pow_sample_min", 420_000) as u32, conf.get_u64("pow_sample_max", 500_000).max(conf.get_u64("pow_sample_min", 420_000)) as u32),
            last_persist: Mutex::new(Instant::now()),
            hdr: Mutex::new(()),
            sched: Mutex::new(Sched { next: stored + 1, requeue: VecDeque::new(), relay_hold: None }),
            cv: Condvar::new(),
            block_hint: AtomicBool::new(false),
            peer_heights: Mutex::new(VecDeque::new()),
            starved: AtomicBool::new(false),
            starved_logged: Mutex::new(None),
            stall: Mutex::new(None),
            to_writer: Mutex::new(None),
        }))
    }

    fn log(&self, s: &str) {
        log(&self.name, s);
    }

    fn stopping(&self) -> bool {
        self.progress.stop.load(Ordering::Relaxed)
    }

    pub fn htip(&self) -> u32 {
        self.progress.htip.load(Ordering::SeqCst)
    }

    pub fn stored(&self) -> u32 {
        self.progress.stored.load(Ordering::SeqCst)
    }

    pub fn persist(&self) {
        if let Err(e) = self.store.write_state(self.htip(), self.stored(), self.progress.live.load(Ordering::SeqCst), self.progress.live_at.load(Ordering::SeqCst)) {
            self.log(&format!("state not written: {e}"));
        }
    }

    /// `persist`, but at most every 10 s.
    fn persist_now_and_then(&self) {
        let mut t = self.last_persist.lock().unwrap();
        if t.elapsed() >= Duration::from_secs(10) {
            *t = Instant::now();
            drop(t);
            self.persist();
        }
    }

    /// The network's height: the median of what the last peers told (three at least).
    pub fn network_height(&self) -> Option<u32> {
        let mut v: Vec<u32> = self.peer_heights.lock().unwrap().iter().copied().collect();
        if v.len() < 3 {
            return None;
        }
        v.sort_unstable();
        Some(v[v.len() / 2].max(self.htip()))
    }

    // ---- stages: Init (headers, then blocks, one after the other) -> Live -> Synchron ----

    pub fn is_live(&self) -> bool {
        self.progress.live.load(Ordering::SeqCst)
    }

    pub fn stage(&self) -> crate::module::Stage {
        self.progress.stage()
    }

    /// In Init: which phase ("headers", "blocks"); None once Live.
    pub fn init_phase_name(&self) -> Option<&'static str> {
        if self.is_live() {
            None
        } else if self.in_blocks_phase() {
            Some("blocks")
        } else {
            Some("headers")
        }
    }

    fn in_headers_phase(&self) -> bool {
        !self.is_live() && self.progress.init_phase.load(Ordering::SeqCst) == 0
    }

    fn in_blocks_phase(&self) -> bool {
        !self.is_live() && self.progress.init_phase.load(Ordering::SeqCst) == 1
    }

    /// The header thread got no more headers. Init, headers phase: if the blocks are on disk up to the headers
    /// already, the chain goes Live; else the blocks phase up to these headers begins. Live: nothing to decide.
    fn headers_caught_up(&self) {
        if !self.in_headers_phase() {
            return;
        }
        let (htip, stored) = (self.htip(), self.stored());
        if htip > 0 && stored >= htip {
            self.progress.live_at.store(htip, Ordering::SeqCst);
            self.progress.live.store(true, Ordering::SeqCst);
            self.slot.release(&self.name);
            self.log(&format!("init done: headers and blocks are at height {htip}; Live, the module may index now"));
            self.persist();
            self.wake();
            return;
        }
        if htip == 0 {
            return;
        }
        self.log(&format!("init: headers phase done at {htip} (the peers have no more); blocks phase {}..{htip}", stored + 1));
        self.progress.phase_target.store(htip, Ordering::SeqCst);
        self.progress.init_phase.store(1, Ordering::SeqCst);
        self.wake();
    }

    /// Init, blocks phase: the blocks are on disk up to the target -> headers again (the peers may have found more).
    fn blocks_phase_done(&self) {
        if !self.in_blocks_phase() || self.stored() < self.progress.phase_target.load(Ordering::SeqCst) {
            return;
        }
        self.log(&format!("init: blocks phase done, {} blocks on disk; headers phase again", self.stored()));
        self.progress.init_phase.store(0, Ordering::SeqCst);
        self.block_hint.store(true, Ordering::SeqCst);
        self.wake();
    }

    /// Init, headers phase: ask up to 5 peers (this one counted) whether they have headers past our tip; true when more
    /// than half of those that answered, at least 2, have none.
    fn peers_agree(&self, loc: &[Hash256], this: &str) -> bool {
        let (mut answered, mut none) = (1u32, 1u32); // the header peer itself had nothing new
        for a in self.book.addrs().iter().filter(|a| a.as_str() != this).take(8) {
            if answered >= 5 || self.stopping() {
                break;
            }
            // only a peer with room (per_peer), and not one that is resting
            let Some(mut lease) = self.book.take_addr(a) else { continue };
            let Ok(mut p) = self.connect_peer(a, Duration::from_secs(5), false) else {
                lease.failed();
                continue;
            };
            if self.is_us(&p) {
                continue;
            }
            lease.connected();
            let _ = p.set_read_timeout(Duration::from_secs(20));
            match p.get_headers(loc) {
                Ok(e) => {
                    answered += 1;
                    if e.is_empty() {
                        none += 1;
                    }
                }
                Err(_) => continue,
            }
        }
        self.log(&format!("init: {none} of {answered} peers asked have no newer headers"));
        none >= 2 && none * 2 > answered
    }

    /// A height a peer told in its version (header, relay and incoming connections), for network_height().
    pub(crate) fn note_peer_height(&self, h: i32) {
        if h <= 0 {
            return;
        }
        let mut q = self.peer_heights.lock().unwrap();
        q.push_back(h as u32);
        while q.len() > 15 {
            q.pop_front();
        }
    }

    /// The peers this chain knows.
    pub fn peers(&self) -> Vec<String> {
        self.book.addrs()
    }

    /// Who may connect to which peer (the sync's connections; net.rs has a book of its own).
    pub fn book(&self) -> &Arc<PeerBook> {
        &self.book
    }

    /// Something told of a new block (the relay heard an inv): the header thread asks again now.
    pub fn hint_block(&self) {
        self.block_hint.store(true, Ordering::SeqCst);
    }

    /// A downloader with work found no free peer: logged once, then every 5 minutes.
    fn note_starved(&self, task: &[(u32, Hash256)]) {
        self.starved.store(true, Ordering::SeqCst);
        let mut last = self.starved_logged.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(300)) {
            *last = Some(Instant::now());
            let st = self.book.stats();
            let from = task.first().map(|t| t.0).unwrap_or(0);
            self.log(&format!(
                "blocks: no free peer for blocks from {from} on ({} known, {} connections in use, {} resting, at most {} per peer)",
                st.known, st.connected, st.paused, self.book.per_peer
            ));
        }
    }

    /// Init: is the header at `height` one of the samples whose proof of work is checked? The first header asked is one,
    /// then one at a random distance of sample_gap (420,000-500,000) after each sample.
    fn sample_due(&self, height: u32) -> bool {
        let next = self.next_sample.load(Ordering::SeqCst);
        if height < next {
            return false;
        }
        let (lo, hi) = self.sample_gap;
        self.next_sample.store(height + gap_between(lo, hi, height), Ordering::SeqCst);
        true
    }

    pub fn wake(&self) {
        self.cv.notify_all();
        self.progress.wake();
    }

    /// Block locator from the best header: the last ten, then doubling steps, then genesis.
    pub(crate) fn locator(&self) -> Vec<Hash256> {
        let mut h = self.htip() as i64;
        let (mut v, mut step) = (Vec::new(), 1i64);
        while h > 0 {
            if let Some(id) = self.store.id_at(h as u32) {
                v.push(id);
            }
            if v.len() >= 10 {
                step *= 2;
            }
            h -= step;
        }
        v.push(self.params.genesis_hash());
        v
    }

    // ---- scheduling the downloads ----

    /// The next blocks to download: within the headers, at most WINDOW ahead of what is on disk, while the pool has
    /// room for this chain, and only if the init slot lets this chain download now. None when stopping; an empty list
    /// when `wait` passed without work (the caller lets go of its connection meanwhile).
    fn next_task(&self, n: u32, wait: Duration) -> Option<Vec<(u32, Hash256)>> {
        let until = Instant::now() + wait;
        let mut s = self.sched.lock().unwrap();
        loop {
            if self.stopping() {
                return None;
            }
            if let Some(t) = s.requeue.pop_front() {
                return Some(t);
            }
            let (stored, htip) = (self.stored(), self.htip());
            s.next = s.next.max(stored + 1);
            let mut limit = htip.min(stored + WINDOW);
            // Init: blocks only in the blocks phase, up to the headers of that moment, and only for the chain that
            // holds the init slot. Live: follow the headers, no slot.
            let may = if self.is_live() {
                // a lasting connection that just brought the headers fetches their blocks first (RELAY_HOLD)
                s.relay_hold.is_none_or(|t| t.elapsed() >= RELAY_HOLD)
            } else if self.in_blocks_phase() {
                limit = limit.min(self.progress.phase_target.load(Ordering::SeqCst));
                self.slot.try_take(&self.name)
            } else {
                false
            };
            if may && s.next <= limit && self.mem.room(&self.name) >= MIN_ROOM {
                let end = (s.next + n - 1).min(limit);
                let t: Vec<(u32, Hash256)> = (s.next..=end).filter_map(|h| self.store.id_at(h).map(|id| (h, id))).collect();
                s.next = end + 1;
                if !t.is_empty() {
                    return Some(t);
                }
            }
            if Instant::now() >= until {
                return Some(Vec::new());
            }
            s = self.cv.wait_timeout(s, Duration::from_millis(500)).unwrap().0;
        }
    }

    /// Ask again for heights that did not come. Always with the id the best chain has at that height NOW: a task asked
    /// before a reorg carries ids of the old branch, which peers ignore (Core sends no notfound for an unknown block),
    /// so requeueing those ids would ask for them forever (tBTC 2026-12-01: stuck at 164264 after a reorg).
    pub(crate) fn requeue(&self, t: Vec<(u32, Hash256)>) {
        let stored = self.stored();
        let t: Vec<_> = t.into_iter().filter(|x| x.0 > stored).filter_map(|(h, _)| self.store.id_at(h).map(|id| (h, id))).collect();
        if !t.is_empty() {
            self.sched.lock().unwrap().requeue.push_back(t);
        }
        self.cv.notify_all();
    }

    /// A block that came for `height` with `id`, which the best chain no longer has there (a reorg while it was asked
    /// for): the height is asked again with the id it has now, unless the right block already waits in `pending`.
    fn ask_again_if_stale(&self, height: u32, id: Hash256, pending: &BTreeMap<u32, (Hash256, Vec<u8>)>) {
        let now = self.store.id_at(height);
        if height <= self.stored() || now.is_none() || now == Some(id) {
            return;
        }
        if pending.get(&height).is_some_and(|(p, _)| Some(*p) == now) {
            return;
        }
        self.requeue(vec![(height, id)]);
    }

    /// A peer was asked for `missed` and did not give them. Counted only for the next height to put on disk: that one
    /// holds everything above it.
    fn note_missing(&self, missed: &[(u32, Hash256)], peer: SocketAddr) {
        let h = self.stored() + 1;
        if !missed.iter().any(|x| x.0 == h) {
            return;
        }
        let mut st = self.stall.lock().unwrap();
        if st.as_ref().is_none_or(|s| s.height != h) {
            *st = Some(Stall { height: h, since: Instant::now(), peers: HashSet::new() });
        }
        st.as_mut().unwrap().peers.insert(peer);
    }

    /// The height our chain stands at, if its block did not come for STALL_AFTER from STALL_PEERS different peers;
    /// with the time and the number of peers for the log.
    fn stalled(&self) -> Option<(u32, Duration, usize)> {
        let st = self.stall.lock().unwrap();
        let s = st.as_ref()?;
        (s.height == self.stored() + 1 && s.since.elapsed() >= STALL_AFTER && s.peers.len() >= STALL_PEERS)
            .then(|| (s.height, s.since.elapsed(), s.peers.len()))
    }

    /// The best chain changed from `from` up: what was scheduled there belonged to the old chain.
    fn reset_from(&self, from: u32) {
        let mut s = self.sched.lock().unwrap();
        s.next = s.next.min(from);
        for t in s.requeue.iter_mut() {
            t.retain(|x| x.0 < from);
        }
        s.requeue.retain(|t| !t.is_empty());
        self.cv.notify_all();
    }

    // ---- headers ----

    fn below(&self, height: u32) -> Vec<Header> {
        (0..MEDIAN_TIME_SPAN as u32).take_while(|i| *i < height).filter_map(|i| self.store.header(height - 1 - i).map(|x| x.1)).collect()
    }

    fn work_of(&self, bits: u32) -> U256 {
        self.params.header_work(bits, PowCheck::Verified)
    }

    /// Put checked headers on the best chain (link, rules, more work wins a reorg). Returns the new tip.
    pub(crate) fn apply_headers(&self, batch: Vec<(Hash256, HeaderEntry)>) -> Result<u32, String> {
        let _g = self.hdr.lock().unwrap();
        let st = &self.store;
        let htip = self.htip();
        let first = &batch[0].1.header;
        let fork = if st.id_at(htip) == Some(first.prev) { htip } else { st.height_of(&first.prev).ok_or("the headers do not connect to our chain")? };
        // skip what we already have on the best chain
        let mut skip = 0;
        while skip < batch.len() && st.id_at(fork + 1 + skip as u32) == Some(batch[skip].0) {
            skip += 1;
        }
        let batch = &batch[skip..];
        if batch.is_empty() {
            return Ok(htip);
        }
        let fork = fork + skip as u32;
        // check the new headers against the chain under them FIRST, before anything changes: a branch that breaks a
        // rule half-way must not have taken our chain apart already
        let mut below = self.below(fork + 1);
        let mut parent = st.header(fork).ok_or("parent header missing")?.1;
        let mut good: Vec<(Hash256, Header)> = Vec::with_capacity(batch.len());
        let mut broken = None;
        for (id, e) in batch {
            let h = fork + 1 + good.len() as u32;
            // below the fork: our chain (the store); above it: the headers of this batch checked so far
            let at = |x: u32| if x > fork { good.get((x - fork - 1) as usize).map(|(_, g): &(Hash256, Header)| (g.bits, g.time)) } else { st.header(x).map(|(_, g)| (g.bits, g.time)) };
            if let Err(why) = header_rules(self.params, &e.header, &parent, h, &below, &at) {
                broken = Some(format!("header {h} {}: {why}", id.to_hex()));
                break;
            }
            below.insert(0, e.header);
            below.truncate(MEDIAN_TIME_SPAN);
            parent = e.header;
            good.push((*id, e.header));
        }
        if good.is_empty() {
            return Err(broken.unwrap_or_else(|| "no usable header".into()));
        }
        if fork < htip {
            // a competing branch: only its checked part counts, and only with more work than ours above the fork
            let ours = (fork + 1..=htip).filter_map(|h| st.header(h)).fold(U256::ZERO, |a, (_, h)| a.checked_add(self.work_of(h.bits)).unwrap_or(U256::MAX));
            let theirs = good.iter().fold(U256::ZERO, |a, (_, h)| a.checked_add(self.work_of(h.bits)).unwrap_or(U256::MAX));
            // as much work: ours stays (first seen), unless our next block did not come and their branch forks below it
            // (Core counts only chains whose blocks it has: ours without blocks would not hold it either)
            let stall = if theirs == ours { self.stalled().filter(|s| fork < s.0) } else { None };
            if theirs < ours || (theirs == ours && stall.is_none()) {
                return broken.map_or(Ok(htip), Err);
            }
            if let Some(cp) = self.params.last_checkpoint(htip).filter(|cp| fork < *cp) {
                return Err(format!("forks below the checkpoint at {cp}"));
            }
            match stall {
                None => self.log(&format!("reorg: a branch from height {fork} with more work replaces {} headers", htip - fork)),
                Some((h, t, n)) => {
                    self.log(&format!(
                        "reorg: a branch from height {fork} with as much work replaces {} headers: block {h} of ours did not come from {n} peers in {} s",
                        htip - fork,
                        t.as_secs()
                    ));
                    // the branch now taken has to stall on its own before one of as much work may replace it again
                    *self.stall.lock().unwrap() = None;
                }
            }
            // the raw blocks above the fork are of the old branch; they come again (the writer takes `hdr` too, so it
            // never counts an old block in between)
            if fork < self.stored() {
                self.progress.stored.store(fork, Ordering::SeqCst);
            }
            for h in fork + 1..=htip {
                if let Some(id) = st.id_at(h) {
                    st.unindex_id(&id);
                }
            }
        }
        let mut height = fork;
        for (id, h) in &good {
            height += 1;
            st.put_header(height, id, h)?;
            st.index_id(id, height);
        }
        if fork < htip {
            // only now, with the new headers in place: reset before them, a downloader could take the height again with
            // the OLD id, get that block, and the writer dropped it -> the height was never asked again (tLTC 5077552
            // and Kotia 1551450, 2026-12-02)
            self.reset_from(fork + 1);
        }
        self.progress.htip.store(height, Ordering::SeqCst);
        // the state (and with it the fsync of the files) at most every 10 s while headers stream in, not after every batch:
        // on the HDD each fsync costs more than a whole batch over the network. A crash loses at most those 10 s of
        // headers (they come again); what the state says is always on disk.
        self.persist_now_and_then();
        self.wake();
        broken.map_or(Ok(height), Err)
    }

    // ---- peers ----

    /// An outbound connection as a node that serves its chain (2026-12-07): it announces what the listener announces
    /// (NODE_NETWORK and the chain's witness/MWEB bits) and our height, and answers the peer's getheaders, getblocks,
    /// getdata and getaddr as an incoming peer's (listen::answer). Before, it said services 0 and answered nothing.
    pub fn connect_peer(&self, addr: &str, timeout: Duration, relay: bool) -> Result<Peer, arcade_chain::p2p::P2pError> {
        let me = self.me.clone();
        let answer: arcade_chain::p2p::Answer = Arc::new(move |cmd: &str, p: &[u8]| match me.upgrade() {
            Some(c) => crate::listen::answer(&c, cmd, p, c.stored()),
            None => Err("chain stopped".into()),
        });
        Peer::connect_serving(self.params, addr, timeout, relay, crate::listen::services(self.params), self.stored() as i32, answer)
    }

    /// A connection to a peer with room (at most per_peer each, resting peers skipped), from position `start` on, with
    /// its lease. None: no peer free now (the caller waits) or stopping.
    fn connect(&self, start: usize) -> Option<(Peer, Lease)> {
        for i in 0..self.book.addrs().len() {
            if self.stopping() {
                return None;
            }
            let mut lease = self.book.take(start + i)?;
            // 5 s: many addresses from addr are dead, and a thread waiting 20 s on each stalls the sync (Lauf 4)
            match self.connect_peer(lease.addr(), Duration::from_secs(5), false) {
                Ok(p) if self.is_us(&p) => {}
                Ok(p) => {
                    lease.connected();
                    let _ = p.set_read_timeout(Duration::from_secs(60));
                    self.note_peer_height(p.version.start_height);
                    return Some((p, lease));
                }
                Err(e) => {
                    self.log(&format!("peer {}: {e}", lease.addr()));
                    lease.failed();
                }
            }
        }
        None
    }

    /// A connection that reached this node itself (its version carries our own nonce): the address is forgotten for good,
    /// so it is neither asked for headers nor counted for the network's height. 2026-12-04: Kotia took its headers from
    /// its own public address for 7 hours, "confirmed" its own tip and stood still while the network went on.
    fn is_us(&self, p: &Peer) -> bool {
        if !p.version.is_self() {
            return false;
        }
        let a = p.addr.to_string();
        self.book.forget(&a);
        self.log(&format!("peer {a} is this node itself (its own address): forgotten"));
        true
    }

    /// More peers: ask this one which nodes it knows (now and then, while we know fewer than max_peers).
    /// More peers: ask a fresh connection which nodes it knows, while we know fewer than max_peers. No waiting: Core
    /// answers getaddr once per connection and on its own schedule (addr goes out in batches, on average every 30 s), and
    /// a newcomer is often evicted before that; whatever comes is collected on the way (`harvest`).
    fn discover(&self, peer: &mut Peer) {
        if self.book.want_discovery() {
            let _ = peer.ask_addrs();
        }
    }

    /// The addresses a peer told on the way (on any connection): the usable ones go into the book.
    fn harvest(&self, peer: &mut Peer) {
        let v = peer.take_addrs();
        if v.is_empty() {
            return;
        }
        let added = self.book.add(crate::peers::usable(&v, self.params.p2p_port));
        if added > 0 {
            self.log(&format!("peers: {added} new from {} ({} known)", peer.addr, self.book.stats().known));
        }
    }

    fn header_thread(self: Arc<Self>) {
        let pool = pow_pool();
        if !self.is_live() {
            self.log(&format!("init: proof of work by random samples, one every {}-{} headers; from Live on every header", self.sample_gap.0, self.sample_gap.1));
        }
        let mut start = 0;
        while !self.stopping() {
            // Init, blocks phase: no headers now (strictly one after the other), and no idle connection held meanwhile
            if self.in_blocks_phase() {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            let Some((mut peer, mut lease)) = self.connect(start) else {
                self.sleep(Duration::from_secs(10));
                continue;
            };
            self.log(&format!("headers from {} ({}, height {})", peer.addr, peer.version.user_agent, peer.version.start_height));
            self.discover(&mut peer);
            // a getheaders already sent (pipelined) whose answer has not been read yet
            let mut ahead = false;
            // since when this peer has had nothing newer (Live), see HEADER_PEER_QUIET
            let mut quiet: Option<Instant> = None;
            loop {
                if self.stopping() {
                    return;
                }
                if self.in_blocks_phase() {
                    break;
                }
                let loc = self.locator();
                let got = if ahead {
                    ahead = false;
                    peer.recv_headers()
                } else {
                    peer.get_headers(&loc)
                };
                self.harvest(&mut peer);
                let entries = match got {
                    Ok(e) => e,
                    Err(e) => {
                        self.log(&format!("headers from {}: {e}", peer.addr));
                        lease.failed();
                        break;
                    }
                };
                if entries.is_empty() {
                    // Init: the headers are complete only when more than half of the peers asked (at least 2) have
                    // nothing newer than our tip; a peer with more becomes the header peer
                    if self.in_headers_phase() && !self.peers_agree(&loc, &peer.addr.to_string()) {
                        self.log("init: another peer has newer headers, going on with it");
                        break;
                    }
                    // Live: one header peer is not kept for ever (2026-12-04). Other peers tell a higher height (their
                    // version, the network's height above our headers): this one gives nothing, so it does not confirm our
                    // tip, and the next peer is asked. Or it has had nothing newer for HEADER_PEER_QUIET: the next one is
                    // asked too, so a peer that got stuck (or this node itself) cannot hold the chain still.
                    if self.is_live() {
                        let quiet_for = quiet.get_or_insert_with(Instant::now).elapsed();
                        if let Some(why) = leave_header_peer(self.network_height(), self.htip(), quiet_for) {
                            self.log(&format!("headers from {}: {why}, asking another peer", peer.addr));
                            break;
                        }
                    }
                    self.headers_caught_up();
                    // this peer has nothing newer than our tip (the locator's top): the tip is confirmed for now
                    if let Some(id) = loc.first() {
                        self.progress.confirm(*id);
                    }
                    // caught up: look again in a while, or as soon as something tells of a new block
                    for _ in 0..20 {
                        if self.block_hint.swap(false, Ordering::SeqCst) || self.stopping() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    continue;
                }
                quiet = None;
                let params = self.params;
                // Pipeline: a full answer (2,000) means more are coming; ask for the next ones from its last header NOW, so
                // the peer prepares them while we check and write these (one round trip less per batch). If this batch
                // turns out bad, we leave the connection anyway.
                if entries.len() == 2000 {
                    let last = params.block_id(&entries[entries.len() - 1].header);
                    ahead = peer.send_getheaders(&[last, params.genesis_hash()]).is_ok();
                }
                // Proof of work (decided 2026-11-30): from stage Live on EVERY header; in Init only random samples, one
                // every pow_sample_min..pow_sample_max headers (420,000-500,000), all the way to the tip. The ids (a cheap
                // hash) and the links between the headers are checked for all of them either way (apply_headers).
                let live = self.is_live();
                let first = self.htip() + 1;
                let sampled: Vec<bool> = (0..entries.len() as u32).map(|i| live || self.sample_due(first + i)).collect();
                let checked: Result<Vec<(Hash256, HeaderEntry)>, String> = pool.install(|| {
                    entries
                        .into_par_iter()
                        .zip(sampled.into_par_iter())
                        .map(|(e, check)| {
                            let id = params.block_id(&e.header);
                            if !check {
                                return Ok((id, e));
                            }
                            pow_ok(params, &id, &e).map(|_| (id, e)).map_err(|w| format!("header {}: {w}", id.to_hex()))
                        })
                        .collect()
                });
                let batch = match checked {
                    Ok(b) => b,
                    Err(e) => {
                        self.log(&format!("peer {} sent a bad header, leaving it: {e}", peer.addr));
                        lease.bad();
                        break;
                    }
                };
                let n = batch.len();
                let before = self.htip();
                let before_id = self.store.id_at(before);
                if let Err(e) = self.apply_headers(batch) {
                    self.log(&format!("headers from {} refused: {e}", peer.addr));
                    lease.bad();
                    break;
                }
                // A peer behind us (2026-12-01, Bitcoin testnet4: a node at 155,965 while we had 164,243) answers our
                // locator with the headers after the last block it knows: all of them ours already, so nothing changes.
                // That is no "nothing newer" (an empty answer), and asking it again only brings the same; the header
                // thread asked it every 2 s for good and Init never got to ask the other peers. Such a peer is left (no
                // blame: it is just behind), and the next one is asked.
                if n < 2000 && self.htip() == before && self.store.id_at(before) == before_id {
                    self.log(&format!("headers from {}: only headers we have (the peer is behind us), asking another peer", peer.addr));
                    break;
                }
                if n < 2000 {
                    self.sleep(Duration::from_secs(2));
                }
            }
            start += 1;
        }
    }

    fn sleep(&self, d: Duration) {
        let end = Instant::now() + d;
        while Instant::now() < end && !self.stopping() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    // ---- blocks ----

    /// Downloads blocks the scheduler hands out. The task comes FIRST, the connection after it: a downloader that waits
    /// for work (headers phase, window full, pool full) holds no connection the peer would drop meanwhile, and one idle
    /// for longer than IDLE is opened anew before it is used.
    fn download_thread(self: Arc<Self>, no: usize, to_writer: Sender<Msg>) {
        const IDLE: Duration = Duration::from_secs(20);
        let mut start = no;
        let mut peer: Option<(Peer, Instant, Lease)> = None;
        loop {
            let Some(task) = self.next_task(self.batch, IDLE) else { return };
            if task.is_empty() {
                // no work for a while: the connection (and its place at the peer) goes back
                peer = None;
                continue;
            }
            if peer.as_ref().is_none_or(|(_, used, _)| used.elapsed() > IDLE) {
                peer = None;
                match self.connect(start) {
                    Some((mut p, lease)) => {
                        // A chain with MWEB: blocks are asked for with their MWEB data, which only a peer with NODE_MWEB
                        // (1 << 24, Litecoin protocol.h) answers; an older one (0.17.1, 2026-11-30) says nothing and the
                        // request hangs until its deadline. Such a peer leaves the book: there are enough others.
                        if self.params.format.mweb && p.version.services & NODE_MWEB == 0 {
                            self.log(&format!("peer {}: no MWEB (services {:#x}), not asked for blocks, out of the book", p.addr, p.version.services));
                            self.book.forget(lease.addr());
                            self.requeue(task);
                            start += 1;
                            continue;
                        }
                        self.discover(&mut p);
                        self.starved.store(false, Ordering::SeqCst);
                        peer = Some((p, Instant::now(), lease));
                    }
                    None => {
                        self.note_starved(&task);
                        self.requeue(task);
                        start += 1;
                        self.sleep(Duration::from_secs(10));
                        continue;
                    }
                }
            }
            let (p, used, lease) = peer.as_mut().unwrap();
            let ids: Vec<Hash256> = task.iter().map(|t| t.1).collect();
            let mut raws = Vec::with_capacity(ids.len());
            let got = p.get_blocks_into(&ids, &mut raws);
            self.harvest(p);
            // what arrived is used, also when the connection broke half-way (a peer evicting us): only the rest is asked again
            let mut have = vec![false; task.len()];
            for raw in raws {
                if raw.len() < 80 {
                    continue;
                }
                let id = self.params.block_id(&Header::parse(raw[..80].try_into().unwrap()));
                let Some(i) = task.iter().position(|t| t.1 == id) else { continue };
                if have[i] {
                    continue;
                }
                have[i] = true;
                self.mem.charge(&self.name, raw.len() as u64);
                let (height, tx, params) = (task[i].0, to_writer.clone(), self.params);
                rayon::spawn(move || {
                    let ok = check_raw(params, id, &raw);
                    let _ = tx.send(Msg::Block { height, id, ok, raw });
                });
            }
            let missed: Vec<(u32, Hash256)> = task.iter().zip(&have).filter(|(_, g)| !**g).map(|(t, _)| *t).collect();
            if missed.len() < task.len() {
                lease.delivered();
            }
            match got {
                Ok(()) => {
                    *used = Instant::now();
                    if !missed.is_empty() {
                        // this peer does not have them all: the next one gets them
                        self.note_missing(&missed, p.addr);
                        self.requeue(missed);
                        peer = None;
                        start += 1;
                    }
                }
                Err(e) => {
                    self.log(&format!("blocks from {}: {e} ({} of {} came)", p.addr, task.len() - missed.len(), task.len()));
                    // not one block, whether the peer let the request run out or closed at once (over its upload limit):
                    // it rests, longer each time in a row (else it is taken again at once and holds the next request too,
                    // Lauf ltcmain 2026-11-30); a peer that dropped us half-way (Core eviction, Testnet) does not
                    if missed.len() == task.len() { lease.empty(); } else { lease.failed(); }
                    self.note_missing(&missed, p.addr);
                    self.requeue(missed);
                    peer = None;
                    start += 1;
                }
            }
        }
    }

    /// Puts the blocks that came in order on disk; the count the module and the state follow.
    fn writer_thread(self: Arc<Self>, rx: Receiver<Msg>) {
        let mut pending: BTreeMap<u32, (Hash256, Vec<u8>)> = BTreeMap::new();
        let mut retries: HashMap<u32, u32> = HashMap::new();
        let mut written = (self.stored(), Instant::now());
        let mut prev = self.stored();
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Msg::Block { height, id, ok, raw }) => {
                    let len = raw.len() as u64;
                    match ok {
                        // only a block of the best chain as it is now; one of an old branch waiting here gives way
                        Ok(()) if height > self.stored() && self.store.id_at(height) == Some(id)
                            && pending.get(&height).map_or(true, |(old, _)| self.store.id_at(height) != Some(*old)) =>
                        {
                            if let Some((_, old)) = pending.insert(height, (id, raw)) {
                                self.mem.give_back(&self.name, old.len() as u64);
                            }
                        }
                        Ok(()) => {
                            // late or double; or a block of the old branch, asked before a reorg: then the height needs
                            // the block of the best chain, and nobody else asks for it (stuck forever, 2026-12-02)
                            self.mem.give_back(&self.name, len);
                            self.ask_again_if_stale(height, id, &pending);
                        }
                        Err(why) => {
                            self.mem.give_back(&self.name, len);
                            let n = retries.entry(height).or_insert(0);
                            *n += 1;
                            // said once, then every tenth time: a block no peer can give us is loud but not a flood
                            if *n == 1 || *n % 10 == 0 {
                                self.log(&format!("block {height} from a peer is unusable ({why}), asking again ({n} times so far)"));
                            }
                            self.requeue(vec![(height, id)]);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let stored = {
                // under the header lock: a reorg (header thread) lowers `stored` and rewrites the headers in one go,
                // so nothing written here can be counted for the wrong branch
                let _g = self.hdr.lock().unwrap();
                let before = self.stored();
                let mut stored = before;
                while let Some((id, raw)) = pending.remove(&(stored + 1)) {
                    let len = raw.len() as u64;
                    // a reorg may have changed the id at this height since it was asked for
                    if self.store.id_at(stored + 1) == Some(id) {
                        if let Err(e) = self.store.put_block(stored + 1, &raw) {
                            self.log(&format!("{e}"));
                            self.mem.give_back(&self.name, len);
                            self.progress.stop.store(true, Ordering::SeqCst);
                            return;
                        }
                        retries.remove(&(stored + 1));
                        stored += 1;
                        self.mem.give_back(&self.name, len);
                    } else {
                        if let Some(now) = self.store.id_at(stored + 1) {
                            self.requeue(vec![(stored + 1, now)]);
                        }
                        self.mem.give_back(&self.name, len);
                        break;
                    }
                }
                if stored != before {
                    self.progress.stored.store(stored, Ordering::SeqCst);
                }
                stored
            };
            // what lies at or below `stored` now is of no use (a reorg and the same heights again)
            while let Some(e) = pending.first_entry() {
                if *e.key() > stored {
                    break;
                }
                let (_, raw) = e.remove();
                self.mem.give_back(&self.name, raw.len() as u64);
            }
            if stored != prev {
                prev = stored;
                self.progress.wake();
                self.cv.notify_all();
            }
            self.blocks_phase_done();
            self.mem.set_active(&self.name, "core", !self.is_live() || self.stored() < self.htip() || !pending.is_empty());
            if written.1.elapsed() > Duration::from_secs(10) && written.0 != stored {
                self.persist();
                written = (stored, Instant::now());
            }
            if self.stopping() {
                break;
            }
        }
        for (_, (_, raw)) in std::mem::take(&mut pending) {
            self.mem.give_back(&self.name, raw.len() as u64);
        }
        self.persist();
    }

    /// Start the chain's threads. They end when `progress.stop` is set; join the handles to wait for it.
    pub fn spawn(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        let (tx, rx) = channel();
        *self.to_writer.lock().unwrap() = Some(tx.clone());
        let mut hs = Vec::new();
        let c = self.clone();
        hs.push(std::thread::Builder::new().name(format!("{}-hdr", self.name)).spawn(move || c.header_thread()).expect("thread"));
        let c = self.clone();
        hs.push(std::thread::Builder::new().name(format!("{}-wr", self.name)).spawn(move || c.writer_thread(rx)).expect("thread"));
        for i in 0..self.downloaders {
            let (c, tx) = (self.clone(), tx.clone());
            hs.push(std::thread::Builder::new().name(format!("{}-dl{i}", self.name)).spawn(move || c.download_thread(i, tx)).expect("thread"));
        }
        hs
    }
}



/// The threads that check proof of work (a big stack: AuxPoW and scrypt), for the header thread and the lasting
/// connections alike
fn pow_pool() -> &'static rayon::ThreadPool {
    static POW: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POW.get_or_init(|| rayon::ThreadPoolBuilder::new().stack_size(16 << 20).thread_name(|i| format!("pow{i}")).build().unwrap())
}

impl Chain {
    // ---- new headers and blocks over the lasting connections (net.rs; plan /state/log/header-relay-plan-2026-12-11.md) ----

    /// Headers a lasting connection brought (an announcement, or the answer to our getheaders over it). Live only: every
    /// header's proof of work, then `apply_headers` with its rules and its reorg, as the header thread does them in Live.
    /// Init stays the header thread's alone.
    pub(crate) fn headers_from_peer(&self, entries: Vec<HeaderEntry>) -> Relayed {
        if !self.is_live() || entries.is_empty() {
            return Relayed::Ignored;
        }
        if self.store.height_of(&entries[0].header.prev).is_none() {
            return Relayed::NotConnected;
        }
        let full = entries.len() == 2000;
        let params = self.params;
        let checked: Result<Vec<(Hash256, HeaderEntry)>, String> = pow_pool().install(|| {
            entries
                .into_par_iter()
                .map(|e| {
                    let id = params.block_id(&e.header);
                    pow_ok(params, &id, &e).map(|_| (id, e)).map_err(|w| format!("header {}: {w}", id.to_hex()))
                })
                .collect()
        });
        let batch = match checked {
            Ok(b) => b,
            Err(e) => return Relayed::Bad(e),
        };
        if batch.iter().all(|(id, _)| self.store.height_of(id).is_some()) {
            return Relayed::Ignored;
        }
        self.sched.lock().unwrap().relay_hold = Some(Instant::now());
        match self.apply_headers(batch) {
            Ok(tip) => Relayed::Applied { tip, full },
            Err(e) => {
                self.sched.lock().unwrap().relay_hold = None;
                self.cv.notify_all();
                Relayed::Bad(e)
            }
        }
    }

    /// The new blocks for the lasting connection that brought their headers: the heights not handed out yet, if the
    /// headers are at most RELAY_BLOCKS above what is on disk (else none: the downloaders fetch, as before). Ends the hold;
    /// `take` false (a peer without the chain's MWEB blocks): only that.
    pub(crate) fn relay_task(&self, take: bool) -> Vec<(u32, Hash256)> {
        let mut s = self.sched.lock().unwrap();
        s.relay_hold = None;
        let (stored, htip) = (self.stored(), self.htip());
        let mut t = Vec::new();
        if take && self.is_live() && htip <= stored + RELAY_BLOCKS && self.mem.room(&self.name) >= MIN_ROOM {
            s.next = s.next.max(stored + 1);
            t = (s.next..=htip).filter_map(|h| self.store.id_at(h).map(|id| (h, id))).collect();
            s.next = s.next.max(htip + 1);
        }
        drop(s);
        self.cv.notify_all();
        t
    }

    /// Can a peer with these services give us this chain's blocks (with their MWEB data where the chain has MWEB)?
    pub(crate) fn serves_blocks(&self, services: u64) -> bool {
        !self.params.format.mweb || services & NODE_MWEB != 0
    }

    /// The id of a raw block (its header's), if it has one
    pub(crate) fn raw_block_id(&self, raw: &[u8]) -> Option<Hash256> {
        (raw.len() >= 80).then(|| self.params.block_id(&Header::parse(raw[..80].try_into().unwrap())))
    }

    /// A block a lasting connection gave us for `height`: checked as the downloaders' blocks are (check_raw), then the
    /// same way to the writer. Err: it is not that block (the writer asks for the height again).
    pub(crate) fn block_from_peer(&self, height: u32, id: Hash256, raw: Vec<u8>) -> Result<(), String> {
        let ok = check_raw(self.params, id, &raw);
        let bad = ok.as_ref().err().cloned();
        let len = raw.len() as u64;
        self.mem.charge(&self.name, len);
        let sent = match self.to_writer.lock().unwrap().as_ref() {
            Some(tx) => tx.send(Msg::Block { height, id, ok, raw }).is_ok(),
            None => false,
        };
        if !sent {
            self.mem.give_back(&self.name, len);
            self.requeue(vec![(height, id)]);
        }
        bad.map_or(Ok(()), Err)
    }

    /// Tests: only the writer runs (no header thread, no downloaders), so a test's peers see only the lasting connections
    #[cfg(test)]
    pub(crate) fn spawn_writer_only(self: &Arc<Self>) -> JoinHandle<()> {
        let (tx, rx) = channel();
        *self.to_writer.lock().unwrap() = Some(tx);
        let c = self.clone();
        std::thread::spawn(move || c.writer_thread(rx))
    }

    /// Tests: the heights waiting to be asked for again
    #[cfg(test)]
    pub(crate) fn queued(&self) -> Vec<u32> {
        self.sched.lock().unwrap().requeue.iter().flatten().map(|x| x.0).collect()
    }
}
/// A random distance in lo..=hi (xorshift over the time and the height: no secret is needed, only that a peer cannot
/// know in advance which headers are checked).
pub fn gap_between(lo: u32, hi: u32, height: u32) -> u32 {
    if hi <= lo {
        return lo.max(1);
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mut x = t ^ ((height as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    lo + (x % (hi - lo + 1) as u64) as u32
}
/// Peers a chain starts with when its conf names none: the parameters' fixed ones and what the DNS seeds say.
pub fn default_peers(params: &ChainParams) -> Vec<String> {
    let mut v: Vec<String> = params.fixed_peers.iter().map(|s| s.to_string()).collect();
    for seed in params.dns_seeds {
        use std::net::ToSocketAddrs;
        if let Ok(a) = (*seed, params.p2p_port).to_socket_addrs() {
            v.extend(a.filter(|x| x.is_ipv4()).take(12).map(|x| x.to_string()));
        }
    }
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::Stage;

    fn chain(dir: &std::path::Path, slot: Arc<InitSlot>) -> Arc<Chain> {
        // any chain's parameters will do: this is about the core's own rules
        let p = &arcade_chain::params::LITECOIN_REGTEST; // test data only: no DNS seeds, easy proof of work
        Chain::open("t", p, dir, &ChainConf::default(), Arc::new(Pool::new(64 << 20)), slot, Arc::new(Progress::default())).unwrap()
    }

    fn tmp(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("chaind-sync-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Mine a header on `parent` (regtest: about every second nonce meets the target).
    fn mine(c: &Chain, parent: &Header, time: u32, salt: u8) -> (Hash256, HeaderEntry) {
        let mut h = Header { version: 0x2000_0000, prev: c.params.block_id(parent), merkle_root: Hash256([salt; 32]), time, bits: 0x207f_ffff, nonce: 0 };
        loop {
            let e = HeaderEntry { header: h, auxpow: None };
            let id = c.params.block_id(&h);
            if pow_ok(c.params, &id, &e).is_ok() {
                return (id, e);
            }
            h.nonce += 1;
        }
    }

    /// `n` headers on top of `from` (height), one minute apart, `salt` tells branches apart.
    fn branch(c: &Chain, from: u32, n: u32, salt: u8) -> Vec<(Hash256, HeaderEntry)> {
        let mut parent = c.store.header(from).unwrap().1;
        let mut v = Vec::new();
        for i in 0..n {
            let (id, e) = mine(c, &parent, parent.time + 60 + i % 2, salt);
            parent = e.header;
            v.push((id, e));
        }
        v
    }

    fn clone_batch(b: &[(Hash256, HeaderEntry)]) -> Vec<(Hash256, HeaderEntry)> {
        b.iter().map(|(id, e)| (*id, HeaderEntry { header: e.header, auxpow: None })).collect()
    }

    #[test]
    fn a_quiet_or_lagging_header_peer_is_left() {
        let m = Duration::from_secs(60);
        // caught up, peers agree, quiet for a minute: stay
        assert_eq!(leave_header_peer(Some(100), 100, m), None);
        assert_eq!(leave_header_peer(None, 100, m), None);
        // peers tell more than our headers: leave at once (Kotia 2026-12-04: 1,552,798 told, 1,552,616 held)
        assert!(leave_header_peer(Some(1_552_798), 1_552_616, m).unwrap().contains("1552798"));
        // 10 minutes of nothing newer: the next peer is asked anyway
        assert!(leave_header_peer(Some(100), 100, HEADER_PEER_QUIET).is_some());
        assert!(leave_header_peer(None, 100, HEADER_PEER_QUIET - Duration::from_secs(1)).is_none());
    }

    #[test]
    fn headers_extend_and_a_branch_with_more_work_replaces() {
        let d = tmp("reorg");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        assert_eq!(c.apply_headers(clone_batch(&a)).unwrap(), 5);
        let old3 = c.store.id_at(3).unwrap();
        c.progress.stored.store(5, Ordering::SeqCst);
        // the same headers again change nothing
        assert_eq!(c.apply_headers(clone_batch(&a)).unwrap(), 5);
        // a branch from height 2 with 4 headers (more work than our 3 above it) replaces them
        let b = branch(&c, 2, 4, 2);
        assert_eq!(c.apply_headers(b.clone()).unwrap(), 6);
        assert_ne!(c.store.id_at(3).unwrap(), old3);
        assert_eq!(c.store.id_at(6).unwrap(), b[3].0);
        assert_eq!(c.stored(), 2); // the raw blocks above the fork were of the old branch
        assert_eq!(c.store.height_of(&old3), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_task_asked_before_a_reorg_comes_back_with_the_new_ids() {
        let d = tmp("staleids");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(2, Ordering::SeqCst);
        // asked for 3..5 of branch a; meanwhile branch b (more work, from 2) wins
        let asked: Vec<(u32, Hash256)> = vec![(3, a[2].0), (4, a[3].0), (5, a[4].0)];
        let b = branch(&c, 2, 4, 2);
        assert_eq!(c.apply_headers(b.clone()).unwrap(), 6);
        // the peer did not answer (it does not know a's blocks): asked again, but with b's ids
        c.requeue(asked);
        let t = c.next_task(16, Duration::from_millis(10)).unwrap();
        assert_eq!(t, vec![(3, b[0].0), (4, b[1].0), (5, b[2].0)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_block_of_the_old_branch_arriving_after_a_reorg_gets_its_height_asked_again() {
        let d = tmp("stalearrival");
        let c = chain(&d, Arc::new(InitSlot::new()));
        c.progress.live.store(true, Ordering::SeqCst); // Live: the schedule follows the headers
        let a = branch(&c, 0, 3, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(2, Ordering::SeqCst);
        // height 3 of branch a is handed out; a branch from 2 with more work wins meanwhile
        assert_eq!(c.next_task(16, Duration::from_millis(10)).unwrap(), vec![(3, a[2].0)]);
        let b = branch(&c, 2, 2, 2);
        assert_eq!(c.apply_headers(b.clone()).unwrap(), 4);
        // after the reorg the schedule starts at 3 again, with b's ids
        assert_eq!(c.next_task(16, Duration::from_millis(10)).unwrap(), vec![(3, b[0].0), (4, b[1].0)]);
        assert!(c.next_task(16, Duration::from_millis(10)).unwrap().is_empty());
        // a's block 3 comes late: the writer drops it, and height 3 is asked again with b's id
        c.ask_again_if_stale(3, a[2].0, &BTreeMap::new());
        assert_eq!(c.next_task(16, Duration::from_millis(10)).unwrap(), vec![(3, b[0].0)]);
        // not again when b's block already waits, nor for a current id, nor at or below what is stored
        let mut pending = BTreeMap::new();
        pending.insert(3, (b[0].0, Vec::new()));
        c.ask_again_if_stale(3, a[2].0, &pending);
        c.ask_again_if_stale(4, b[1].0, &BTreeMap::new());
        c.ask_again_if_stale(2, a[1].0, &BTreeMap::new());
        assert!(c.next_task(16, Duration::from_millis(10)).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_branch_with_equal_or_less_work_is_ignored() {
        let d = tmp("equal");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(5, Ordering::SeqCst);
        let b = branch(&c, 2, 3, 2); // as much work as ours above the fork
        assert_eq!(c.apply_headers(b).unwrap(), 5);
        assert_eq!(c.store.id_at(5).unwrap(), a[4].0);
        assert_eq!(c.stored(), 5);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn peer(i: u8) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, i], 48333))
    }

    /// Height `h` did not come from `n` different peers, the first time `ago` back.
    fn stall_for(c: &Chain, h: u32, ago: Duration, n: u8) {
        for i in 0..n {
            c.note_missing(&[(h, Hash256([0; 32]))], peer(i));
        }
        let mut st = c.stall.lock().unwrap();
        if let Some(s) = st.as_mut() {
            s.since = Instant::now().checked_sub(ago).unwrap();
        }
    }

    #[test]
    fn a_stall_counts_only_the_next_height_and_each_peer_once() {
        let d = tmp("stallcount");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(3, Ordering::SeqCst);
        // heights above the next one do not count, the same peer twice counts once
        c.note_missing(&[(5, a[4].0)], peer(1));
        assert!(c.stall.lock().unwrap().is_none());
        for i in [1, 1, 2] {
            c.note_missing(&[(4, a[3].0), (5, a[4].0)], peer(i));
        }
        assert_eq!(c.stall.lock().unwrap().as_ref().unwrap().peers.len(), 2);
        // 2 peers: not stalled, however long; 3 peers but fresh: not stalled either
        stall_for(&c, 4, STALL_AFTER + Duration::from_secs(1), 0);
        assert_eq!(c.stalled(), None);
        c.note_missing(&[(4, a[3].0)], peer(3));
        assert!(c.stalled().is_some());
        *c.stall.lock().unwrap() = None;
        stall_for(&c, 4, Duration::from_secs(10), 3);
        assert_eq!(c.stalled(), None);
        // the height came meanwhile: what was noted for it is no stall any more
        stall_for(&c, 4, STALL_AFTER + Duration::from_secs(1), 3);
        assert_eq!(c.stalled().map(|s| (s.0, s.2)), Some((4, 3)));
        c.progress.stored.store(4, Ordering::SeqCst);
        assert_eq!(c.stalled(), None);
        // a new height starts its own count
        c.note_missing(&[(5, a[4].0)], peer(9));
        let st = c.stall.lock().unwrap();
        assert_eq!((st.as_ref().unwrap().height, st.as_ref().unwrap().peers.len()), (5, 1));
        drop(st);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_branch_with_as_much_work_replaces_ours_when_our_next_block_does_not_come() {
        let d = tmp("tie");
        let c = chain(&d, Arc::new(InitSlot::new()));
        c.progress.live.store(true, Ordering::SeqCst);
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        // blocks 1..3 on disk, a's 4 and 5 only as headers; b from 2 has as much work (3 headers) as ours above 2
        c.progress.stored.store(3, Ordering::SeqCst);
        let b = branch(&c, 2, 3, 2);
        // not stalled (too short, too few peers): ours stays
        stall_for(&c, 4, Duration::from_secs(10), 3);
        assert_eq!(c.apply_headers(clone_batch(&b)).unwrap(), 5);
        assert_eq!(c.store.id_at(5).unwrap(), a[4].0);
        *c.stall.lock().unwrap() = None;
        stall_for(&c, 4, STALL_AFTER + Duration::from_secs(1), 2);
        assert_eq!(c.apply_headers(clone_batch(&b)).unwrap(), 5);
        assert_eq!(c.store.id_at(5).unwrap(), a[4].0);
        // block 4 did not come from 3 peers for STALL_AFTER: b replaces a from 3 up, block 3 of a is taken back
        stall_for(&c, 4, STALL_AFTER + Duration::from_secs(1), 3);
        assert_eq!(c.apply_headers(clone_batch(&b)).unwrap(), 5);
        assert_eq!((c.store.id_at(3).unwrap(), c.store.id_at(5).unwrap()), (b[0].0, b[2].0));
        assert_eq!(c.stored(), 2);
        assert_eq!(c.store.height_of(&a[3].0), None);
        assert!(c.stall.lock().unwrap().is_none());
        // the download goes on with b's ids
        assert_eq!(c.next_task(16, Duration::from_millis(10)).unwrap(), vec![(3, b[0].0), (4, b[1].0), (5, b[2].0)]);
        // a again, with as much work: b has not stalled itself, so b stays (no back and forth)
        assert_eq!(c.apply_headers(clone_batch(&a[2..])).unwrap(), 5);
        assert_eq!(c.store.id_at(5).unwrap(), b[2].0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_branch_with_as_much_work_from_at_or_above_the_stalled_height_is_ignored() {
        let d = tmp("tieabove");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(3, Ordering::SeqCst);
        stall_for(&c, 4, STALL_AFTER + Duration::from_secs(1), 3);
        // from 4 (one header, as much work as our 5): it does not get past our missing block 4
        let b = branch(&c, 4, 1, 2);
        assert_eq!(c.apply_headers(b).unwrap(), 5);
        assert_eq!(c.store.id_at(5).unwrap(), a[4].0);
        // less work stays ignored, stalled or not
        let e = branch(&c, 1, 3, 3);
        assert_eq!(c.apply_headers(e).unwrap(), 5);
        assert_eq!(c.store.id_at(2).unwrap(), a[1].0);
        assert_eq!(c.stored(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_branch_that_breaks_a_rule_half_way_leaves_our_chain_whole() {
        let d = tmp("broken");
        let c = chain(&d, Arc::new(InitSlot::new()));
        let a = branch(&c, 0, 5, 1);
        c.apply_headers(clone_batch(&a)).unwrap();
        c.progress.stored.store(5, Ordering::SeqCst);
        // 4 headers from height 2 (would be more work), but the second one is older than the median time: refused
        let mut b = branch(&c, 2, 1, 2);
        let (_, bad) = mine(&c, &b[0].1.header, c.store.header(1).unwrap().1.time - 1, 2);
        b.push((c.params.block_id(&bad.header), bad));
        let rest_parent = b[1].1.header;
        let (id3, e3) = mine(&c, &rest_parent, rest_parent.time + 600, 2);
        b.push((id3, e3));
        assert!(c.apply_headers(b).is_err());
        // its good part (1 header) has less work than ours (3): nothing changed
        assert_eq!(c.htip(), 5);
        assert_eq!(c.store.id_at(3).unwrap(), a[2].0);
        assert_eq!(c.store.id_at(5).unwrap(), a[4].0);
        assert_eq!(c.stored(), 5);
        assert_eq!(c.store.height_of(&a[2].0), Some(3));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn init_is_headers_then_blocks_then_live_at_the_exact_height() {
        let d = tmp("stages");
        let slot = Arc::new(InitSlot::new());
        let c = chain(&d, slot.clone());
        assert_eq!(c.stage(), Stage::Init);
        assert!(c.in_headers_phase());
        // headers phase, nothing known yet: stays in the headers phase
        c.headers_caught_up();
        assert!(c.in_headers_phase());
        // the peers have no more headers, we have 100 and no blocks: now the blocks phase, up to 100
        c.progress.htip.store(100, Ordering::SeqCst);
        c.headers_caught_up();
        assert!(c.in_blocks_phase());
        assert_eq!(c.progress.phase_target.load(Ordering::SeqCst), 100);
        // blocks phase is not over before the blocks are there
        c.progress.stored.store(99, Ordering::SeqCst);
        c.blocks_phase_done();
        assert!(c.in_blocks_phase());
        // all blocks there: headers phase again; the peers still have nothing new -> Live, and only at height 100
        c.progress.stored.store(100, Ordering::SeqCst);
        c.blocks_phase_done();
        assert!(c.in_headers_phase());
        assert_eq!(c.stage(), Stage::Init);
        c.headers_caught_up();
        assert!(c.is_live());
        assert_eq!(c.stage(), Stage::Live); // the module has not indexed yet
        c.progress.indexed.store(99, Ordering::SeqCst);
        assert_eq!(c.stage(), Stage::Live);
        c.progress.indexed.store(100, Ordering::SeqCst);
        assert_eq!(c.stage(), Stage::Synchron);
        // a new block arrives: Synchron falls back to Live until the module is there again
        c.progress.htip.store(101, Ordering::SeqCst);
        assert_eq!(c.stage(), Stage::Live);
        // a restart keeps Live (Synchron is worked out again)
        c.persist();
        drop(c);
        let c2 = chain(&d, slot);
        assert!(c2.is_live());
        assert_ne!(c2.stage(), Stage::Init); // (no real headers in this test: the tip falls back to 0, so it is Synchron)
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn new_blocks_in_init_are_not_fetched_before_the_headers_are_done() {
        let d = tmp("order");
        let c = chain(&d, Arc::new(InitSlot::new()));
        c.progress.htip.store(10, Ordering::SeqCst);
        // headers phase: no download task, even though headers exist
        c.progress.stop.store(false, Ordering::SeqCst);
        assert!(!c.in_blocks_phase());
        c.progress.init_phase.store(1, Ordering::SeqCst);
        c.progress.phase_target.store(10, Ordering::SeqCst);
        assert!(c.in_blocks_phase());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn entries(b: &[(Hash256, HeaderEntry)]) -> Vec<HeaderEntry> {
        b.iter().map(|(_, e)| HeaderEntry { header: e.header, auxpow: None }).collect()
    }

    #[test]
    fn a_few_new_blocks_are_the_announcing_connections_and_many_the_downloaders() {
        let d = tmp("relay-split");
        let c = chain(&d, Arc::new(InitSlot::new()));
        c.progress.live.store(true, Ordering::SeqCst);
        // one new header from a lasting connection: the downloaders leave its block alone, the connection takes it
        let a = branch(&c, 0, 1, 1);
        assert_eq!(c.headers_from_peer(entries(&a)), Relayed::Applied { tip: 1, full: false });
        assert_eq!(c.next_task(64, Duration::from_millis(100)), Some(vec![]));
        assert_eq!(c.relay_task(true), vec![(1, a[0].0)]);
        assert_eq!(c.next_task(64, Duration::from_millis(100)), Some(vec![]), "handed out once");
        // the same headers again: nothing new, no hold
        assert_eq!(c.headers_from_peer(entries(&a)), Relayed::Ignored);
        // more than RELAY_BLOCKS above the disk: the downloaders fetch as before
        let b = branch(&c, 1, RELAY_BLOCKS + 4, 1);
        assert_eq!(c.headers_from_peer(entries(&b)), Relayed::Applied { tip: RELAY_BLOCKS + 5, full: false });
        assert_eq!(c.relay_task(true), vec![]);
        let t = c.next_task(64, Duration::from_millis(100)).unwrap();
        assert_eq!(t.first().map(|x| x.0), Some(2));
        assert_eq!(t.last().map(|x| x.0), Some(RELAY_BLOCKS + 5));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hold_without_a_relay_task_ends_by_itself() {
        let d = tmp("relay-hold");
        let c = chain(&d, Arc::new(InitSlot::new()));
        c.progress.live.store(true, Ordering::SeqCst);
        let a = branch(&c, 0, 1, 2);
        assert!(matches!(c.headers_from_peer(entries(&a)), Relayed::Applied { .. }));
        // the connection never asks (it broke): after RELAY_HOLD the downloaders take the height
        let t = c.next_task(64, RELAY_HOLD + Duration::from_secs(2)).unwrap();
        assert_eq!(t, vec![(1, a[0].0)]);
        // Init: nothing from the lasting connections
        c.progress.live.store(false, Ordering::SeqCst);
        let b = branch(&c, 1, 1, 2);
        assert_eq!(c.headers_from_peer(entries(&b)), Relayed::Ignored);
        assert_eq!(c.htip(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod sample_tests {
    use super::*;

    #[test]
    fn gaps_stay_in_their_range() {
        for h in 0..2000 {
            let g = gap_between(30_000, 50_000, h);
            assert!((30_000..=50_000).contains(&g), "{g}");
        }
        assert_eq!(gap_between(7, 7, 1), 7);
    }

    #[test]
    fn samples_come_one_per_gap_starting_with_the_first() {
        let d = std::env::temp_dir().join(format!("chaind-sample-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let conf = ChainConf::parse("pow_sample_min=3\npow_sample_max=5\n");
        let c = Chain::open("t", &arcade_chain::params::LITECOIN_REGTEST, &d, &conf, Arc::new(Pool::new(1 << 20)), Arc::new(InitSlot::new()), Arc::new(Progress::default())).unwrap();
        let picked: Vec<u32> = (1..=100).filter(|h| c.sample_due(*h)).collect();
        assert_eq!(picked[0], 1);
        for w in picked.windows(2) {
            assert!((3..=5).contains(&(w[1] - w[0])), "{picked:?}");
        }
        assert!(picked.len() >= 100 / 5 && picked.len() <= 100 / 3 + 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
