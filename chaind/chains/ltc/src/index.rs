//! The Litecoin module's index run: the UTXO set, grouped by address, and the full rules from stage Live on.
//!
//! One RocksDB database per chain (`<chain dir>/index.rocks`), its own, written only by this module:
//!
//!   out   outpoint (36)  -> owner (33) | value u64 BE | height u32 BE | flags (1: coinbase, 2: MWEB peg-out)
//!                           [| script: ONLY for an owner of kind OTHER, whose script cannot be told from the owner]
//!   addr  owner (33) | outpoint (36) | value u64 BE | height u32 BE -> nothing  (an owner's UTXOs together)      (DUP_SORT: an owner ONCE, its UTXOs
//!                           together under it; a standard script is never stored, it is made again from the owner)
//!   ids   height u32 BE  -> block id (32)      the last UNDO_KEEP blocks: tells a reorg
//!   undo  height u32 BE  -> what the block spent and made, to take it back (the last UNDO_KEEP blocks)
//!   meta  "indexed"      -> the highest block the index holds; "utxos" -> how many coins `out` holds (u64 BE);
//!         "addr_later"   -> while set, `addr` is incomplete: a rebuild from block 0 leaves it out and makes it from
//!                           `out` in one pass once it is through (as Core keeps no address index at all)
//!
//! `out` stays because an input names only an outpoint: it points at the owner, small; the owner's UTXOs are in `addr`.
//! The index run reads the raw blocks the core has put on disk and never touches the network. Every block is checked
//! against the coin and block rules (amounts, maturity, lock times, sizes: `chaind_core::consensus`); the scripts are
//! run for the blocks above the height at which the chain went Live. The history under it is not run (its proof of
//! work is trusted, as with assume-valid; chaind 0.1's staged index did the same).

use crate::owner::{owner_of, script_of_owner, Owner, OTHER, OWNER_LEN};
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::consensus::{self, Spent};
use chaind_core::mempool::{Coin, CoinSource};
use chaind_core::sink::BlockSource;
use chaind_core::ChainView;
use chaind_core::cache::{Cache, Found};
use chaind_core::kv::{self, Env, RoTxn, RwTxn, Table};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const UNDO_KEEP: u32 = 300;
/// Blocks in one write transaction, and the longest one runs.
const BATCH_BLOCKS: u32 = 2000;
const BATCH_TIME: Duration = Duration::from_secs(5);
/// Far below the settled height (catching up, a rebuild) the index writes as Core does: when its buffer is full, or after
/// this time. A crash loses at most one such batch.
const BULK_TIME: Duration = Duration::from_secs(1800);
/// Blocks read ahead hold at most about this much.
const AHEAD_BYTES: usize = 64 << 20;
/// coins per commit when the address list is made at the end of a rebuild
const ADDR_PIECE: usize = 2_000_000;
/// a table up to this size is held whole in memory by a bulk batch
const HOLD_MAX: u64 = 32 << 20;
/// The most the buffer of a bulk batch takes from the pool; it is written earlier if the pool has no more.
/// One commit is one batch, and a batch must stay below 4 GB.
pub const BUFFER_MAX: u64 = 3 << 30;
/// What a batch holds from the pool while it works, and the steps a buffer grows in.
const LEASE: u64 = 32 << 20;
/// Undo records a bulk batch leaves on disk: no reorg comes there, but a sink with a lag reads them (at least its lag)
const SETTLED_KEEP: u32 = 20;

/// the fixed part of an `out` record
const OUT_LEN: usize = OWNER_LEN + 8 + 4 + 1;
const ADDR_LEN: usize = 36 + 8 + 4;
const COINBASE: u8 = 1;
const PEGOUT: u8 = 2;

pub type OutPoint = [u8; 36];

pub struct Index {
    pub env: Env,
    meta: Table,
    out: Table,
    addr: Table,
    ids: Table,
    undo: Table,
    /// while a bulk batch runs: its changes in memory, written before its commit
    buffer: Mutex<Option<Buffer>>,
    /// `addr` is made at the end of a rebuild (meta "addr_later"); until then queries by address are not answered
    addr_later: std::sync::atomic::AtomicBool,
    /// Zusatz-Indizes im selben Durchlauf und derselben Transaktion (chaind_core::sink), z.B. Omni
    sinks: Vec<std::sync::Arc<dyn chaind_core::sink::BlockSink>>,
}

/// What a bulk batch changed in `out`, `addr`, `ids` and `undo` and has not written yet. Queries never see it: they read
/// what is committed, as `indexed` says.
#[derive(Default)]
struct Buffer {
    out: Cache<OutPoint>,
    /// owner + `addr_val`; an entry has no value. Its height and outpoint make it new each time.
    addr: Cache<[u8; OWNER_LEN + ADDR_LEN]>,
    /// the last blocks only: id and undo record
    undo: BTreeMap<u32, ([u8; 32], Vec<u8>)>,
}

impl Buffer {
    fn bytes(&self) -> u64 {
        self.out.bytes() + self.addr.bytes() + self.undo.values().map(|u| u.1.len() as u64).sum::<u64>()
    }
}

fn addr_key(owner: &Owner, val: &[u8; ADDR_LEN]) -> [u8; OWNER_LEN + ADDR_LEN] {
    let mut k = [0u8; OWNER_LEN + ADDR_LEN];
    k[..OWNER_LEN].copy_from_slice(owner);
    k[OWNER_LEN..].copy_from_slice(val);
    k
}

fn outpoint(txid: &[u8; 32], vout: u32) -> OutPoint {
    let mut k = [0u8; 36];
    k[..32].copy_from_slice(txid);
    k[32..].copy_from_slice(&vout.to_be_bytes());
    k
}

/// An `out` record, read.
struct Rec {
    owner: Owner,
    value: u64,
    height: u32,
    flags: u8,
    /// only for an owner of kind OTHER
    script: Vec<u8>,
}

impl Rec {
    fn encode(&self) -> Vec<u8> {
        let mut r = Vec::with_capacity(OUT_LEN + self.script.len());
        r.extend_from_slice(&self.owner);
        r.extend(self.value.to_be_bytes());
        r.extend(self.height.to_be_bytes());
        r.push(self.flags);
        if self.owner[0] == OTHER {
            r.extend_from_slice(&self.script);
        }
        r
    }

    fn decode(b: &[u8]) -> Option<Rec> {
        if b.len() < OUT_LEN {
            return None;
        }
        let owner: Owner = b[..OWNER_LEN].try_into().ok()?;
        Some(Rec {
            owner,
            value: u64::from_be_bytes(b[OWNER_LEN..OWNER_LEN + 8].try_into().ok()?),
            height: u32::from_be_bytes(b[OWNER_LEN + 8..OWNER_LEN + 12].try_into().ok()?),
            flags: b[OUT_LEN - 1],
            script: b[OUT_LEN..].to_vec(),
        })
    }

