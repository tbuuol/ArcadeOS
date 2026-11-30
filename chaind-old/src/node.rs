//! The connector: the one thread that changes the chain. Headers come in checked for work (net.rs) and are
//! put on the best chain here (link, difficulty, time, checkpoints, reorgs); blocks come in parsed and
//! checked alone (net.rs prep) and are connected here strictly in order: the coins they spend are looked up,
//! the coin and block rules checked, the coins moved. Their scripts go to all cores meanwhile; the coins are
//! written to LMDB only up to blocks whose every script has passed.

use crate::rules::{self, Spent};
use crate::store::{self, decode_undo, encode_undo, outkey, txi_key, Coin, OutKey, Store};
use arcade_chain::p2p::HeaderEntry;
use arcade_chain::params::{check_auxpow_rules, check_context, rule_version, too_easy, ChainParams, PowCheck, MEDIAN_TIME_SPAN};
use arcade_chain::pow::{target_from_bits, U256};
use arcade_chain::{Block, Hash256, Header};
use crossbeam_channel::{Receiver, Sender};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub enum Msg {
    Headers(Vec<(Hash256, HeaderEntry)>, Sender<Result<u32, String>>),
    Block(u32, Hash256, Result<Arc<Block>, String>, Vec<u8>),
    Scripts(u32, Result<(), rules::Broken>),
    /// write the coins out now (for a consistent read of the whole set); answered when done
    Flush(Sender<u32>),
}

/// Settings that bound the memory the pipeline may use.
pub struct Budget {
    /// downloaded blocks not yet connected
    pub inflight_bytes: u64,
    /// coins changed since the last write to LMDB
    pub cache_bytes: usize,
    /// blocks connected whose scripts are still running
    pub script_window: u32,
}

struct Sched {
    next: u32,
    requeue: VecDeque<Vec<(u32, Hash256)>>,
}

/// The Kotia staker's state for getstakinginfo.
#[derive(Default, Clone)]
pub struct StakeState {
    /// a staker runs (any mode)
    pub enabled: bool,
    /// it would send a block now (live mode, synced, no stop file, mature coins)
    pub staking: bool,
    /// "dry", "check" or "live"
    pub mode: &'static str,
    /// sum of the mature coins' values (satoshi)
    pub weight: u64,
    /// blocks it staked that are on the chain now: (time, reward in satoshi), the last 48 h
    pub stakes: Vec<(u32, u64)>,
}

pub struct Shared {
    pub store: &'static Store,
    pub params: &'static ChainParams,
    /// best header, connected block, block whose scripts (and all below) passed, coins written up to
    pub htip: AtomicU32,
    pub ctip: AtomicU32,
    pub vtip: AtomicU32,
    pub flushed: AtomicU32,
    pub stop: AtomicBool,
    /// stopping: the scripts still queued are not needed any more (their blocks are taken back from the cache)
    pub abandon: AtomicBool,
    pub inflight: AtomicU64,
    pub budget: Budget,
    sched: Mutex<Sched>,
    cv: Condvar,
    peers: Mutex<Vec<String>>,
    pub started: Instant,
    pub mempool: Mutex<crate::mempool::Mempool>,
    pub relay: Mutex<Vec<crate::relay::Writer>>,
    /// a peer told of a new block: look for headers now
    pub block_hint: AtomicBool,
    pub wallet: Mutex<Option<crate::wallet::Wallet>>,
    /// bytes held by blocks whose scripts are running (their spent coins)
    pub script_bytes: AtomicU64,
    /// blocks of another chaind directory, used before the network (CHAIND_IMPORT)
    pub import: Option<crate::store::Import>,
    /// heights the last peers told at connecting (their version message): how far the network is
    peer_heights: Mutex<VecDeque<u32>>,
    /// Kotia staker: what getstakinginfo reports (set by stake.rs)
    pub stake: Mutex<StakeState>,
    /// CHAIND_INDEX: the box's own transactions -> the height of their block (0: not confirmed), index.rs
    pub watch: Mutex<HashMap<Hash256, u32>>,
    /// CHAIND_STAGED (stage.rs): init (headers + raw blocks only), index (one pass over the local blocks, no
    /// scripts), live (every block fully checked); the raw blocks on disk reach `stored`
    pub staged: bool,
    pub stage: std::sync::atomic::AtomicU8,
    pub stored: AtomicU32,
    /// the header thread found no more headers (the peers' tip) at least once
    pub headers_done: AtomicBool,
    /// staged init, strictly in phases: 0 = headers (until the peers have no more), 1 = blocks up to `phase_target`
    pub init_phase: std::sync::atomic::AtomicU8,
    pub phase_target: AtomicU32,
}

impl Shared {
    /// A peer said how high its chain is.
    pub fn note_peer_height(&self, h: i32) {
        if h <= 0 {
            return;
        }
        let mut q = self.peer_heights.lock().unwrap();
        q.push_back(h as u32);
        while q.len() > 15 {
            q.pop_front();
        }
    }

    /// The network's height: the median of what the last peers told (at least 3 of them, so one that lies
    /// does not move it), never below our own headers.
    pub fn network_height(&self) -> Option<u32> {
        let mut v: Vec<u32> = self.peer_heights.lock().unwrap().iter().copied().collect();
        if v.len() < 3 {
            return None;
        }
        v.sort_unstable();
        Some(v[v.len() / 2].max(self.htip.load(Ordering::SeqCst)))
    }

    pub fn new(store: &'static Store, params: &'static ChainParams, budget: Budget, peers: Vec<String>) -> Shared {
        let tip = store.get_meta_u32("tip").unwrap_or(0);
        let htip = store.get_meta_u32("htip").unwrap_or(0);
        store.load_ids(htip);
        Shared {
            store,
            params,
            htip: htip.into(),
            ctip: tip.into(),
            vtip: tip.into(),
            flushed: tip.into(),
            stop: false.into(),
            abandon: false.into(),
            inflight: 0.into(),
            budget,
            sched: Mutex::new(Sched { next: tip + 1, requeue: VecDeque::new() }),
            cv: Condvar::new(),
            peers: Mutex::new(peers),
            started: Instant::now(),
            mempool: Mutex::new(Default::default()),
            relay: Mutex::new(Vec::new()),
            block_hint: false.into(),
            wallet: Mutex::new(None),
            script_bytes: 0.into(),
            peer_heights: Mutex::new(VecDeque::new()),
            stake: Mutex::new(StakeState::default()),
            watch: Mutex::new(if crate::index::on() { crate::index::load_watch(store) } else { HashMap::new() }),
            staged: crate::stage::on(),
            stage: crate::stage::load_stage(store).into(),
            stored: store.get_meta_u32("stored").unwrap_or(tip).max(tip).into(),
            headers_done: false.into(),
            init_phase: 0.into(),
            phase_target: 0.into(),
            import: crate::ctx::get("IMPORT").and_then(|d| crate::store::Import::open(std::path::Path::new(&d)).ok()),
        }
    }

    pub fn log(&self, s: &str) {
        // several chains in one process (chaind run): each line says which
        if crate::ctx::flag("RUN") {
            eprintln!("[{:>7.1}s] {}: {s}", self.started.elapsed().as_secs_f64(), self.params.name);
            return;
        }
        eprintln!("[{:>7.1}s] {s}", self.started.elapsed().as_secs_f64());
    }

    pub fn peers(&self) -> Vec<String> {
        self.peers.lock().unwrap().clone()
    }

    /// Block locator from the best header: the last ten, then doubling steps, then genesis.
    pub fn locator(&self) -> Vec<Hash256> {
        let mut h = self.htip.load(Ordering::SeqCst) as i64;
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

    /// The next blocks to download: within the headers, at most so far ahead of the connected tip, and only
    /// while the downloaded-but-not-connected bytes stay under budget. None when stopping.
    pub fn next_task(&self, n: u32) -> Option<Vec<(u32, Hash256)>> {
        let mut s = self.sched.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(t) = s.requeue.pop_front() {
                return Some(t);
            }
            let ctip = self.base();
            s.next = s.next.max(ctip + 1);
            let mut limit = self.htip.load(Ordering::SeqCst).min(ctip + 4000);
            if self.staged && self.stage.load(Ordering::SeqCst) == crate::stage::INIT {
                limit = limit.min(self.phase_target.load(Ordering::SeqCst));
            }
            if s.next <= limit && self.inflight.load(Ordering::SeqCst) < self.budget.inflight_bytes && crate::stage::may_download(self) {
                let end = (s.next + n - 1).min(limit);
                let t: Vec<(u32, Hash256)> = (s.next..=end).filter_map(|h| self.store.id_at(h).map(|id| (h, id))).collect();
                s.next = end + 1;
                if !t.is_empty() {
                    return Some(t);
                }
            }
            s = self.cv.wait_timeout(s, Duration::from_millis(500)).unwrap().0;
        }
    }

    /// Where the downloads go on from: the raw blocks on disk (staged), else the connected tip
    pub fn base(&self) -> u32 {
        if self.staged { self.stored.load(Ordering::SeqCst) } else { self.ctip.load(Ordering::SeqCst) }
    }

    pub fn requeue(&self, t: Vec<(u32, Hash256)>) {
        let ctip = self.base();
        let t: Vec<_> = t.into_iter().filter(|x| x.0 > ctip).collect();
        if !t.is_empty() {
            self.sched.lock().unwrap().requeue.push_back(t);
        }
        self.cv.notify_all();
    }

    /// The best chain changed from `from` up: what was scheduled there is for the old chain.
    fn reset_from(&self, from: u32) {
        let mut s = self.sched.lock().unwrap();
        s.next = s.next.min(from);
        for t in s.requeue.iter_mut() {
            t.retain(|x| x.0 < from);
        }
        s.requeue.retain(|t| !t.is_empty());
        self.cv.notify_all();
    }

    pub fn wake(&self) {
        self.cv.notify_all();
    }
}

/// A coin a connected-but-unchecked block spends, owned (its scripts run on another thread).
#[derive(Clone)]
struct SpentCoin {
    time: u32,
    value: u64,
    script: Vec<u8>,
    height: u32,
    coinbase: bool,
    pegout: bool,
}

struct Entry {
    coin: Option<Coin>,
    /// not in LMDB (made since the last write): spending it needs no delete there
    fresh: bool,
    /// CHAIND_INDEX: the address of a coin that goes (coin None): its address index entry goes with it
    akey: Option<crate::index::AKey>,
}

pub fn is_unspendable(p: &ChainParams, script: &[u8]) -> bool {
    // as Core (CScript::IsUnspendable): OP_RETURN outputs never enter the coin set; from 0.15-based nodes on
    // (here: the SegWit chains) neither do scripts over MAX_SCRIPT_SIZE
    script.first() == Some(&0x6a) || (p.format.segwit && script.len() > 10_000)
}

/// [`is_unspendable`] for an output: PPCoin-style chains (Kotia, CTxOut::IsUnspendable) also drop empty outputs
/// (value 0, no script: the empty first output of every coinstake and the coinbase of a staked block).
pub fn output_unspendable(p: &ChainParams, value: u64, script: &[u8]) -> bool {
    is_unspendable(p, script) || (p.format.tx_time && value == 0 && script.is_empty())
}

/// A block spends coin `k`: a coin made since the last write just goes, one in LMDB is marked for deletion.
/// Returns the bytes the cache grew by.
fn cache_spend(cache: &mut HashMap<OutKey, Entry>, k: OutKey, akey: Option<crate::index::AKey>) -> usize {
    match cache.get(&k) {
        Some(e) if e.fresh => {
            cache.remove(&k);
            0
        }
        _ => {
            cache.insert(k, Entry { coin: None, fresh: false, akey });
            36 + 64
        }
    }
}

/// A block makes coin `k`. Returns the bytes the cache grew by.
fn cache_create(cache: &mut HashMap<OutKey, Entry>, k: OutKey, coin: Coin) -> usize {
    let fresh = !cache.contains_key(&k);
    let n = 36 + 64 + coin.script.len();
    cache.insert(k, Entry { coin: Some(coin), fresh, akey: None });
    n
}

/// Take one connected (not yet written) block back out of the coin cache: the coins it made go, the coins it
/// spent (its undo record) come back. A coin it made that the cache already had to put to LMDB is deleted
/// there; a coin that comes back is always put (it may or may not be in LMDB; putting it is right either way).
fn take_back(cache: &mut HashMap<OutKey, Entry>, created: &[(OutKey, Option<crate::index::AKey>)], undo: Vec<(OutKey, Coin)>) {
    for (k, akey) in created {
        match cache.get(k) {
            Some(e) if e.fresh => {
                cache.remove(k);
            }
            _ => {
                cache.insert(*k, Entry { coin: None, fresh: false, akey: *akey });
            }
        }
    }
    for (k, c) in undo {
        cache.insert(k, Entry { coin: Some(c), fresh: false, akey: None });
    }
}

pub struct Connector {
    sh: Arc<Shared>,
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    pending: BTreeMap<u32, (Hash256, Arc<Block>, Vec<u8>)>,
    retries: HashMap<u32, u32>,
    cache: HashMap<OutKey, Entry>,
    cache_bytes: usize,
    /// CHAIND_INDEX: data transactions' inputs and watched transactions' heights, written with the coins
    /// the arcade's index in this pass (arcade.rs; CHAIND_INDEX)
    arcade: Option<crate::arcade::Arcade>,
    idx_watch: Vec<(Hash256, u32)>,
    done: std::collections::BTreeSet<u32>,
    draining: bool,
    rtxn: Option<heed::RoTxn<'static>>,
    last_log: Instant,
    last_log_ctip: u32,
    pub scripts_checked: Arc<AtomicU64>,
    inputs_seen: u64,
    want_flush: Vec<Sender<u32>>,
    /// when the connected tip last moved (to notice a block that never comes)
    moved_at: Instant,
    moved_tip: u32,
    stalls: u64,
    script_sizes: HashMap<u32, u64>,
    /// for each block connected since the last write: where its entries in `idx_data` and `idx_watch` start
    idx_marks: Vec<(u32, usize, usize)>,
    /// staged: undo records not yet written (height -> record)
    undo_pending: BTreeMap<u32, Vec<u8>>,
    /// staged: when `stored` was last written to the meta table
    stored_at: Instant,
    stored_written: u32,
    /// Kotia: stake modifier and last blocks of each kind
    pos: Option<crate::kotia::PosState>,
}

fn header_rules(p: &ChainParams, h: &Header, parent: &Header, height: u32, below: &[Header]) -> Result<(), String> {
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
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    check_context(p, h, height, below, now).map_err(|e| e.to_string())
}

/// Where each transaction of a raw block starts and how long it is (for the tx index).
#[allow(dead_code)]
fn tx_spans(b: &Block) -> Vec<(u32, u32)> {
    let mut off = 80 + b.auxpow.as_ref().map_or(0, |a| a.raw.len());
    let mut v = Vec::new();
    arcade_chain::encode::write_varint(&mut v, b.txs.len() as u64);
    off += v.len();
    b.txs
        .iter()
        .map(|t| {
            let s = (off as u32, t.raw.len() as u32);
            off += t.raw.len();
            s
        })
        .collect()
}