    /// The coin it stands for, with its script (made again from the owner, or the one stored for OTHER).
    fn coin(&self) -> Option<Coin> {
        let script = if self.owner[0] == OTHER { self.script.clone() } else { script_of_owner(&self.owner)? };
        Some(Coin { value: self.value, height: self.height, coinbase: self.flags & COINBASE != 0, pegout: self.flags & PEGOUT != 0, script })
    }
}

fn addr_val(op: &OutPoint, value: u64, height: u32) -> [u8; ADDR_LEN] {
    let mut v = [0u8; ADDR_LEN];
    v[..36].copy_from_slice(op);
    v[36..44].copy_from_slice(&value.to_be_bytes());
    v[44..].copy_from_slice(&height.to_be_bytes());
    v
}

/// What a block changed, to take it back.
#[derive(Default)]
pub struct Undo {
    /// outpoint, out record (as stored): spent by the block
    spent: Vec<(OutPoint, Vec<u8>)>,
    /// outpoint, owner, value: made by the block
    made: Vec<(OutPoint, Owner, u64)>,
}

impl Undo {
    fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + self.spent.len() * (38 + OUT_LEN) + self.made.len() * (36 + OWNER_LEN + 8));
        v.extend((self.spent.len() as u32).to_be_bytes());
        v.extend((self.made.len() as u32).to_be_bytes());
        for (op, r) in &self.spent {
            v.extend(op);
            v.extend((r.len() as u32).to_be_bytes());
            v.extend(r);
        }
        for (op, o, val) in &self.made {
            v.extend(op);
            v.extend(o);
            v.extend(val.to_be_bytes());
        }
        v
    }

    fn decode(b: &[u8]) -> Option<Undo> {
        let ns = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
        let nm = u32::from_be_bytes(b.get(4..8)?.try_into().ok()?) as usize;
        let mut p = 8;
        let mut u = Undo::default();
        for _ in 0..ns {
            let op: OutPoint = b.get(p..p + 36)?.try_into().ok()?;
            let n = u32::from_be_bytes(b.get(p + 36..p + 40)?.try_into().ok()?) as usize;
            u.spent.push((op, b.get(p + 40..p + 40 + n)?.to_vec()));
            p += 40 + n;
        }
        for _ in 0..nm {
            let op: OutPoint = b.get(p..p + 36)?.try_into().ok()?;
            let o: Owner = b.get(p + 36..p + 36 + OWNER_LEN)?.try_into().ok()?;
            let val = u64::from_be_bytes(b.get(p + 36 + OWNER_LEN..p + 36 + OWNER_LEN + 8)?.try_into().ok()?);
            u.made.push((op, o, val));
            p += 36 + OWNER_LEN + 8;
        }
        Some(u)
    }
}

impl Index {
    pub fn open(dir: &Path) -> Result<Index, String> {
        Index::open_with(dir, Vec::new())
    }

    /// Mit Zusatz-Indizes (die ihre Tabellen in derselben Umgebung anlegen)
    pub fn open_with(dir: &Path, sinks: Vec<std::sync::Arc<dyn chaind_core::sink::BlockSink>>) -> Result<Index, String> {
        let path = dir.join("index.rocks");
        std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let env = Env::open(&path).map_err(|e| e.to_string())?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        let e = |x: kv::Error| x.to_string();
        let meta = env.create_table(&mut w, "meta").map_err(e)?;
        let out = env.create_table(&mut w, "out").map_err(e)?;
        let addr = env.create_table(&mut w, "addr").map_err(e)?;
        let ids = env.create_table(&mut w, "ids").map_err(e)?;
        let undo = env.create_table(&mut w, "undo").map_err(e)?;
        // A sink reads every block from its start on (Ord from genesis, Omni from its start). An index that already
        // holds blocks without a sink's table would let it begin at the tip and give wrong answers: refuse, it needs a
        // rebuild (the index directory moved aside). The table carries the sink's name ("ord", "omni").
        let indexed = meta.get(&w, &b"indexed"[..]).map_err(e)?.and_then(|v| <[u8; 4]>::try_from(v).ok()).map(u32::from_be_bytes).unwrap_or(0);
        for s in &sinks {
            if indexed > 0 && !s.catches_up() && env.open_table(s.name()).is_none() {
                return Err(format!(
                    "{}: the index already holds blocks up to {indexed} without this table; it needs a rebuild (move {} aside)",
                    s.name(),
                    path.display()
                ));
            }
        }
        for s in &sinks {
            s.open(&env, &mut w).map_err(|x| format!("{}: {x}", s.name()))?;
        }
        let later = meta.get(&w, &b"addr_later"[..]).map_err(e)?.is_some();
        w.commit().map_err(|x| x.to_string())?;
        Ok(Index { env, meta, out, addr, ids, undo, buffer: Mutex::new(None), addr_later: later.into(), sinks })
    }