impl Connector {
    pub fn new(sh: Arc<Shared>, rx: Receiver<Msg>, tx: Sender<Msg>) -> Connector {
        Connector {
            sh,
            rx,
            tx,
            pending: BTreeMap::new(),
            retries: HashMap::new(),
            cache: HashMap::new(),
            cache_bytes: 0,
            arcade: None,
            idx_watch: Vec::new(),
            done: Default::default(),
            draining: false,
            rtxn: None,
            last_log: Instant::now(),
            last_log_ctip: 0,
            scripts_checked: Arc::new(AtomicU64::new(0)),
            inputs_seen: 0,
            want_flush: Vec::new(),
            moved_at: Instant::now(),
            moved_tip: 0,
            stalls: 0,
            script_sizes: HashMap::new(),
            idx_marks: Vec::new(),
            undo_pending: BTreeMap::new(),
            stored_at: Instant::now(),
            stored_written: 0,
            pos: None,
        }
    }

    fn store(&self) -> &'static Store {
        self.sh.store
    }

    /// Genesis on an empty store: its header at height 0 (its coins never count, as in Core).
    pub fn init(&mut self) {
        let st = self.store();
        if st.id_at(0).is_none() {
            let g = self.sh.params.genesis_header().expect("genesis header");
            st.put_header(0, &self.sh.params.genesis_hash(), &g);
            let mut w = st.env.write_txn().unwrap();
            st.meta.put(&mut w, b"htip", &0u32.to_le_bytes()).unwrap();
            st.meta.put(&mut w, b"tip", &0u32.to_le_bytes()).unwrap();
            w.commit().unwrap();
            st.sync_files();
        }
    }

    /// The headers under `height`, parent first (for the time and difficulty rules).
    fn below(&self, height: u32) -> Vec<Header> {
        let st = self.store();
        (0..MEDIAN_TIME_SPAN as u32).take_while(|i| *i < height).filter_map(|i| st.header(height - 1 - i).map(|x| x.1)).collect()
    }

    fn work_of(&self, bits: u32) -> U256 {
        self.sh.params.header_work(bits, PowCheck::Verified)
    }

    /// Put a batch of (work-checked) headers on the best chain; returns the new best height.
    fn apply_headers(&mut self, batch: Vec<(Hash256, HeaderEntry)>) -> Result<u32, String> {
        let st = self.store();
        let htip = self.sh.htip.load(Ordering::SeqCst);
        let first = &batch[0].1.header;
        let fork = if st.id_at(htip) == Some(first.prev) {
            htip
        } else {
            st.height_of(&first.prev).ok_or("the headers do not connect to our chain")?
        };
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
        if fork < htip {
            // a competing branch: only if it has more work than ours above the fork
            let ours = (fork + 1..=htip).filter_map(|h| st.header(h)).fold(U256::ZERO, |a, (_, h)| a.checked_add(self.work_of(h.bits)).unwrap_or(U256::MAX));
            let theirs = batch.iter().fold(U256::ZERO, |a, (_, e)| a.checked_add(self.work_of(e.header.bits)).unwrap_or(U256::MAX));
            if theirs <= ours {
                return Ok(htip);
            }
            if let Some(cp) = self.sh.params.last_checkpoint(htip).filter(|cp| fork < *cp) {
                return Err(format!("forks below the checkpoint at {cp}"));
            }
            self.sh.log(&format!("reorg: a branch from height {fork} with more work replaces {} headers", htip - fork));
            if fork < self.sh.ctip.load(Ordering::SeqCst) {
                self.disconnect_to(fork);
            }
            // staged: the raw blocks above the fork are of the old branch; they come again
            if self.sh.staged && fork < self.sh.stored.load(Ordering::SeqCst) {
                self.sh.stored.store(fork, Ordering::SeqCst);
            }
            self.sh.reset_from(fork + 1);
        }
        // check them in order against the chain under them
        let mut below = self.below(fork + 1);
        let mut parent = st.header(fork).ok_or("parent header missing")?.1;
        let mut w = st.env.write_txn().map_err(|e| e.to_string())?;
        // the old branch's ids above the fork leave the index
        for h in fork + 1..=htip {
            if let Some(id) = st.id_at(h) {
                st.unindex_id(&id);
            }
        }
        let mut height = fork;
        for (id, e) in batch {
            height += 1;
            if let Err(why) = header_rules(self.sh.params, &e.header, &parent, height, &below) {
                // keep what came before it
                height -= 1;
                if height > fork {
                    self.finish_headers(w, height, fork, htip);
                }
                return Err(format!("header {height}+1 {}: {why}", id.to_hex()));
            }
            st.put_header(height, id, &e.header);
            st.index_id(id, height);
            below.insert(0, e.header);
            below.truncate(MEDIAN_TIME_SPAN);
            parent = e.header;
        }
        self.finish_headers(w, height, fork, htip);
        Ok(height)
    }

    fn finish_headers(&self, mut w: heed::RwTxn, height: u32, fork: u32, old: u32) {
        let st = self.store();
        st.sync_files();
        st.meta.put(&mut w, b"htip", &height.to_le_bytes()).unwrap();
        w.commit().unwrap();
        self.sh.htip.store(height, Ordering::SeqCst);
        if height < old && fork < old {
            self.sh.reset_from(fork + 1);
        }
        self.sh.wake();
    }

    fn coin(&mut self, k: &OutKey) -> Option<Coin> {
        if let Some(e) = self.cache.get(k) {
            return e.coin.clone();
        }
        let st = self.store();
        if self.rtxn.is_none() {
            self.rtxn = Some(st.env.read_txn().unwrap());
        }
        let r = self.rtxn.as_ref().unwrap();
        st.coins.get(r, k).ok().flatten().and_then(Coin::decode)
    }

    /// Connect the next block: its coins, its coin and block rules; its scripts go to the workers.
    fn connect(&mut self, height: u32, id: Hash256, b: Arc<Block>, raw: Vec<u8>) -> Result<(), String> {
        let p = self.sh.params;
        let bip34 = p.block_rules.map_or(0, |r| r.bip34_height);
        let mut spent: Vec<Vec<SpentCoin>> = Vec::with_capacity(b.txs.len());
        let mut undo: Vec<(OutKey, Coin)> = Vec::new();
        let mut spent_keys: Vec<OutKey> = Vec::new();
        let mut created_mine: Vec<(OutKey, Coin)> = Vec::new();
        let wallet_on = self.sh.wallet.lock().unwrap().is_some();
        let index_on = crate::index::on();
        for tx in &b.txs {
            let mut sp = Vec::with_capacity(tx.inputs.len());
            if !tx.is_coinbase() {
                for inp in &tx.inputs {
                    let k = outkey(&inp.prevout.txid, inp.prevout.vout);
                    let c = self.coin(&k).ok_or_else(|| format!("tx {} spends a coin that does not exist or is spent (bad-txns-inputs-missingorspent)", tx.txid.to_hex()))?;
                    let akey = if index_on { crate::index::akey(&c.script) } else { None };
                    self.cache_bytes += cache_spend(&mut self.cache, k, akey);
                    if wallet_on {
                        spent_keys.push(k);
                    }
                    sp.push(SpentCoin { time: c.time, value: c.value, script: c.script.clone(), height: c.height, coinbase: c.coinbase, pegout: c.pegout });
                    if c.height != height {
                        undo.push((k, c));
                    }
                }
            }
            // BIP30: before BIP34 no transaction may overwrite one with unspent outputs
            if height < bip34 {
                for v in 0..tx.outputs.len() as u32 {
                    if self.coin(&outkey(&tx.txid, v)).is_some() {
                        return Err(format!("tx {} overwrites unspent outputs (bad-txns-BIP30)", tx.txid.to_hex()));
                    }
                }
            }
            for (v, o) in tx.outputs.iter().enumerate() {
                if output_unspendable(p, o.value, &o.script_pubkey) {
                    continue;
                }
                let k = outkey(&tx.txid, v as u32);
                let coin = Coin { value: o.value, height, coinbase: tx.is_coinbase() || tx.is_coinstake(), script: o.script_pubkey.clone(), pegout: tx.hogex && v > 0, time: tx.time.unwrap_or(0) };
                if wallet_on && self.sh.wallet.lock().unwrap().as_ref().is_some_and(|w| w.mine(&coin.script)) {
                    created_mine.push((k, coin.clone()));
                }
                self.cache_bytes += cache_create(&mut self.cache, k, coin);
            }
            spent.push(sp);
        }
        {
            let refs: Vec<Vec<Spent>> = spent
                .iter()
                .map(|v| v.iter().map(|s| Spent { value: s.value, script: &s.script, height: s.height, coinbase: s.coinbase, pegout: s.pegout }).collect())
                .collect();
            let st = self.store();
            let mtp = |h: u32| -> Option<u32> {
                let mut t: Vec<u32> = (0..11u32).take_while(|i| *i <= h).filter_map(|i| st.header(h - i).map(|x| x.1.time)).collect();
                t.sort_unstable();
                t.get(t.len() / 2).copied()
            };
            rules::check_info(p, &b, height, &refs, None, &mtp).map_err(|e| format!("tx {}: {}", e.tx.to_hex(), e.why))?;
        }
        // Kotia: stake, signature, difficulty, time stamps; the modifier moves on
        if p.format.tx_time {
            if self.pos.is_none() {
                self.pos = Some(crate::kotia::PosState::load(self.store(), height - 1));
            }
            let kernel = b.is_proof_of_stake().then(|| spent.get(1).and_then(|v| v.first())).flatten()
                .map(|s| crate::kotia::Kernel { value: s.value, height: s.height, tx_time: s.time });
            let staked = self.pos.as_mut().unwrap().check_and_step(p, &b, height, kernel)?;
            self.store().put_modifier(height, &self.pos.as_ref().unwrap().modifier, staked);
        }
        // the mempool loses what this block confirms or makes void; the wallet follows its coins
        self.sh.mempool.lock().unwrap().block_connected(&b.txs);
        if let Some(w) = self.sh.wallet.lock().unwrap().as_mut() {
            w.block(&spent_keys, created_mine);
        }
        let raw_len = raw.len() as u64;
        let st = self.store();
        if self.sh.staged {
            // the raw block is on disk already (init stage); undo only for the last few hundred blocks
            if height + crate::stage::UNDO_KEEP > self.sh.stored.load(Ordering::SeqCst) {
                self.undo_pending.insert(height, encode_undo(&undo));
            }
        } else {
            st.put_block(height, &raw);
            st.put_undo(height, &encode_undo(&undo));
        }
        // No transaction index (fixed rule since 2026-11-17): the database holds only the unspent coins.
        self.idx_marks.push((height, 0, self.idx_watch.len()));
        if index_on {
            // the arcade's rules, on this block's data transactions with the coins their inputs spent
            let txs: Vec<(u32, &[u8], Vec<(Option<String>, u64)>)> = b.txs.iter().zip(&spent).enumerate()
                .filter(|(pos, (tx, _))| *pos > 0 && crate::index::data_tx(tx))
                .map(|(pos, (tx, sp))| (pos as u32, &tx.raw[..], sp.iter().map(|s| (arcrules::script_address(&s.script), s.value)).collect()))
                .collect();
            if self.arcade.is_none() {
                // LMDB: one read transaction per thread; the coin lookups' one goes first
                self.rtxn = None;
                self.arcade = Some(crate::arcade::Arcade::load(&self.sh));
            }
            self.arcade.as_mut().unwrap().block(height, &txs);
            let mut w = self.sh.watch.lock().unwrap();
            if !w.is_empty() {
                for tx in &b.txs {
                    if let Some(h) = w.get_mut(&tx.txid) {
                        *h = height;
                        self.idx_watch.push((tx.txid, height));
                    }
                }
            }
        }
        self.inputs_seen += spent.iter().map(|s| s.len() as u64).sum::<u64>();
        self.sh.ctip.store(height, Ordering::SeqCst);
        let _ = id;
        let flags = if self.sh.staged && self.sh.stage.load(Ordering::SeqCst) < crate::stage::LIVE {
            None // the history (index stage): proof of work is trusted, as with assume-valid
        } else if p.format.tx_time {
            Some(crate::kotia::script_flags(b.header.time))
        } else if self.assumed_valid(height) {
            None
        } else {
            rules::script_flags(p, height, rules::verify_all_scripts())
        };
        match flags {
            Some(flags) => {
                let bytes: u64 = spent.iter().flatten().map(|s| s.script.len() as u64 + 48).sum::<u64>() + raw_len;
                self.script_sizes.insert(height, bytes);
                self.sh.script_bytes.fetch_add(bytes, Ordering::SeqCst);
                let (tx, counter, sh) = (self.tx.clone(), self.scripts_checked.clone(), self.sh.clone());
                rayon::spawn(move || {
                    // stopping: this block is taken back from the cache, its scripts are not needed (nothing is sent)
                    if sh.abandon.load(Ordering::Relaxed) {
                        return;
                    }
                    let r = b.txs.par_iter().zip(spent.par_iter()).skip(1).try_for_each(|(t, sp)| {
                        if sh.abandon.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        let refs: Vec<Spent> = sp.iter().map(|s| Spent { value: s.value, script: &s.script, height: s.height, coinbase: s.coinbase, pegout: s.pegout }).collect();
                        counter.fetch_add(refs.len() as u64, Ordering::Relaxed);
                        rules::tx_scripts(p, t, &refs, height, flags)
                    });
                    if !sh.abandon.load(Ordering::Relaxed) {
                        let _ = tx.send(Msg::Scripts(height, r));
                    }
                });
            }
            None => {
                // no scripts to wait for (assume valid, a chain without script rules): it counts as checked now;
                // only a Scripts message moved the verified tip before, so a run of such blocks filled the script
                // window and the sync stood still
                self.done.insert(height);
                self.advance_verified();
            }
        }
        Ok(())
    }

    /// CHAIND_ASSUME_VALID=<hash>: the block at `height` is that block or under it on our best chain, and the best
    /// headers go two weeks past it (as Core asks): its scripts need no check. Everything else of it still is.
    fn assumed_valid(&self, height: u32) -> bool {
        let Some(av) = rules::assume_valid_block() else { return false };
        let st = self.store();
        let Some(h) = st.height_of(&av) else { return false };
        if height > h || st.id_at(h) != Some(av) {
            return false;
        }
        let htip = self.sh.htip.load(Ordering::SeqCst);
        match (st.header(h), st.header(htip)) {
            (Some((_, a)), Some((_, t))) => htip > h && t.time >= a.time.saturating_add(14 * 86400),
            _ => false,
        }
    }

    fn advance_verified(&mut self) {
        let mut v = self.sh.vtip.load(Ordering::SeqCst);
        while self.done.remove(&(v + 1)) {
            v += 1;
        }
        self.sh.vtip.store(v, Ordering::SeqCst);
    }

    /// Write the coins, the tx index and the tip to LMDB (after the block files are on disk).
    fn flush(&mut self) {
        let st = self.store();
        let t0 = Instant::now();
        self.rtxn = None;
        st.sync_files();
        let ctip = self.sh.ctip.load(Ordering::SeqCst);
        let mut w = st.env.write_txn().unwrap();
        let mut entries: Vec<(OutKey, Entry)> = self.cache.drain().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let (mut puts, mut dels) = (0, 0);
        // a long write says how far it is (node-stop sees a process that writes nothing for minutes as hung:
        // LMDB writes through its map, which /proc/<pid>/io's rchar/wchar do not count)
        let mut said = Instant::now();
        for (i, (k, e)) in entries.iter().enumerate() {
            if i & 0xffff == 0 && said.elapsed() > Duration::from_secs(10) {
                self.sh.log(&format!("writing coins at {ctip}: {i} of {}", entries.len()));
                said = Instant::now();
            }
            match &e.coin {
                Some(c) => {
                    st.coins.put(&mut w, k, &c.encode()).unwrap();
                    puts += 1;
                }
                None if !e.fresh => {
                    let _ = st.coins.delete(&mut w, k);
                    dels += 1;
                }
                None => {}
            }
        }
        // the address index: from the same entries, in the same transaction
        let mut ntx = 0;
        if crate::index::on() {
            let mut ak: Vec<([u8; 57], bool)> = entries
                .iter()
                .filter_map(|(k, e)| match &e.coin {
                    Some(c) => crate::index::akey(&c.script).map(|a| (crate::index::addr_key(&a, k), true)),
                    None if !e.fresh => e.akey.map(|a| (crate::index::addr_key(&a, k), false)),
                    None => None,
                })
                .collect();
            ak.sort_unstable();
            for (k, put) in &ak {
                if *put {
                    st.addr.put(&mut w, k, &[]).unwrap();
                } else {
                    let _ = st.addr.delete(&mut w, k);
                }
            }
            for (t, h) in &self.idx_watch {
                st.watch.put(&mut w, &t.0, &h.to_le_bytes()).unwrap();
            }
            // the arcade's tables, in this same transaction
            if let Some(a) = self.arcade.as_mut() {
                ntx = a.unwritten.len();
                let keep_from = self.sh.stored.load(Ordering::SeqCst).saturating_sub(crate::stage::UNDO_KEEP) + 1;
                a.write(&self.sh, &mut w, keep_from);
            }
        }
        self.idx_watch.clear();
        self.idx_marks.clear();
        if self.sh.staged {
            for (h, u) in std::mem::take(&mut self.undo_pending) {
                st.undo_db.put(&mut w, &h.to_be_bytes(), &u).unwrap();
            }
            // keep only the last UNDO_KEEP blocks' undo
            let below = ctip.saturating_sub(crate::stage::UNDO_KEEP);
            // keys: height (4 bytes, the coins) and height + 'a' (the arcade's rows)
            let old: Vec<Vec<u8>> = st.undo_db.iter(&w).unwrap().filter_map(|x| x.ok()).map(|(k, _)| k.to_vec())
                .take_while(|k| u32::from_be_bytes(k[..4].try_into().unwrap()) < below).collect();
            for k in old {
                let _ = st.undo_db.delete(&mut w, &k);
            }
            st.meta.put(&mut w, b"stored", &self.sh.stored.load(Ordering::SeqCst).to_le_bytes()).unwrap();
        }
        st.meta.put(&mut w, b"tip", &ctip.to_le_bytes()).unwrap();
        if t0.elapsed() > Duration::from_secs(10) {
            self.sh.log(&format!("writing coins at {ctip}: committing"));
        }
        w.commit().unwrap();
        self.cache = HashMap::new();
        self.cache_bytes = 0;
        self.sh.flushed.store(ctip, Ordering::SeqCst);
        if t0.elapsed() > Duration::from_secs(1) {
            self.sh.log(&format!("wrote coins at {ctip}: {puts} new, {dels} spent, arcade rows of {ntx} blocks, in {:.1}s", t0.elapsed().as_secs_f64()));
        }
        for s in self.want_flush.drain(..) {
            let _ = s.send(ctip);
        }
    }

    /// Take blocks back down to `to` (a reorg below the connected tip): with what LMDB holds, so first
    /// wait for the scripts and write everything out.
    fn disconnect_to(&mut self, to: u32) {
        self.wait_scripts();
        self.flush();
        // the arcade's state, before any write transaction is open (LMDB: one read transaction per thread)
        if crate::index::on() && self.arcade.is_none() {
            self.rtxn = None;
            self.arcade = Some(crate::arcade::Arcade::load(&self.sh));
        }
        let st = self.store();
        let p = self.sh.params;
        let mut h = self.sh.ctip.load(Ordering::SeqCst);
        while h > to {
            let raw = st.block(h).expect("stored block");
            let b = Block::parse_with(&raw, &p.format).expect("stored block parses");
            let undo = decode_undo(&self.undo_of(h).unwrap_or_else(|| self.fatal(h, "a reorg deeper than the undo records kept"))).expect("undo parses");
            let mut w = st.env.write_txn().unwrap();
            let index_on = crate::index::on();
            for (i, tx) in b.txs.iter().enumerate().rev() {
                for (v, o) in tx.outputs.iter().enumerate() {
                    let k = outkey(&tx.txid, v as u32);
                    let _ = st.coins.delete(&mut w, &k);
                    if let Some(a) = crate::index::akey(&o.script_pubkey).filter(|_| index_on) {
                        let _ = st.addr.delete(&mut w, &crate::index::addr_key(&a, &k));
                    }
                }
                if let Some(txi) = st.txi {
                    let (k, kl) = txi_key(&tx.txid, h, i as u16);
                    let _ = txi.delete(&mut w, &k[..kl]);
                }
                if index_on {
                    if let Some(x) = self.sh.watch.lock().unwrap().get_mut(&tx.txid).filter(|x| **x == h) {
                        *x = 0;
                        let _ = st.watch.put(&mut w, &tx.txid.0, &0u32.to_le_bytes());
                    }
                }
            }
            for (k, c) in &undo {
                st.coins.put(&mut w, k, &c.encode()).unwrap();
                if let Some(a) = crate::index::akey(&c.script).filter(|_| crate::index::on()) {
                    st.addr.put(&mut w, &crate::index::addr_key(&a, k), &[]).unwrap();
                }
            }
            if index_on {
                if let Err(e) = self.arcade.as_mut().expect("arcade loaded").disconnect(&self.sh, &mut w, h) {
                    self.fatal(h, &e);
                }
            }
            if self.sh.staged {
                let _ = st.undo_db.delete(&mut w, &h.to_be_bytes());
            }
            h -= 1;
            st.meta.put(&mut w, b"tip", &h.to_le_bytes()).unwrap();
            w.commit().unwrap();
        }
        for a in [&self.sh.ctip, &self.sh.vtip, &self.sh.flushed] {
            a.store(to, Ordering::SeqCst);
        }
        let drop: Vec<u32> = self.pending.keys().copied().collect();
        for k in drop {
            if let Some((_, _, raw)) = self.pending.remove(&k) {
                self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
            }
        }
        self.pos = None;   // read again from the store at the next block
        self.sh.mempool.lock().unwrap().clear();
        if let Some(w) = self.sh.wallet.lock().unwrap().as_mut() {
            let _ = w.rescan(st);
        }
        self.sh.log(&format!("took blocks back to {to}"));
    }

    fn wait_scripts(&mut self) {
        while self.sh.vtip.load(Ordering::SeqCst) < self.sh.ctip.load(Ordering::SeqCst) {
            match self.rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Msg::Scripts(h, r)) => {
                    if let Err(e) = r {
                        self.fatal(h, &format!("tx {}: {}", e.tx.to_hex(), e.why));
                    }
                    self.done.insert(h);
                    if let Some(b) = self.script_sizes.remove(&h) {
                        self.sh.script_bytes.fetch_sub(b, Ordering::SeqCst);
                    }
                    self.advance_verified();
                }
                Ok(Msg::Block(h, id, Ok(b), raw)) => self.take_block(h, id, b, raw),
                Ok(Msg::Block(h, _, Err(_), raw)) => {
                    self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
                    let _ = h;
                }
                Ok(Msg::Headers(_, r)) => {
                    let _ = r.send(Err("busy, try again".into()));
                }
                Ok(Msg::Flush(s)) => self.want_flush.push(s),
                Err(_) => {}
            }
        }
    }

    fn fatal(&self, height: u32, why: &str) -> ! {
        self.sh.log(&format!("BLOCK {height} BREAKS THE RULES: {why}"));
        self.sh.log("stopping: the coins on disk are those of the last block that passed; nothing after it was written");
        self.sh.stop.store(true, Ordering::SeqCst);
        std::process::exit(2);
    }

    /// Stopping: write what has passed every check and end, without waiting for the scripts still running
    /// (while syncing that may be thousands of blocks, minutes of work): the blocks above the verified tip
    /// are taken back from the coin cache, so the coins written are exactly those of the verified tip. Their
    /// block and undo data stay in the files above the tip on disk and are written again after a restart.
    fn stop_now(&mut self) {
        self.sh.abandon.store(true, Ordering::SeqCst);
        // what the workers have finished already still counts
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Scripts(h, r) => {
                    if let Err(e) = r {
                        self.fatal(h, &format!("tx {}: {}", e.tx.to_hex(), e.why));
                    }
                    self.done.insert(h);
                    self.advance_verified();
                }
                Msg::Headers(_, r) => {
                    let _ = r.send(Err("stopping".into()));
                }
                Msg::Flush(s) => self.want_flush.push(s),
                Msg::Block(..) => {}
            }
        }
        self.advance_verified();
        let (ctip, vtip) = (self.sh.ctip.load(Ordering::SeqCst), self.sh.vtip.load(Ordering::SeqCst));
        if ctip > vtip {
            let t = Instant::now();
            self.take_back_cached(vtip);
            self.sh.log(&format!("stopping: blocks {}..{ctip} not fully checked yet, taken back ({:.1}s)", vtip + 1, t.elapsed().as_secs_f64()));
        }
        self.sh.log(&format!("stopping: writing {} coin changes", self.cache.len()));
        self.flush();
        self.sh.log(&format!("stopped at {}", self.sh.ctip.load(Ordering::SeqCst)));
    }

    /// Take the blocks above `to` (connected since the last write, not yet written) back out of the coin cache
    /// and the tx index queue, newest first; afterwards the cache holds the coins of block `to`.
    fn take_back_cached(&mut self, to: u32) {
        let st = self.store();
        let p = self.sh.params;
        assert!(to >= self.sh.flushed.load(Ordering::SeqCst), "only blocks not yet written can be taken back from the cache");
        let mut h = self.sh.ctip.load(Ordering::SeqCst);
        while h > to {
            let raw = st.block(h).expect("connected block in the file");
            let b = Block::parse_with(&raw, &p.format).expect("connected block parses");
            let undo = decode_undo(&self.undo_of(h).expect("undo of a connected block")).expect("undo parses");
            let index_on = crate::index::on();
            let created: Vec<(OutKey, Option<crate::index::AKey>)> = b
                .txs
                .iter()
                .flat_map(|tx| {
                    tx.outputs
                        .iter()
                        .enumerate()
                        .filter(|(_, o)| !output_unspendable(p, o.value, &o.script_pubkey))
                        .map(|(v, o)| (outkey(&tx.txid, v as u32), if index_on { crate::index::akey(&o.script_pubkey) } else { None }))
                })
                .collect();
            take_back(&mut self.cache, &created, undo);
            h -= 1;
        }
        let &(_, _, at_watch) = self.idx_marks.iter().find(|m| m.0 == to + 1).expect("index mark of the first block taken back");
        if let Some(a) = self.arcade.as_mut() {
            a.take_back(to);
        }
        let gone: Vec<Hash256> = self.idx_watch.drain(at_watch..).map(|x| x.0).collect();
        let mut w = self.sh.watch.lock().unwrap();
        for t in gone {
            if let Some(h) = w.get_mut(&t) {
                *h = 0;
            }
        }
        drop(w);
        self.idx_marks.retain(|m| m.0 <= to);
        self.done.retain(|x| *x <= to);
        self.sh.ctip.store(to, Ordering::SeqCst);
    }

    /// The undo record of block `h`: not yet written, in the short undo table (staged), or in undo.dat
    fn undo_of(&self, h: u32) -> Option<Vec<u8>> {
        if !self.sh.staged {
            return self.store().undo(h);
        }
        if let Some(u) = self.undo_pending.get(&h) {
            return Some(u.clone());
        }
        let st = self.store();
        let r = st.env.read_txn().ok()?;
        st.undo_db.get(&r, &h.to_be_bytes()).ok().flatten().map(|v| v.to_vec())
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Headers(batch, reply) => {
                let r = self.apply_headers(batch);
                let _ = reply.send(r);
            }
            Msg::Block(h, id, Ok(b), raw) => self.take_block(h, id, b, raw),
            Msg::Block(h, id, Err(why), raw) => {
                self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
                let n = self.retries.entry(h).or_insert(0);
                *n += 1;
                self.sh.log(&format!("block {h} from a peer is unusable ({why}), asking again"));
                if *n > 5 {
                    self.fatal(h, &why);
                }
                self.sh.requeue(vec![(h, id)]);
            }
            Msg::Scripts(h, r) => {
                if let Err(e) = r {
                    self.fatal(h, &format!("tx {}: {}", e.tx.to_hex(), e.why));
                }
                self.done.insert(h);
                if let Some(b) = self.script_sizes.remove(&h) {
                    self.sh.script_bytes.fetch_sub(b, Ordering::SeqCst);
                }
                self.advance_verified();
            }
            Msg::Flush(s) => self.want_flush.push(s),
        }
    }

    /// Write the raw blocks that came in order (staged: they go to disk as they come, nothing else is done with them
    /// in the init stage); the count reaches the meta table now and then (and at every flush)
    fn store_downloaded(&mut self) {
        let st = self.store();
        let mut stored = self.sh.stored.load(Ordering::SeqCst);
        let start = stored;
        while let Some((_, _, raw)) = self.pending.remove(&(stored + 1)) {
            st.put_block(stored + 1, &raw);
            self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
            stored += 1;
        }
        if stored != start {
            self.sh.stored.store(stored, Ordering::SeqCst);
            self.sh.wake();
        }
        // init, blocks phase done: headers again
        if self.sh.stage.load(Ordering::SeqCst) == crate::stage::INIT && self.sh.init_phase.load(Ordering::SeqCst) == 1
            && stored >= self.sh.phase_target.load(Ordering::SeqCst) {
            self.sh.log(&format!("init: blocks phase done, {stored} blocks on disk; headers phase again"));
            self.sh.init_phase.store(0, Ordering::SeqCst);
            self.sh.block_hint.store(true, Ordering::SeqCst);
        }
        if self.stored_at.elapsed() > Duration::from_secs(10) && self.stored_written != stored {
            self.write_stored();
        }
    }

    fn write_stored(&mut self) {
        let st = self.store();
        st.sync_files();
        let mut w = st.env.write_txn().unwrap();
        let stored = self.sh.stored.load(Ordering::SeqCst);
        st.meta.put(&mut w, b"stored", &stored.to_le_bytes()).unwrap();
        w.commit().unwrap();
        self.stored_at = Instant::now();
        self.stored_written = stored;
    }

    /// The staged chain (stage.rs): init -> index -> live
    pub fn run_staged(mut self) {
        let mut moved = (self.sh.stored.load(Ordering::SeqCst), Instant::now());
        loop {
            if self.sh.stop.load(Ordering::Relaxed) {
                self.store_downloaded();
                self.write_stored();
                self.stop_now();
                crate::stage::release(&self.sh);
                return;
            }
            self.store_downloaded();
            let st = self.store();
            let (stored, htip) = (self.sh.stored.load(Ordering::SeqCst), self.sh.htip.load(Ordering::SeqCst));
            let stage = self.sh.stage.load(Ordering::SeqCst);
            // init -> index: every block of the peers' best chain is on disk
            if stage == crate::stage::INIT && htip > 0 && stored == htip && self.sh.headers_done.load(Ordering::SeqCst) {
                self.write_stored();
                crate::stage::set(&self.sh, crate::stage::INDEX);
                crate::stage::release(&self.sh);
                self.sh.log(&format!("init done: {stored} blocks on disk in {:.0}s; index pass from block {}", self.sh.started.elapsed().as_secs_f64(), self.sh.ctip.load(Ordering::SeqCst) + 1));
            }
            // index and live: connect the blocks on disk, in order
            if self.sh.stage.load(Ordering::SeqCst) >= crate::stage::INDEX {
                loop {
                    let (ctip, vtip) = (self.sh.ctip.load(Ordering::SeqCst), self.sh.vtip.load(Ordering::SeqCst));
                    let scripts_full = ctip > vtip && self.sh.script_bytes.load(Ordering::SeqCst) as usize >= self.sh.budget.cache_bytes / 2;
                    if ctip >= self.sh.stored.load(Ordering::SeqCst) || self.sh.stop.load(Ordering::Relaxed) || self.draining
                        || ctip - vtip >= self.sh.budget.script_window || scripts_full || self.cache_bytes >= self.sh.budget.cache_bytes {
                        break;
                    }
                    let h = ctip + 1;
                    let id = st.id_at(h).expect("header of a stored block");
                    let raw = st.block(h).expect("stored block");
                    let b = match crate::net::prep(self.sh.params, id, &raw) {
                        Ok(b) => b,
                        Err(e) => self.fatal(h, &format!("the block on disk: {e}")),
                    };
                    if let Err(why) = self.connect(h, id, b, raw) {
                        self.fatal(h, &why);
                    }
                }
                let (ctip, vtip) = (self.sh.ctip.load(Ordering::SeqCst), self.sh.vtip.load(Ordering::SeqCst));
                if self.sh.stage.load(Ordering::SeqCst) == crate::stage::INDEX && ctip == self.sh.stored.load(Ordering::SeqCst) && ctip == vtip && ctip == self.sh.htip.load(Ordering::SeqCst) {
                    self.flush();
                    crate::stage::set(&self.sh, crate::stage::LIVE);
                    self.sh.log(&format!("index pass done at block {ctip} ({:.0}s since start); live: every new block fully checked", self.sh.started.elapsed().as_secs_f64()));
                }
            }
            let (ctip, vtip, flushed) = (self.sh.ctip.load(Ordering::SeqCst), self.sh.vtip.load(Ordering::SeqCst), self.sh.flushed.load(Ordering::SeqCst));
            let stored = self.sh.stored.load(Ordering::SeqCst);
            let live = self.sh.stage.load(Ordering::SeqCst) == crate::stage::LIVE;
            let want = self.cache_bytes >= self.sh.budget.cache_bytes
                || ctip >= flushed + 100_000
                || (ctip == stored && ctip > flushed && (live || ctip == htip))
                || !self.want_flush.is_empty();
            self.draining = want;
            if want && vtip == ctip {
                self.flush();
                self.draining = false;
            }
            // a block that never comes: ask for it again
            if stored != moved.0 {
                moved = (stored, Instant::now());
            } else if !self.pending.is_empty() && moved.1.elapsed() > Duration::from_secs(15) {
                let first = *self.pending.keys().next().unwrap();
                let gap: Vec<(u32, Hash256)> = (stored + 1..first.min(stored + 65)).filter_map(|h| st.id_at(h).map(|id| (h, id))).collect();
                if !gap.is_empty() {
                    self.stalls += 1;
                    self.sh.log(&format!("blocks {}..{} did not come in 15 s, asking again (stall {})", gap[0].0, gap[gap.len() - 1].0, self.stalls));
                    self.sh.requeue(gap);
                }
                moved.1 = Instant::now();
            }
            let every = if live && flushed == ctip { 300 } else { 15 };
            if self.last_log.elapsed() >= Duration::from_secs(every) {
                let secs = self.last_log.elapsed().as_secs_f64();
                self.sh.log(&format!(
                    "{} | headers {htip} | on disk {stored} | indexed {ctip} ({:.0}/s) | scripts ok {vtip} | written {flushed} | cache {} MB | waiting {} blocks ({} MB) | {}",
                    crate::stage::phase_name(&self.sh),
                    (ctip - self.last_log_ctip) as f64 / secs,
                    self.cache_bytes >> 20,
                    self.pending.len(),
                    self.sh.inflight.load(Ordering::SeqCst) >> 20,
                    crate::mem()
                ));
                self.last_log = Instant::now();
                self.last_log_ctip = ctip;
            }
            if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(100)) {
                self.handle(m);
                // a burst of downloads: take them all before looking around again
                while let Ok(m) = self.rx.try_recv() {
                    self.handle(m);
                }
            }
        }
    }

    fn take_block(&mut self, h: u32, id: Hash256, b: Arc<Block>, raw: Vec<u8>) {
        if h <= self.sh.base() || self.store().id_at(h) != Some(id) {
            self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
            return;
        }
        if let Some(old) = self.pending.insert(h, (id, b, raw)) {
            self.sh.inflight.fetch_sub(old.2.len() as u64, Ordering::SeqCst);
        }
    }

    pub fn run(mut self) {
        loop {
            if self.sh.stop.load(Ordering::Relaxed) {
                self.stop_now();
                return;
            }
            // connect what is next, while the script window and the coin cache allow
            loop {
                let (ctip, vtip) = (self.sh.ctip.load(Ordering::SeqCst), self.sh.vtip.load(Ordering::SeqCst));
                let scripts_full = ctip > vtip && self.sh.script_bytes.load(Ordering::SeqCst) as usize >= self.sh.budget.cache_bytes / 2;
                if self.sh.stop.load(Ordering::Relaxed) || self.draining || ctip - vtip >= self.sh.budget.script_window || scripts_full || self.cache_bytes >= self.sh.budget.cache_bytes {
                    break;
                }
                let Some((id, b, raw)) = self.pending.remove(&(ctip + 1)) else { break };
                let len = raw.len() as u64;
                if let Err(why) = self.connect(ctip + 1, id, b, raw) {
                    self.fatal(ctip + 1, &why);
                }
                self.sh.inflight.fetch_sub(len, Ordering::SeqCst);
                self.sh.wake();
            }
            let (ctip, vtip, htip, flushed) = (
                self.sh.ctip.load(Ordering::SeqCst),
                self.sh.vtip.load(Ordering::SeqCst),
                self.sh.htip.load(Ordering::SeqCst),
                self.sh.flushed.load(Ordering::SeqCst),
            );
            let want = self.cache_bytes >= self.sh.budget.cache_bytes
                || ctip >= flushed + 100_000
                || (ctip == htip && ctip > flushed)
                || !self.want_flush.is_empty();
            // stop connecting while the scripts catch up for a write; if the reason went away meanwhile (the headers
            // moved on), go on connecting
            self.draining = want;
            if want && vtip == ctip {
                self.flush();
                self.draining = false;
            }
            // a block that never comes (lost by a peer, or its answer went astray): ask for it again
            if ctip != self.moved_tip {
                self.moved_tip = ctip;
                self.moved_at = Instant::now();
            } else if !self.pending.is_empty() && !self.draining && ctip == vtip && self.moved_at.elapsed() > Duration::from_secs(15) {
                let first = *self.pending.keys().next().unwrap();
                let st = self.store();
                let gap: Vec<(u32, Hash256)> = (ctip + 1..first.min(ctip + 65)).filter_map(|h| st.id_at(h).map(|id| (h, id))).collect();
                if !gap.is_empty() {
                    self.stalls += 1;
                    self.sh.log(&format!("blocks {}..{} did not come in 15 s, asking again (stall {})", gap[0].0, gap[gap.len() - 1].0, self.stalls));
                    self.sh.requeue(gap);
                }
                self.moved_at = Instant::now();
            }
            // every 15 s while catching up, every 5 minutes at the tip
            let every = if ctip + 6 >= htip && flushed == ctip { 300 } else { 15 };
            if self.last_log.elapsed() >= Duration::from_secs(every) {
                let secs = self.last_log.elapsed().as_secs_f64();
                self.sh.log(&format!(
                    "headers {htip} | connected {ctip} ({:.0}/s) | scripts ok {vtip} | on disk {flushed} | cache {} MB | waiting {} blocks ({} MB) | inputs {} checked {} | {}",
                    (ctip - self.last_log_ctip) as f64 / secs,
                    self.cache_bytes >> 20,
                    self.pending.len(),
                    self.sh.inflight.load(Ordering::SeqCst) >> 20,
                    self.inputs_seen,
                    self.scripts_checked.load(Ordering::Relaxed),
                    crate::mem()
                ));
                self.last_log = Instant::now();
                self.last_log_ctip = ctip;
            }
            match self.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Msg::Headers(batch, reply)) => {
                    let r = self.apply_headers(batch);
                    let _ = reply.send(r);
                }
                Ok(Msg::Block(h, id, Ok(b), raw)) => self.take_block(h, id, b, raw),
                Ok(Msg::Block(h, id, Err(why), raw)) => {
                    self.sh.inflight.fetch_sub(raw.len() as u64, Ordering::SeqCst);
                    let n = self.retries.entry(h).or_insert(0);
                    *n += 1;
                    self.sh.log(&format!("block {h} from a peer is unusable ({why}), asking again"));
                    if *n > 5 {
                        self.fatal(h, &why);
                    }
                    self.sh.requeue(vec![(h, id)]);
                }
                Ok(Msg::Scripts(h, r)) => {
                    if let Err(e) = r {
                        self.fatal(h, &format!("tx {}: {}", e.tx.to_hex(), e.why));
                    }
                    self.done.insert(h);
                    if let Some(b) = self.script_sizes.remove(&h) {
                        self.sh.script_bytes.fetch_sub(b, Ordering::SeqCst);
                    }
                    self.advance_verified();
                }
                Ok(Msg::Flush(s)) => self.want_flush.push(s),
                Err(_) => {}
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn coin(v: u64, height: u32) -> Coin {
        let mut script = vec![0x76, 0xa9, 0x14];
        script.extend_from_slice(&[v as u8; 20]);
        script.extend_from_slice(&[0x88, 0xac]);
        Coin { value: v, height, coinbase: false, script, pegout: false, time: 0 }
    }

    fn key(n: u32) -> OutKey {
        let mut k = [0u8; 36];
        k[..4].copy_from_slice(&n.to_le_bytes());
        k
    }

    /// LMDB after a write of `cache` (as flush does: put the coins, delete what is gone and was in LMDB).
    fn written(db: &BTreeMap<OutKey, Vec<u8>>, cache: &HashMap<OutKey, Entry>) -> BTreeMap<OutKey, Vec<u8>> {
        let mut d = db.clone();
        for (k, e) in cache {
            match &e.coin {
                Some(c) => {
                    d.insert(*k, c.encode());
                }
                None if !e.fresh => {
                    d.remove(k);
                }
                None => assert!(!d.contains_key(k), "a fresh entry must not be in LMDB"),
            }
        }
        d
    }

    /// The address index after a write of `cache` (as flush does), and what it must be: the coin set's addresses.
    fn addr_written(da: &std::collections::BTreeSet<[u8; 57]>, cache: &HashMap<OutKey, Entry>) -> std::collections::BTreeSet<[u8; 57]> {
        let mut d = da.clone();
        for (k, e) in cache {
            match &e.coin {
                Some(c) => {
                    d.insert(crate::index::addr_key(&crate::index::akey(&c.script).unwrap(), k));
                }
                None if !e.fresh => {
                    d.remove(&crate::index::addr_key(&e.akey.expect("a coin that goes knows its address"), k));
                }
                None => {}
            }
        }
        d
    }

    fn addr_of(coins: &BTreeMap<OutKey, Vec<u8>>) -> std::collections::BTreeSet<[u8; 57]> {
        coins.iter().map(|(k, v)| crate::index::addr_key(&crate::index::akey(&Coin::decode(v).unwrap().script).unwrap(), k)).collect()
    }

    /// Blocks connected as `connect` does (spend, then make), some written, the rest taken back again:
    /// LMDB ends exactly as it was after the block taken back to, for every split point.
    #[test]
    fn take_back_gives_the_coins_of_the_verified_tip() {
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for round in 0..200 {
            let mut db: BTreeMap<OutKey, Vec<u8>> = BTreeMap::new();
            let mut da = std::collections::BTreeSet::new();
            let mut live: Vec<(OutKey, Coin)> = Vec::new();
            for n in 0..20 {
                let c = coin(n as u64, 0);
                db.insert(key(n), c.encode());
                da.insert(crate::index::addr_key(&crate::index::akey(&c.script).unwrap(), &key(n)));
                live.push((key(n), c));
            }
            let mut cache: HashMap<OutKey, Entry> = HashMap::new();
            let mut fresh_key = 1000 + round * 10_000;
            let (blocks, write_at) = (30u32, (next() % 15) as u32);
            let mut states = Vec::new(); // LMDB as it should be after each block
            let mut blocks_data: Vec<(Vec<(OutKey, Option<crate::index::AKey>)>, Vec<(OutKey, Coin)>)> = Vec::new();
            for h in 1..=blocks {
                let (mut created, mut undo) = (Vec::new(), Vec::new());
                for _ in 0..(next() % 4) {
                    // a tx: spends 0..2 live coins (some made in this very block: not in the undo record), makes 1..3
                    for _ in 0..(next() % 3) {
                        if live.is_empty() {
                            break;
                        }
                        let (k, c) = live.swap_remove((next() % live.len() as u64) as usize);
                        cache_spend(&mut cache, k, crate::index::akey(&c.script));
                        if c.height != h {
                            undo.push((k, c));
                        }
                    }
                    for _ in 0..1 + next() % 3 {
                        fresh_key += 1;
                        let c = coin(next() % 1000, h);
                        cache_create(&mut cache, key(fresh_key), c.clone());
                        created.push((key(fresh_key), crate::index::akey(&c.script)));
                        live.push((key(fresh_key), c));
                    }
                }
                blocks_data.push((created, undo));
                states.push(written(&db, &cache));
                if h == write_at {
                    da = addr_written(&da, &cache);
                    db = written(&db, &cache);
                    assert_eq!(da, addr_of(&db), "round {round}: address index after the write at {h}");
                    cache.clear();
                    blocks_data.clear();
                }
            }
            // take back to every height above the write, one block at a time
            let first = blocks - blocks_data.len() as u32; // the blocks in the cache are first+1..=blocks
            let mut h = blocks;
            while let Some((created, undo)) = blocks_data.pop() {
                take_back(&mut cache, &created, undo);
                h -= 1;
                let want = if h == 0 { db.clone() } else { states[h as usize - 1].clone() };
                assert_eq!(written(&db, &cache), want, "round {round}: taken back to {h} (written at {first})");
                assert_eq!(addr_written(&da, &cache), addr_of(&want), "round {round}: address index taken back to {h}");
            }
        }
    }
}