    pub fn indexed(&self) -> u32 {
        let Ok(r) = self.env.read_txn() else { return 0 };
        self.meta.get(&r, b"indexed").ok().flatten().and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0)
    }

    /// Whether `addr` is complete (false while a rebuild leaves it for the end)
    pub fn addr_ready(&self) -> bool {
        !self.addr_later.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A rebuild from block 0 leaves `addr` for the end (same transaction as its first batch)
    fn addr_for_later(&self, w: &mut RwTxn) -> Result<(), String> {
        self.meta.put(w, b"addr_later", &[1]).map_err(|e| e.to_string())?;
        self.addr_later.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// `addr` made from `out` in one pass, in pieces of `piece` entries (each its own commit). Stopped half way it starts
    /// again from the beginning: the table is cleared first, and the mark goes with the last piece.
    pub fn make_addr(&self, piece: usize, say: &dyn Fn(&str)) -> Result<(), String> {
        let e = |x: kv::Error| x.to_string();
        let t0 = Instant::now();
        let mut w = self.env.write_txn().map_err(e)?;
        self.addr.clear(&mut w).map_err(e)?;
        w.commit().map_err(e)?;
        // the coins as the commit left them; nothing else writes `out` while this runs (the index thread does it)
        let r = self.env.read_txn().map_err(e)?;
        let mut it = self.out.iter(&r).map_err(e)?.peekable();
        let mut n = 0u64;
        loop {
            let mut part = Vec::with_capacity(piece);
            while part.len() < piece {
                let Some(x) = it.next() else { break };
                let (op, raw) = x.map_err(e)?;
                let op: OutPoint = op.as_slice().try_into().map_err(|_| "an out key of the wrong length".to_string())?;
                let rec = Rec::decode(&raw).ok_or("out record unreadable")?;
                part.push((addr_key(&rec.owner, &addr_val(&op, rec.value, rec.height)), Some(Box::<[u8]>::from(&[][..]))));
            }
            n += part.len() as u64;
            part.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let last = it.peek().is_none();
            let mut w = self.env.write_txn().map_err(e)?;
            w.append(self.addr, part.into_iter()).map_err(e)?;
            if last {
                self.meta.delete(&mut w, b"addr_later").map_err(e)?;
            }
            w.commit().map_err(e)?;
            if last {
                break;
            }
            say(&format!("address list: {n} coins in {:.0} s", t0.elapsed().as_secs_f32()));
        }
        self.addr_later.store(false, std::sync::atomic::Ordering::SeqCst);
        say(&format!("address list made: {n} coins in {:.0} s", t0.elapsed().as_secs_f32()));
        Ok(())
    }

    /// How many UTXOs the index holds (kept as a number: no scan).
    pub fn utxo_count(&self) -> u64 {
        let Ok(r) = self.env.read_txn() else { return 0 };
        self.utxos(&r)
    }

    fn utxos(&self, r: &RoTxn) -> u64 {
        self.meta.get(r, b"utxos").ok().flatten().and_then(|v| v.try_into().ok()).map(u64::from_be_bytes).unwrap_or(0)
    }

    /// The count of UTXOs moves with the coins, in the same transaction
    fn count_utxos(&self, w: &mut RwTxn, made: usize, spent: usize) -> Result<(), String> {
        let n = (self.utxos(w) + made as u64).checked_sub(spent as u64).ok_or("the count of UTXOs went below zero")?;
        self.meta.put(w, b"utxos", &n.to_be_bytes()).map_err(|e| e.to_string())
    }

    /// How many UTXOs and owners the index holds. Scans the whole `addr` table: for tests, not for a running node.
    #[cfg(test)]
    pub fn counts(&self) -> (u64, u64) {
        let Ok(r) = self.env.read_txn() else { return (0, 0) };
        let utxos = self.out.len(&r).unwrap_or(0);
        let mut owners = 0;
        if let Ok(it) = self.addr.iter(&r) {
            let mut last: Option<Vec<u8>> = None;
            for kv in it.flatten() {
                let owner = kv.0[..OWNER_LEN].to_vec();
                if last.as_ref() != Some(&owner) {
                    owners += 1;
                    last = Some(owner);
                }
            }
        }
        (utxos, owners)
    }

    /// The UTXOs of an owner: (outpoint, value, height, coinbase), read in one transaction (a consistent picture).
    pub fn utxos_of(&self, owner: &Owner) -> Vec<(OutPoint, u64, u32, bool)> {
        let Ok(r) = self.env.read_txn() else { return vec![] };
        let Ok(it) = self.addr.prefix_iter(&r, &owner[..]) else { return vec![] };
        it.flatten()
            .filter_map(|(k, _)| {
                let v = k.get(OWNER_LEN..)?;
                let op: OutPoint = v.get(..36)?.try_into().ok()?;
                let value = u64::from_be_bytes(v.get(36..44)?.try_into().ok()?);
                let height = u32::from_be_bytes(v.get(44..48)?.try_into().ok()?);
                let coinbase = self.out.get(&r, &op[..]).ok().flatten().and_then(|rec| rec.get(OUT_LEN - 1).copied()).is_some_and(|f| f & COINBASE != 0);
                Some((op, value, height, coinbase))
            })
            .collect()
    }

    /// The UTXOs paying to an output script (its owner), as `utxos_of`; none for a script nobody can spend.
    pub fn utxos_of_script(&self, script: &[u8]) -> Vec<(OutPoint, u64, u32, bool)> {
        match crate::owner::owner_of(script) {
            Some(owner) => self.utxos_of(&owner),
            None => Vec::new(),
        }
    }

    /// A confirmed coin, with its script.
    pub fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin> {
        let r = self.env.read_txn().ok()?;
        Rec::decode(&self.out.get(&r, &outpoint(&txid.0, vout)[..]).ok()??)?.coin()
    }

    /// From here to `buffer_flush` (or `buffer_drop`) the changes of blocks no reorg reaches stay in memory. One write
    /// transaction: begin, the blocks, flush, commit.
    pub fn buffer_begin(&self) {
        *self.buffer.lock().unwrap() = Some(Buffer::default());
        for s in &self.sinks {
            s.buffer_begin();
        }
    }

    /// What the buffers hold in memory now.
    pub fn buffered(&self) -> u64 {
        self.buffer.lock().unwrap().as_ref().map_or(0, Buffer::bytes) + self.sinks.iter().map(|s| s.buffered()).sum::<u64>()
    }

    /// The transaction they belong to failed: forget the changes with it.
    pub fn buffer_drop(&self) {
        *self.buffer.lock().unwrap() = None;
        for s in &self.sinks {
            s.buffer_drop();
        }
    }

    /// Write the buffers into the transaction, in key order.
    pub fn buffer_flush(&self, w: &mut RwTxn) -> Result<(), String> {
        let Some(mut b) = self.buffer.lock().unwrap().take() else { return Ok(()) };
        let e = |x: kv::Error| x.to_string();
        w.append(self.out, b.out.drain_sorted()).map_err(e)?;
        w.append(self.addr, b.addr.drain_sorted()).map_err(e)?;
        // the records of earlier batches, below the ones kept
        if let Some(last) = b.undo.keys().next_back() {
            let below = last.saturating_sub(self.settled_keep()).to_be_bytes();
            let old = (Bound::Unbounded, Bound::Included(&below[..]));
            self.ids.delete_range(w, old).map_err(e)?;
            self.undo.delete_range(w, old).map_err(e)?;
        }
        for (h, (id, undo)) in &b.undo {
            self.ids.put(w, &h.to_be_bytes(), id).map_err(e)?;
            self.undo.put(w, &h.to_be_bytes(), undo).map_err(e)?;
        }
        for s in &self.sinks {
            s.buffer_flush(w).map_err(|x| format!("{}: {x}", s.name()))?;
        }
        Ok(())
    }

    fn settled_keep(&self) -> u32 {
        self.sinks.iter().map(|s| s.lag() + 1).max().unwrap_or(0).max(SETTLED_KEEP)
    }

    /// One transaction: its inputs leave the set, its outputs enter it. Returns the coins it spent, in input order
    /// (empty for a coinbase), for the rules.
    pub fn apply_tx(&self, w: &mut RwTxn, tx: &Tx, height: u32, undo: &mut Undo) -> Result<Vec<Coin>, String> {
        self.apply_tx_with(w, tx, height, undo, &mut None)
    }

    /// `looked_up`: what the database holds for each input from here on, asked ahead (only with a buffer: the database
    /// does not change until the batch is committed, and what the batch changed is in the buffer)
    fn apply_tx_with(&self, w: &mut RwTxn, tx: &Tx, height: u32, undo: &mut Undo, looked_up: &mut Option<std::vec::IntoIter<Option<Vec<u8>>>>) -> Result<Vec<Coin>, String> {
        let coinbase = tx.is_coinbase();
        let mut spent = Vec::new();
        let (made_before, mut replaced) = (undo.made.len(), 0);
        let mut buffer = self.buffer.lock().unwrap();
        if !coinbase {
            for i in &tx.inputs {
                let op = outpoint(&i.prevout.txid.0, i.prevout.vout);
                let ahead = looked_up.as_mut().map(|l| l.next().ok_or("too few coins looked up")).transpose()?;
                let raw = match buffer.as_mut().map(|b| b.out.take(op)) {
                    Some(Found::Value(r)) => Some(r.into_vec()),
                    Some(Found::Gone) => None,
                    Some(Found::Unknown) if ahead.is_some() => ahead.flatten(),
                    Some(Found::Unknown) | None => self.out.get(w, &op[..]).map_err(|e| e.to_string())?,
                };
                let raw = match raw {
                    Some(r) => r,
                    None => return Err(format!("tx {}: input {}:{} is not in the set (bad-txns-inputs-missingorspent)", tx.txid.to_hex(), i.prevout.txid.to_hex(), i.prevout.vout)),
                };
                let rec = Rec::decode(&raw).ok_or("out record unreadable")?;
                spent.push(rec.coin().ok_or("out record: no script for its owner")?);
                let val = addr_val(&op, rec.value, rec.height);
                match buffer.as_mut() {
                    Some(_) if !self.addr_ready() => {}
                    Some(b) => {
                        b.addr.take(addr_key(&rec.owner, &val));
                    }
                    None => {
                        self.out.delete(w, &op[..]).map_err(|e| e.to_string())?;
                        self.addr.delete(w, &addr_key(&rec.owner, &val)).map_err(|e| e.to_string())?;
                    }
                }
                undo.spent.push((op, raw));
            }
        }
        for (n, o) in tx.outputs.iter().enumerate() {
            if let Some(owner) = owner_of(&o.script_pubkey) {
                let op = outpoint(&tx.txid.0, n as u32);
                // a HogEx output after the first is an MWEB peg-out: it matures, like a coinbase's, sooner
                let flags = if coinbase { COINBASE } else { 0 } | if tx.hogex && n > 0 { PEGOUT } else { 0 };
                let rec = Rec { owner, value: o.value, height, flags, script: o.script_pubkey.clone() };
                let val = addr_val(&op, o.value, height);
                // before BIP34 a coinbase could repeat an older one's id: it replaces that coin
                if coinbase {
                    let there = match buffer.as_ref().map(|b| b.out.get(&op)) {
                        Some(Found::Value(_)) => true,
                        Some(Found::Gone) => false,
                        Some(Found::Unknown) | None => self.out.get(w, &op[..]).map_err(|e| e.to_string())?.is_some(),
                    };
                    replaced += there as usize;
                }
                match buffer.as_mut() {
                    Some(b) => {
                        if coinbase {
                            b.out.put(op, &rec.encode());
                        } else {
                            b.out.put_new(op, &rec.encode());
                        }
                        if self.addr_ready() {
                            b.addr.put_new(addr_key(&owner, &val), &[]);
                        }
                    }
                    None => {
                        self.out.put(w, &op[..], &rec.encode()).map_err(|e| e.to_string())?;
                        self.addr.put(w, &addr_key(&owner, &val), &[]).map_err(|e| e.to_string())?;
                    }
                }
                undo.made.push((op, owner, o.value));
            }
        }
        drop(buffer);
        self.count_utxos(w, undo.made.len() - made_before, spent.len() + replaced)?;
        Ok(spent)
    }

    /// One block: its transactions in order (an output may be spent later in the same block). Returns the coins each
    /// transaction spent, for the rules.
    pub fn apply_block(&self, w: &mut RwTxn, b: &Block, height: u32) -> Result<Vec<Vec<Coin>>, String> {
        self.apply_block_from(w, b, height, &NoBlocks)
    }

    /// Wie `apply_block`; ein Sink mit Abstand (`BlockSink::lag`) bekommt dabei die Bloecke bis `height - lag`,
    /// gelesen aus `blocks`
    pub fn apply_block_from(&self, w: &mut RwTxn, b: &Block, height: u32, blocks: &dyn BlockSource) -> Result<Vec<Vec<Coin>>, String> {
        self.apply_block_with(w, b, height, blocks, None)
    }

    /// What the database holds now for every input of a block, in order (`apply_block_with`). An input that spends an
    /// output of the same block is not asked: the buffer has it.
    pub fn look_up(&self, b: &Block) -> Result<Vec<Option<Vec<u8>>>, String> {
        let own: std::collections::HashSet<&[u8; 32]> = b.txs.iter().map(|t| &t.txid.0).collect();
        let (mut at, mut keys, mut n) = (Vec::new(), Vec::new(), 0);
        for i in b.txs.iter().filter(|t| !t.is_coinbase()).flat_map(|t| &t.inputs) {
            if !own.contains(&i.prevout.txid.0) {
                at.push(n);
                keys.push(outpoint(&i.prevout.txid.0, i.prevout.vout));
            }
            n += 1;
        }
        let mut out = vec![None; n];
        if !keys.is_empty() {
            let r = self.env.read_txn().map_err(|e| e.to_string())?;
            for (i, v) in at.into_iter().zip(self.out.get_many(&r, &keys).map_err(|e| e.to_string())?) {
                out[i] = v;
            }
        }
        Ok(out)
    }

    /// As `apply_block_from`, with the coins looked up ahead (`look_up`, made after the last commit)
    pub fn apply_block_with(&self, w: &mut RwTxn, b: &Block, height: u32, blocks: &dyn BlockSource, looked_up: Option<Vec<Option<Vec<u8>>>>) -> Result<Vec<Vec<Coin>>, String> {
        let mut looked_up = looked_up.map(Vec::into_iter);
        let mut undo = Undo::default();
        let mut spent = Vec::with_capacity(b.txs.len());
        for tx in &b.txs {
            spent.push(self.apply_tx_with(w, tx, height, &mut undo, &mut looked_up)?);
        }
        let buffered = match self.buffer.lock().unwrap().as_mut() {
            Some(buf) => {
                buf.undo.insert(height, (b.id.0, undo.encode()));
                while buf.undo.len() > self.settled_keep() as usize {
                    buf.undo.pop_first();
                }
                true
            }
            None => false,
        };
        if !buffered {
            self.ids.put(w, &height.to_be_bytes(), &b.id.0).map_err(|e| e.to_string())?;
            self.undo.put(w, &height.to_be_bytes(), &undo.encode()).map_err(|e| e.to_string())?;
            if height > UNDO_KEEP {
                let old = (height - UNDO_KEEP).to_be_bytes();
                let _ = self.ids.delete(w, &old);
                let _ = self.undo.delete(w, &old);
            }
        }
        for s in self.sinks.iter().filter(|s| s.lag() == 0) {
            s.connect(w, b, height, &spent).map_err(|x| format!("{}: {x}", s.name()))?;
        }
        for s in self.sinks.iter().filter(|s| s.lag() > 0) {
            let target = height.saturating_sub(s.lag());
            let mut done = s.done(w).map_err(|x| format!("{}: {x}", s.name()))?;
            while done < target {
                let t = done + 1;
                let blk = blocks.block(t).ok_or_else(|| format!("{}: Block {t} nicht lesbar", s.name()))?;
                let coins = self.spent_of(w, &blk, t)?;
                s.connect(w, &blk, t, &coins).map_err(|x| format!("{}: {x}", s.name()))?;
                done = t;
            }
        }
        Ok(spent)
    }

    /// Die Muenzen, die der eingetragene Block `height` ausgab, je Transaktion in der Reihenfolge der Eingaenge (aus
    /// seinem Rueckweg, der die letzten UNDO_KEEP Bloecke haelt)
    fn spent_of(&self, w: &RwTxn, b: &Block, height: u32) -> Result<Vec<Vec<Coin>>, String> {
        let held = self.buffer.lock().unwrap().as_ref().and_then(|b| b.undo.get(&height).map(|u| Undo::decode(&u.1)));
        let u = match held {
            Some(u) => u,
            None => Undo::decode(&self.undo.get(w, &height.to_be_bytes()[..]).map_err(|e| e.to_string())?.ok_or_else(|| format!("no undo record for block {height}"))?),
        }
        .ok_or("undo record unreadable")?;
        let mut recs = u.spent.iter();
        let mut out = Vec::with_capacity(b.txs.len());
        for tx in &b.txs {
            let mut coins = Vec::new();
            if !tx.is_coinbase() {
                for _ in &tx.inputs {
                    let (_, raw) = recs.next().ok_or_else(|| format!("undo record of block {height}: too few coins"))?;
                    coins.push(Rec::decode(raw).and_then(|r| r.coin()).ok_or("undo: out record unreadable")?);
                }
            }
            out.push(coins);
        }
        if recs.next().is_some() {
            return Err(format!("undo record of block {height}: too many coins"));
        }
        Ok(out)
    }

    /// Take the block at `height` back (a reorg).
    pub fn unapply_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let key = height.to_be_bytes();
        let rec = self.undo.get(w, &key[..]).map_err(|e| e.to_string())?.ok_or_else(|| format!("no undo record for block {height} (a reorg deeper than {UNDO_KEEP}: index again)"))?;
        let u = Undo::decode(&rec).ok_or("undo record unreadable")?;
        for s in self.sinks.iter().rev() {
            if s.lag() == 0 {
                s.disconnect(w, height).map_err(|x| format!("{}: {x}", s.name()))?;
            } else if s.done(w).map_err(|x| format!("{}: {x}", s.name()))? >= height {
                return Err(format!(
                    "{}: a reorg takes back block {height}, which this index (no undo, {} blocks behind) already holds; it needs a rebuild",
                    s.name(),
                    s.lag()
                ));
            }
        }
        self.count_utxos(w, u.spent.len(), u.made.len())?;
        for (op, owner, value) in u.made.iter().rev() {
            self.out.delete(w, &op[..]).map_err(|e| e.to_string())?;
            self.addr.delete(w, &addr_key(&owner, &addr_val(op, *value, height))).map_err(|e| e.to_string())?;
        }
        for (op, raw) in u.spent.iter().rev() {
            let r = Rec::decode(raw).ok_or("undo: out record unreadable")?;
            self.out.put(w, &op[..], &raw[..]).map_err(|e| e.to_string())?;
            self.addr.put(w, &addr_key(&r.owner, &addr_val(op, r.value, r.height)), &[]).map_err(|e| e.to_string())?;
        }
        self.ids.delete(w, &key[..]).map_err(|e| e.to_string())?;
        self.undo.delete(w, &key[..]).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Ein Stueck eigener Arbeit der Zusatz-Indizes (eine Schreib-Transaktion): true = es bleibt Arbeit
    pub fn sink_work(&self, blocks: &dyn BlockSource, indexed: u32) -> Result<bool, String> {
        if self.sinks.is_empty() {
            return Ok(false);
        }
        let mut w = self.env.write_txn().map_err(|e| e.to_string())?;
        let mut more = false;
        for s in &self.sinks {
            more |= s.pending_work(&mut w, blocks, indexed).map_err(|x| format!("{}: {x}", s.name()))?;
        }
        w.commit().map_err(|e| e.to_string())?;
        Ok(more)
    }

    pub(crate) fn set_indexed(&self, w: &mut RwTxn, h: u32) -> Result<(), String> {
        self.meta.put(w, b"indexed", &h.to_be_bytes()).map_err(|e| e.to_string())
    }

    /// The id of the block at `h` as this index keeps it (the last UNDO_KEEP blocks), in a reader's transaction
    pub fn id_in(&self, r: &RoTxn, h: u32) -> Option<[u8; 32]> {
        self.ids.get(r, &h.to_be_bytes()[..]).ok().flatten().and_then(|v| v.try_into().ok())
    }

    fn id_at(&self, h: u32) -> Option<[u8; 32]> {
        let r = self.env.read_txn().ok()?;
        self.ids.get(&r, &h.to_be_bytes()[..]).ok().flatten().and_then(|v| v.try_into().ok())
    }
}

/// What Omni's own index (chaind_omni::run) reads from the coin index
impl chaind_core::sink::IndexReader for Index {
    fn env(&self) -> &Env {
        &self.env
    }
    fn indexed(&self) -> u32 {
        Index::indexed(self)
    }
    fn id_in(&self, r: &RoTxn, h: u32) -> Option<[u8; 32]> {
        Index::id_in(self, r, h)
    }
}

/// The index as the core's mempool asks it: the confirmed coins and the height they are at.
pub struct Coins(pub std::sync::Arc<Index>);

impl CoinSource for Coins {
    fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin> {
        self.0.coin(txid, vout)
    }
    fn height(&self) -> u32 {
        self.0.indexed()
    }
}

/// The median time past at a height (its time and the 10 before it), from the headers.
fn mtp(view: &ChainView, h: u32) -> Option<u32> {
    let mut t: Vec<u32> = (0..11u32).take_while(|i| *i <= h).map(|i| view.header(h - i).map(|x| x.time)).collect::<Option<_>>()?;
    t.sort_unstable();
    t.get(t.len() / 2).copied()
}

/// The blocks of the active chain as the core stored them, for a sink that reads blocks itself
struct ViewBlocks<'a>(&'a ChainView);

/// Keine Bloecke (fuer Aufrufer ohne Sink mit Abstand)
struct NoBlocks;

impl BlockSource for NoBlocks {
    fn block(&self, _height: u32) -> Option<Block> {
        None
    }
}

impl BlockSource for ViewBlocks<'_> {
    fn block(&self, height: u32) -> Option<Block> {
        Block::parse_with(&self.0.block(height)?, &self.0.params.format).ok()
    }
}

/// The index thread: follows what the core has stored, from stage Live on. Ends when the chain stops.
pub fn run(view: ChainView, idx: std::sync::Arc<Index>) {
    let say = |s: &str| chaind_core::log::log(&view.chain, &format!("index: {s}"));
    // the rules a block is checked against when it is connected (a replay would check the others too)
    let rules = consensus::enforced_only(view.params);
    let mut last_say = Instant::now();
    say(&format!("starts at block {}", idx.indexed()));
    while !view.stopping() {
        // a reorg: the blocks we hold above the fork are of the old branch
        let mut indexed = idx.indexed();
        let mut fork = indexed;
        while fork > 0 && idx.id_at(fork).is_some_and(|id| view.id_at(fork).map(|x| x.0) != Some(id)) {
            fork -= 1;
        }
        if fork < indexed {
            say(&format!("reorg: taking back blocks {}..{indexed}", fork + 1));
            let r = (|| {
                let mut w = idx.env.write_txn().map_err(|e| e.to_string())?;
                for h in (fork + 1..=indexed).rev() {
                    idx.unapply_block(&mut w, h)?;
                }
                idx.set_indexed(&mut w, fork)?;
                w.commit().map_err(|e| e.to_string())
            })();
            if let Err(e) = r {
                say(&format!("cannot take the blocks back: {e}; waiting a minute"));
                view.wait_for_blocks(Duration::from_secs(60));
                continue;
            }
            indexed = fork;
            view.set_indexed(indexed);
            // what the mempool took was checked against the old branch
            view.mempool.lock().unwrap().clear();
        }
        // Init (headers, then blocks) comes first: the index waits for the flag Live
        if !view.is_live() {
            view.set_busy(false);
            view.wait_for_blocks(Duration::from_secs(5));
            continue;
        }
        // a sink's own work (e.g. reading the chain again in pieces): no new blocks until it is done
        match idx.sink_work(&ViewBlocks(&view), indexed) {
            Ok(false) => {}
            Ok(true) => {
                view.set_busy(true);
                if last_say.elapsed() > Duration::from_secs(30) {
                    say("a sink reads blocks again; new blocks wait");
                    last_say = Instant::now();
                }
                continue;
            }
            Err(e) => {
                say(&format!("a sink stopped at its own work: {e}; trying again in a minute"));
                view.wait_for_blocks(Duration::from_secs(60));
                continue;
            }
        }
        let stored = view.stored();
        if indexed >= stored {
            view.set_busy(false);
            view.set_indexed(indexed);
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        view.set_busy(true);
        // a working set from the process' pool: waits if other chains hold it
        if !view.mem.take(&view.chain, LEASE, Duration::from_secs(10)) {
            continue;
        }
        let live_at = view.live_at();
        let t0 = Instant::now();
        // Plan Schritt 10.2 (wie ord's Savepoints nur nahe der Spitze, arcade-v1's settled height): Bloecke bis
        // Kopf-Spitze − UNDO_KEEP erreicht kein Reorg mehr; die Sinks schreiben fuer sie keinen Rueckweg. Weit darunter
        // (Aufholen, Neuaufbau) wird wie bei Core erst geschrieben, wenn der Puffer voll ist.
        let settled = view.htip().saturating_sub(UNDO_KEEP);
        for s in &idx.sinks {
            s.set_settled(settled);
        }
        let bulk = indexed + BATCH_BLOCKS < settled;
        let (batch_blocks, batch_time) = if bulk { (u32::MAX, BULK_TIME) } else { (BATCH_BLOCKS, BATCH_TIME) };
        // a bulk batch buffers and leaves hardly any undo: it ends where a reorg could reach
        let end = if bulk { stored.min(settled) } else { stored };
        let mut held = LEASE;
        let mut confirmed: Vec<Block> = Vec::new();
        // a bulk batch: other threads read and parse the next blocks and ask the database for their coins
        let make = |h: u32| {
            let raw = view.block(h)?;
            let size = raw.len();
            let b = Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {h} on disk does not parse: {e}"));
            let made = b.and_then(|b| if bulk { idx.look_up(&b).map(|l| (b, Some(l))) } else { Ok((b, None)) });
            Some((made, size * 4))
        };
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).max(1);
        // the end of a rebuild: the address list from the coins, before the index goes on block by block
        if !bulk && !idx.addr_ready() {
            if let Err(e) = idx.make_addr(ADDR_PIECE, &say) {
                say(&format!("the address list stopped: {e}; trying again in a minute"));
                view.mem.give_back(&view.chain, LEASE);
                view.wait_for_blocks(Duration::from_secs(60));
                continue;
            }
        }
        let mut work = |take: &mut dyn FnMut(u32) -> Option<Result<(Block, Option<Vec<Option<Vec<u8>>>>), String>>| -> Result<u32, String> {
            let mut w = idx.env.write_txn().map_err(|e| e.to_string())?;
            if bulk {
                if indexed == 0 {
                    idx.addr_for_later(&mut w)?;
                }
                idx.buffer_begin();
                // the small tables (Omni above all, which asks its own for every block) whole in memory
                for n in idx.env.tables() {
                    if let Some(t) = idx.env.open_table(&n) {
                        t.hold(&mut w, HOLD_MAX).map_err(|e| e.to_string())?;
                    }
                }
            }
            let mut h = indexed;
            let mut n = 0;
            while h < end && n < batch_blocks && t0.elapsed() < batch_time && !view.stopping() {
                let next = h + 1;
                let Some(made) = take(next) else { break };
                let (b, looked_up) = made?;
                let coins = idx.apply_block_with(&mut w, &b, next, &ViewBlocks(&view), looked_up).map_err(|e| format!("block {next}: {e}"))?;
                // the rules: coin and block rules always; the scripts above the height at which the chain went Live
                let spent: Vec<Vec<Spent>> = coins
                    .iter()
                    .map(|v| v.iter().map(|c| Spent { value: c.value, script: &c.script, height: c.height, coinbase: c.coinbase, pegout: c.pegout }).collect())
                    .collect();
                let flags = if next > live_at { consensus::script_flags(&rules, next, true) } else { None };
                consensus::check(&rules, &b, next, &spent, flags, &|x| mtp(&view, x))
                    .map_err(|e| format!("block {next} breaks the rules: tx {}: {}", e.tx.to_hex(), e.why))?;
                if next > live_at {
                    confirmed.push(b);
                }
                h = next;
                n += 1;
                if bulk {
                    let bytes = idx.buffered() + w.bytes();
                    while held < bytes && held + LEASE <= BUFFER_MAX && view.mem.try_take(&view.chain, LEASE) {
                        held += LEASE;
                    }
                    if bytes > held {
                        break;
                    }
                    if last_say.elapsed() > Duration::from_secs(60) {
                        say(&format!("block {h} of {stored}: {} MB in memory, not written yet", bytes >> 20));
                        last_say = Instant::now();
                    }
                }
            }
            idx.buffer_flush(&mut w)?;
            idx.set_indexed(&mut w, h)?;
            let (t, bytes) = (Instant::now(), w.bytes());
            w.commit().map_err(|e| e.to_string())?;
            if bulk {
                say(&format!("wrote up to block {h}: {} MB in {:.1} s, after {} blocks in {:.0} s", bytes >> 20, t.elapsed().as_secs_f32(), h - indexed, t0.elapsed().as_secs_f32()));
            }
            Ok(h)
        };
        let result = if bulk {
            chaind_core::ahead::run(indexed + 1, end, workers, AHEAD_BYTES, make, |n| work(&mut |_| n.next()))
        } else {
            work(&mut |h| make(h).map(|m| m.0))
        };
        if result.is_err() {
            idx.buffer_drop();
        }
        view.mem.give_back(&view.chain, held);
        match result {
            Ok(h) => {
                view.set_indexed(h);
                // what the new blocks confirm leaves the mempool, and what spends the same coins
                if !confirmed.is_empty() {
                    let mut mp = view.mempool.lock().unwrap();
                    for b in &confirmed {
                        mp.block_connected(&b.txs);
                    }
                }
                if last_say.elapsed() > Duration::from_secs(30) {
                    let u = idx.utxo_count();
                    say(&format!("block {h} of {stored} on disk: {u} UTXOs"));
                    last_say = Instant::now();
                }
            }
            Err(e) => {
                say(&format!("stopped at block {}: {e}; trying again in a minute", indexed + 1));
                view.wait_for_blocks(Duration::from_secs(60));
            }
        }
    }
    say("stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p2pkh(b: u8) -> Vec<u8> {
        let mut s = vec![0x76, 0xa9, 20];
        s.extend([b; 20]);
        s.extend([0x88, 0xac]);
        s
    }

    /// A legacy transaction, serialized by hand and parsed back (so its txid is real).
    fn tx(inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)]) -> Tx {
        let mut v = 1i32.to_le_bytes().to_vec();
        v.push(inputs.len() as u8);
        for (t, n) in inputs {
            v.extend(t.0);
            v.extend(n.to_le_bytes());
            v.push(0);
            v.extend(0xffff_ffffu32.to_le_bytes());
        }
        v.push(outputs.len() as u8);
        for (val, s) in outputs {
            v.extend(val.to_le_bytes());
            v.push(s.len() as u8);
            v.extend(s);
        }
        v.extend(0u32.to_le_bytes());
        Tx::parse(&v).unwrap()
    }

    fn open_tmp(n: &str) -> (Index, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("chaind-ltc-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (Index::open(&d).unwrap(), d)
    }

    fn apply(i: &Index, t: &Tx, h: u32) -> Vec<Coin> {
        let mut u = Undo::default();
        let mut w = i.env.write_txn().unwrap();
        let s = i.apply_tx(&mut w, t, h, &mut u).unwrap();
        w.commit().unwrap();
        s
    }

    #[test]
    fn an_owner_is_kept_once_and_its_utxos_are_grouped() {
        let (i, d) = open_tmp("group");
        let a = owner_of(&p2pkh(1)).unwrap();
        let cb = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1)), (7, p2pkh(1))]);
        assert!(cb.is_coinbase());
        apply(&i, &cb, 1);
        let u = i.utxos_of(&a);
        assert_eq!(u.len(), 2);
        assert_eq!(i.counts(), (2, 1)); // two UTXOs, ONE owner
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A rebuild leaves `addr` for the end: the list made from the coins then is the one kept block by block
    #[test]
    fn the_address_list_made_at_the_end_is_the_one_kept_along() {
        let (along, d1) = open_tmp("addr-along");
        let (later, d2) = open_tmp("addr-later");
        let mut w = later.env.write_txn().unwrap();
        later.addr_for_later(&mut w).unwrap();
        w.commit().unwrap();
        assert!(!later.addr_ready());
        let mut coins = Vec::new();
        for h in 1..=40u32 {
            let mut txs = vec![tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50 + h as u64, p2pkh(h as u8 % 7)), (h as u64, p2pkh(9))])];
            // spend two older coins into new owners
            if coins.len() >= 2 {
                let (a, b): ((Hash256, u32), (Hash256, u32)) = (coins.remove(0), coins.remove(h as usize % coins.len()));
                txs.push(tx(&[a, b], &[(3, p2pkh(h as u8 % 5)), (4, p2pkh(1))]));
            }
            for t in &txs {
                coins.extend((0..t.outputs.len() as u32).map(|n| (t.txid, n)));
                apply(&along, t, h);
                let mut w = later.env.write_txn().unwrap();
                later.buffer_begin();
                later.apply_tx(&mut w, t, h, &mut Undo::default()).unwrap();
                later.buffer_flush(&mut w).unwrap();
                w.commit().unwrap();
            }
        }
        let rows = |i: &Index| all_rows(i, i.addr);
        assert!(rows(&later).is_empty(), "nothing in addr while it waits");
        assert_eq!(all_rows(&later, later.out), all_rows(&along, along.out));
        later.make_addr(7, &|_| {}).unwrap();
        assert!(later.addr_ready());
        assert!(!rows(&along).is_empty());
        assert_eq!(rows(&later), rows(&along));
        // the mark is gone on disk too
        drop(later);
        assert!(Index::open(&d2).unwrap().addr_ready());
        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }

    fn all_rows(i: &Index, t: Table) -> Vec<(Vec<u8>, Vec<u8>)> {
        let r = i.env.read_txn().unwrap();
        t.iter(&r).unwrap().map(|x| x.unwrap()).collect()
    }

    #[test]
    fn spending_moves_value_between_owners_and_returns_the_spent_coins() {
        let (i, d) = open_tmp("spend");
        let (a, b) = (owner_of(&p2pkh(1)).unwrap(), owner_of(&p2pkh(2)).unwrap());
        let cb = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1))]);
        assert!(apply(&i, &cb, 1).is_empty());
        let pay = tx(&[(cb.txid, 0)], &[(30, p2pkh(2)), (20, p2pkh(1))]);
        let spent = apply(&i, &pay, 2);
        // the spent coin as the rules need it: value, height, coinbase, and its script made again from the owner
        assert_eq!(spent, vec![Coin { value: 50, height: 1, coinbase: true, pegout: false, script: p2pkh(1) }]);
        assert_eq!(i.utxos_of(&b).iter().map(|x| x.1).collect::<Vec<_>>(), vec![30]);
        assert_eq!(i.utxos_of(&a).iter().map(|x| x.1).collect::<Vec<_>>(), vec![20]);
        assert_eq!(i.counts(), (2, 2));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_nonstandard_script_is_kept_whole_a_standard_one_is_not() {
        let (i, d) = open_tmp("script");
        // bare 1-of-1 multisig (as Omni's Class B): its owner is a hash, the script must be kept
        let mut bare = vec![0x51, 33, 2];
        bare.extend([7u8; 32]);
        bare.extend([0x51, 0xae]);
        let cb = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(5, bare.clone()), (6, p2pkh(1))]);
        apply(&i, &cb, 1);
        assert_eq!(i.coin(&cb.txid, 0).unwrap().script, bare);
        assert_eq!(i.coin(&cb.txid, 1).unwrap().script, p2pkh(1));
        // what is stored: the standard one has the fixed record only
        let r = i.env.read_txn().unwrap();
        assert_eq!(i.out.get(&r, &outpoint(&cb.txid.0, 1)[..]).unwrap().unwrap().len(), OUT_LEN);
        assert_eq!(i.out.get(&r, &outpoint(&cb.txid.0, 0)[..]).unwrap().unwrap().len(), OUT_LEN + bare.len());
        drop(r);
        // and spending it gives the rules the whole script
        let pay = tx(&[(cb.txid, 0)], &[(4, p2pkh(2))]);
        assert_eq!(apply(&i, &pay, 2)[0].script, bare);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_input_is_refused() {
        let (i, d) = open_tmp("missing");
        let t = tx(&[(Hash256([5; 32]), 0)], &[(1, p2pkh(1))]);
        let mut u = Undo::default();
        let mut w = i.env.write_txn().unwrap();
        assert!(i.apply_tx(&mut w, &t, 1, &mut u).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn undo_takes_a_block_back_exactly_also_a_nonstandard_coin() {
        let (i, d) = open_tmp("undo");
        let a = owner_of(&p2pkh(1)).unwrap();
        let mut bare = vec![0x51, 33, 3];
        bare.extend([9u8; 32]);
        bare.extend([0x51, 0xae]);
        let cb = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1)), (5, bare.clone())]);
        apply(&i, &cb, 1);
        let before = i.counts();
        // block 2: spends both coins, pays someone else
        let pay = tx(&[(cb.txid, 0), (cb.txid, 1)], &[(55, p2pkh(2))]);
        let mut u = Undo::default();
        let mut w = i.env.write_txn().unwrap();
        i.apply_tx(&mut w, &pay, 2, &mut u).unwrap();
        i.undo.put(&mut w, &2u32.to_be_bytes()[..], &u.encode()).unwrap();
        w.commit().unwrap();
        assert!(i.utxos_of(&a).is_empty());
        let mut w = i.env.write_txn().unwrap();
        i.unapply_block(&mut w, 2).unwrap();
        w.commit().unwrap();
        assert_eq!(i.counts(), before);
        assert_eq!(i.utxos_of(&a).len(), 1);
        assert_eq!(i.coin(&cb.txid, 1).unwrap().script, bare);
        assert!(i.utxos_of(&owner_of(&p2pkh(2)).unwrap()).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Ein Zusatz-Index, der mitschreibt, was er bekommt (in eigener Tabelle derselben Transaktion)
    struct Rec(std::sync::Mutex<Vec<(u32, Vec<usize>, Vec<u64>)>>, std::sync::Mutex<Vec<u32>>, std::sync::OnceLock<Table>);
    impl chaind_core::sink::BlockSink for Rec {
        fn name(&self) -> &'static str {
            "rec"
        }
        fn open(&self, env: &Env, w: &mut RwTxn) -> Result<(), String> {
            let db = env.create_table(w, "rec").map_err(|e| e.to_string())?;
            let _ = self.2.set(db);
            Ok(())
        }
        fn connect(&self, w: &mut RwTxn, b: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
            self.2.get().unwrap().put(w, &height.to_be_bytes(), &b.id.0).map_err(|e| e.to_string())?;
            let n = spent.iter().map(Vec::len).collect();
            let v = spent.iter().flatten().map(|c| c.value).collect();
            self.0.lock().unwrap().push((height, n, v));
            Ok(())
        }
        fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
            self.2.get().unwrap().delete(w, &height.to_be_bytes()).map_err(|e| e.to_string())?;
            self.1.lock().unwrap().push(height);
            Ok(())
        }
    }

    #[test]
    fn a_sink_sees_every_block_with_the_coins_it_spends_and_goes_back_with_it() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-sink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let rec = std::sync::Arc::new(Rec(Default::default(), Default::default(), Default::default()));
        let i = Index::open_with(&d, vec![rec.clone()]).unwrap();
        let block = |txs: Vec<Tx>, salt: u8| Block { id: Hash256([salt; 32]), header: arcade_chain::Header::parse(&[0u8; 80]), auxpow: None, txs, sig: None, extra: Vec::new() };
        let cb = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1)), (7, p2pkh(1))]);
        let cb2 = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(1, p2pkh(3))]);
        let pay = tx(&[(cb.txid, 1), (cb.txid, 0)], &[(57, p2pkh(2))]);
        let mut w = i.env.write_txn().unwrap();
        i.apply_block(&mut w, &block(vec![cb.clone()], 1), 1).unwrap();
        i.apply_block(&mut w, &block(vec![cb2, pay], 2), 2).unwrap();
        w.commit().unwrap();
        // block 2: the coinbase spends nothing, the payment the two coins of block 1, in input order
        assert_eq!(*rec.0.lock().unwrap(), vec![(1, vec![0], vec![]), (2, vec![0, 2], vec![7, 50])]);
        let r = i.env.read_txn().unwrap();
        assert!(rec.2.get().unwrap().get(&r, &2u32.to_be_bytes()).unwrap().is_some(), "same transaction, same environment");
        drop(r);
        let mut w = i.env.write_txn().unwrap();
        i.unapply_block(&mut w, 2).unwrap();
        w.commit().unwrap();
        assert_eq!(*rec.1.lock().unwrap(), vec![2]);
        let r = i.env.read_txn().unwrap();
        assert!(rec.2.get().unwrap().get(&r, &2u32.to_be_bytes()).unwrap().is_none());
        drop(r);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn op_return_is_not_a_coin() {
        let (i, d) = open_tmp("opret");
        let t = tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(0, vec![0x6a, 1, 2]), (5, p2pkh(1))]);
        apply(&i, &t, 1);
        assert_eq!(i.counts(), (1, 1));
        let _ = std::fs::remove_dir_all(&d);
    }
}
