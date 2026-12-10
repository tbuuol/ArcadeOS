//! The Kotia module's index run: the UTXO set grouped by address (as the Litecoin module's), the stake modifier of
//! every block, and Kotia's rules from stage Live on.
//!
//! One RocksDB database per chain (`<chain dir>/index.rocks`), its own, written only by this module:
//!
//!   out   outpoint (36)  -> owner (33) | value u64 BE | height u32 BE | tx time u32 BE | flags (1: coinbase/coinstake)
//!                           [| script: ONLY for an owner of kind OTHER, whose script cannot be told from the owner]
//!   addr  owner (33) | outpoint (36) | value u64 BE | height u32 BE -> nothing  (an owner's UTXOs together)      
//!   pos   height u32 BE  -> stake modifier after the block (32) | 1 if staked else 0      (every block: the staker and
//!                           the difficulty rule read back from here)
//!   ids   height u32 BE  -> block id (32)      the last UNDO_KEEP blocks: tells a reorg
//!   undo  height u32 BE  -> what the block spent and made, to take it back (the last UNDO_KEEP blocks)
//!   meta  "indexed"      -> the highest block the index holds; "utxos" -> how many coins `out` holds (u64 BE)
//!
//! Kotia's own (as chaind-old and Kotia Core): a coin carries the time of its transaction (the kernel of a stake
//! needs it); outputs of a coinstake mature as a coinbase's; an empty output (value 0, no script: the first output of
//! every coinstake and the coinbase of a staked block) never enters the set (CTxOut::IsUnspendable).
//! The coin and block rules (`chaind_core::consensus`) are checked for every block; the scripts and Kotia's own rules
//! (`kotia.rs`: work or stake, signature, difficulty, time stamps) above the height at which the chain went Live. The
//! modifier is carried for every block.

use crate::kotia::{Kernel, PosState, Seen};
use crate::owner::{owner_of, script_of_owner, Owner, OTHER, OWNER_LEN};
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::consensus::{self, Spent};
use chaind_core::mempool::{Coin, CoinSource};
use chaind_core::ChainView;
use chaind_core::kv::{self, Env, RoTxn, RwTxn, Table};
use std::path::Path;
use std::time::{Duration, Instant};

/// What a block spent is kept this far back: for a reorg, and for the wallet's listtransactions (chaind-old kept it
/// for every block; Kotia's records are small: a few hundred bytes a block)
pub const UNDO_KEEP: u32 = crate::wallet::HISTORY_BLOCKS;
/// Blocks in one write transaction, and the longest one runs.
const BATCH_BLOCKS: u32 = 2000;
const BATCH_TIME: Duration = Duration::from_secs(5);
/// What a batch holds from the pool while it works.
const LEASE: u64 = 32 << 20;

/// the fixed part of an `out` record
const OUT_LEN: usize = OWNER_LEN + 8 + 4 + 4 + 1;
const ADDR_LEN: usize = 36 + 8 + 4;
const COINBASE: u8 = 1;
const POS_LEN: usize = 33;

pub type OutPoint = [u8; 36];

pub struct Index {
    pub env: Env,
    meta: Table,
    out: Table,
    addr: Table,
    pos: Table,
    ids: Table,
    undo: Table,
}

pub fn outpoint(txid: &[u8; 32], vout: u32) -> OutPoint {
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
    time: u32,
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
        r.extend(self.time.to_be_bytes());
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
        let o = OWNER_LEN;
        Some(Rec {
            owner: b[..o].try_into().ok()?,
            value: u64::from_be_bytes(b[o..o + 8].try_into().ok()?),
            height: u32::from_be_bytes(b[o + 8..o + 12].try_into().ok()?),
            time: u32::from_be_bytes(b[o + 12..o + 16].try_into().ok()?),
            flags: b[OUT_LEN - 1],
            script: b[OUT_LEN..].to_vec(),
        })
    }

    /// The coin it stands for, with its script (made again from the owner, or the one stored for OTHER).
    fn coin(&self) -> Option<Coin> {
        let script = if self.owner[0] == OTHER { self.script.clone() } else { script_of_owner(&self.owner)? };
        Some(Coin { value: self.value, height: self.height, coinbase: self.flags & COINBASE != 0, pegout: false, script })
    }
}

fn addr_key(owner: &Owner, val: &[u8; ADDR_LEN]) -> [u8; OWNER_LEN + ADDR_LEN] {
    let mut k = [0u8; OWNER_LEN + ADDR_LEN];
    k[..OWNER_LEN].copy_from_slice(owner);
    k[OWNER_LEN..].copy_from_slice(val);
    k
}

fn addr_val(op: &OutPoint, value: u64, height: u32) -> [u8; ADDR_LEN] {
    let mut v = [0u8; ADDR_LEN];
    v[..36].copy_from_slice(op);
    v[36..44].copy_from_slice(&value.to_be_bytes());
    v[44..].copy_from_slice(&height.to_be_bytes());
    v
}

/// As Kotia Core (CTxOut::IsUnspendable): an OP_RETURN output, and an empty one (value 0, no script), never become
/// coins. (OP_RETURN: `owner_of` gives no owner.)
fn unspendable(value: u64, script: &[u8]) -> bool {
    value == 0 && script.is_empty()
}

/// A spent coin with the time of its transaction (the kernel of a stake needs it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpentCoin {
    pub coin: Coin,
    pub time: u32,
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
        let mut v = Vec::with_capacity(8 + self.spent.len() * (40 + OUT_LEN) + self.made.len() * (36 + OWNER_LEN + 8));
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
        let path = dir.join("index.rocks");
        std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let env = Env::open(&path).map_err(|e| e.to_string())?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        let e = |x: kv::Error| x.to_string();
        let meta = env.create_table(&mut w, "meta").map_err(e)?;
        let out = env.create_table(&mut w, "out").map_err(e)?;
        let addr = env.create_table(&mut w, "addr").map_err(e)?;
        let pos = env.create_table(&mut w, "pos").map_err(e)?;
        let ids = env.create_table(&mut w, "ids").map_err(e)?;
        let undo = env.create_table(&mut w, "undo").map_err(e)?;
        w.commit().map_err(|x| x.to_string())?;
        Ok(Index { env, meta, out, addr, pos, ids, undo })
    }

    pub fn indexed(&self) -> u32 {
        let Ok(r) = self.env.read_txn() else { return 0 };
        self.meta.get(&r, b"indexed").ok().flatten().and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0)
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

    /// The UTXOs of an owner with their transactions' times: (outpoint, value, height, tx time). For the staker.
    pub fn coins_of(&self, owner: &Owner) -> Vec<(OutPoint, u64, u32, u32)> {
        let Ok(r) = self.env.read_txn() else { return vec![] };
        let Ok(it) = self.addr.prefix_iter(&r, &owner[..]) else { return vec![] };
        it.flatten()
            .filter_map(|(k, _)| {
                let v = k.get(OWNER_LEN..)?;
                let op: OutPoint = v.get(..36)?.try_into().ok()?;
                let rec = Rec::decode(&self.out.get(&r, &op[..]).ok()??)?;
                Some((op, rec.value, rec.height, rec.time))
            })
            .collect()
    }

    /// A confirmed coin, with its script.
    pub fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin> {
        let r = self.env.read_txn().ok()?;
        Rec::decode(&self.out.get(&r, &outpoint(&txid.0, vout)[..]).ok()??)?.coin()
    }

    /// Every UTXO: (outpoint, value, height, tx time, coinbase/coinstake). For comparing with another node's set.
    pub fn each_utxo(&self, mut f: impl FnMut(&OutPoint, u64, u32, u32, bool)) -> Result<(), String> {
        let r = self.env.read_txn().map_err(|e| e.to_string())?;
        for kv in self.out.iter(&r).map_err(|e| e.to_string())? {
            let (k, v) = kv.map_err(|e| e.to_string())?;
            let op: OutPoint = k.try_into().map_err(|_| "bad out key")?;
            let rec = Rec::decode(&v).ok_or("bad out record")?;
            f(&op, rec.value, rec.height, rec.time, rec.flags & COINBASE != 0);
        }
        Ok(())
    }

    /// One transaction: its inputs leave the set, its outputs enter it. Returns the coins it spent, in input order
    /// (empty for a coinbase), with their transactions' times.
    pub fn apply_tx(&self, w: &mut RwTxn, tx: &Tx, height: u32, undo: &mut Undo) -> Result<Vec<SpentCoin>, String> {
        let coinbase = tx.is_coinbase();
        let mut spent = Vec::new();
        let (made_before, mut replaced) = (undo.made.len(), 0);
        if !coinbase {
            for i in &tx.inputs {
                let op = outpoint(&i.prevout.txid.0, i.prevout.vout);
                let raw = match self.out.get(w, &op[..]).map_err(|e| e.to_string())? {
                    Some(r) => r,
                    None => return Err(format!("tx {}: input {}:{} is not in the set (bad-txns-inputs-missingorspent)", tx.txid.to_hex(), i.prevout.txid.to_hex(), i.prevout.vout)),
                };
                let rec = Rec::decode(&raw).ok_or("out record unreadable")?;
                spent.push(SpentCoin { coin: rec.coin().ok_or("out record: no script for its owner")?, time: rec.time });
                self.out.delete(w, &op[..]).map_err(|e| e.to_string())?;
                self.addr.delete(w, &addr_key(&rec.owner, &addr_val(&op, rec.value, rec.height))).map_err(|e| e.to_string())?;
                undo.spent.push((op, raw));
            }
        }
        // a coinstake's outputs mature as a coinbase's
        let flags = if coinbase || tx.is_coinstake() { COINBASE } else { 0 };
        let time = tx.time.unwrap_or(0);
        for (n, o) in tx.outputs.iter().enumerate() {
            if unspendable(o.value, &o.script_pubkey) {
                continue;
            }
            if let Some(owner) = owner_of(&o.script_pubkey) {
                let op = outpoint(&tx.txid.0, n as u32);
                let rec = Rec { owner, value: o.value, height, time, flags, script: o.script_pubkey.clone() };
                if coinbase && self.out.get(w, &op[..]).map_err(|e| e.to_string())?.is_some() {
                    replaced += 1;
                }
                self.out.put(w, &op[..], &rec.encode()).map_err(|e| e.to_string())?;
                self.addr.put(w, &addr_key(&owner, &addr_val(&op, o.value, height)), &[]).map_err(|e| e.to_string())?;
                undo.made.push((op, owner, o.value));
            }
        }
        self.count_utxos(w, undo.made.len() - made_before, spent.len() + replaced)?;
        Ok(spent)
    }

    /// One block's coins: its transactions in order (an output may be spent later in the same block). Returns the
    /// coins each transaction spent.
    pub fn apply_block(&self, w: &mut RwTxn, b: &Block, height: u32) -> Result<Vec<Vec<SpentCoin>>, String> {
        let mut undo = Undo::default();
        let mut spent = Vec::with_capacity(b.txs.len());
        for tx in &b.txs {
            spent.push(self.apply_tx(w, tx, height, &mut undo)?);
        }
        self.ids.put(w, &height.to_be_bytes(), &b.id.0).map_err(|e| e.to_string())?;
        self.undo.put(w, &height.to_be_bytes(), &undo.encode()).map_err(|e| e.to_string())?;
        if height > UNDO_KEEP {
            let old = (height - UNDO_KEEP).to_be_bytes();
            let _ = self.ids.delete(w, &old);
            let _ = self.undo.delete(w, &old);
        }
        Ok(spent)
    }

    /// The stake modifier after block `height`, and whether it was staked.
    pub fn put_pos(&self, w: &mut RwTxn, height: u32, modifier: &Hash256, staked: bool) -> Result<(), String> {
        let mut v = [0u8; POS_LEN];
        v[..32].copy_from_slice(&modifier.0);
        v[32] = staked as u8;
        self.pos.put(w, &height.to_be_bytes(), &v).map_err(|e| e.to_string())
    }

    fn pos_in(&self, r: &RoTxn, height: u32) -> Option<(Hash256, bool)> {
        let v = self.pos.get(r, &height.to_be_bytes()[..]).ok()??;
        (v.len() == POS_LEN).then(|| (Hash256(v[..32].try_into().unwrap()), v[32] == 1))
    }

    /// The stake modifier after block `height`, and whether it was staked (for the staker and for comparing).
    pub fn pos_at(&self, height: u32) -> Option<(Hash256, bool)> {
        let r = self.env.read_txn().ok()?;
        self.pos_in(&r, height)
    }

    /// What block `height` spent: (outpoint, (value, script)), from its undo record (the last UNDO_KEEP blocks).
    pub fn spent_in(&self, height: u32) -> Option<Vec<(OutPoint, (u64, Vec<u8>))>> {
        let r = self.env.read_txn().ok()?;
        let u = Undo::decode(&self.undo.get(&r, &height.to_be_bytes()[..]).ok()??)?;
        u.spent.iter().map(|(op, raw)| {
            let c = Rec::decode(raw)?.coin()?;
            Some((*op, (c.value, c.script)))
        }).collect()
    }

    /// A coin block `height` spent, as it was: (value, script, height, tx time). From the block's undo record (the
    /// last UNDO_KEEP blocks).
    pub fn spent_coin(&self, height: u32, op: &OutPoint) -> Option<(u64, Vec<u8>, u32, u32)> {
        let r = self.env.read_txn().ok()?;
        let u = Undo::decode(&self.undo.get(&r, &height.to_be_bytes()[..]).ok()??)?;
        let (_, raw) = u.spent.iter().find(|(o, _)| o == op)?;
        let rec = Rec::decode(raw)?;
        let c = rec.coin()?;
        Some((c.value, c.script, rec.height, rec.time))
    }

    /// Take the block at `height` back (a reorg).
    pub fn unapply_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let key = height.to_be_bytes();
        let rec = self.undo.get(w, &key[..]).map_err(|e| e.to_string())?.ok_or_else(|| format!("no undo record for block {height} (a reorg deeper than {UNDO_KEEP}: index again)"))?;
        let u = Undo::decode(&rec).ok_or("undo record unreadable")?;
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
        self.pos.delete(w, &key[..]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn set_indexed(&self, w: &mut RwTxn, h: u32) -> Result<(), String> {
        self.meta.put(w, b"indexed", &h.to_be_bytes()).map_err(|e| e.to_string())
    }

    fn id_at(&self, h: u32) -> Option<[u8; 32]> {
        let r = self.env.read_txn().ok()?;
        self.ids.get(&r, &h.to_be_bytes()[..]).ok().flatten().and_then(|v| v.try_into().ok())
    }

    /// The Kotia state on top of block `tip`: modifier and kinds from `pos`, bits and times from the headers.
    pub fn pos_state(&self, tip: u32, header: impl Fn(u32) -> Option<arcade_chain::Header>) -> Option<PosState> {
        let r = self.env.read_txn().ok()?;
        PosState::load(tip, |h| {
            let (m, staked) = self.pos_in(&r, h)?;
            let hd = header(h)?;
            Some((m, staked, Seen { bits: hd.bits, time: hd.time }))
        })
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

/// One block on top of `state`: coins, the coin and block rules, and when `full` the scripts and Kotia's rules; the
/// state moves on and the modifier is written. Used by the index run and by the replay of stored blocks.
pub fn index_block(idx: &Index, w: &mut RwTxn, view_params: &'static arcade_chain::params::ChainParams, rules: &arcade_chain::params::ChainParams, b: &Block, height: u32, state: &mut PosState, full: bool, mtp: &dyn Fn(u32) -> Option<u32>) -> Result<(), String> {
    let coins = idx.apply_block(w, b, height)?;
    if full {
        // Kotia's rules before the state moves (the kernel is the coin the coinstake's first input spent)
        let kernel = if b.is_proof_of_stake() {
            coins.get(1).and_then(|c| c.first()).map(|k| Kernel { value: k.coin.value, height: k.coin.height, tx_time: k.time })
        } else {
            None
        };
        // the parent's median time past decides whether Scrypt is back (only asked above the last PoW height)
        let reactivated = height > crate::kotia::LAST_POW_BLOCK
            && crate::kotia::scrypt_reactivated(height, mtp(height - 1).ok_or_else(|| format!("no median time past at {}", height - 1))?);
        state.check(view_params, b, height, kernel, reactivated)?;
    }
    let spent: Vec<Vec<Spent>> = coins
        .iter()
        .map(|v| v.iter().map(|c| Spent { value: c.coin.value, script: &c.coin.script, height: c.coin.height, coinbase: c.coin.coinbase, pegout: false }).collect())
        .collect();
    let flags = if full { Some(crate::kotia::script_flags(b.header.time)) } else { None };
    consensus::check(rules, b, height, &spent, flags, mtp).map_err(|e| format!("tx {}: {}", e.tx.to_hex(), e.why))?;
    let staked = state.step(b);
    idx.put_pos(w, height, &state.modifier, staked)
}

/// The index thread: follows what the core has stored, from stage Live on. Ends when the chain stops.
pub fn run(view: ChainView, idx: std::sync::Arc<Index>) {
    let say = |s: &str| chaind_core::log::log(&view.chain, &format!("index: {s}"));
    // the rules a block is checked against when it is connected (a replay would check the others too)
    let rules = consensus::enforced_only(view.params);
    let mut last_say = Instant::now();
    let mut state: Option<PosState> = None;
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
            state = None;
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
        let stored = view.stored();
        if indexed >= stored {
            view.set_busy(false);
            view.set_indexed(indexed);
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        // the Kotia state on top of what is indexed (read back once, then carried along)
        if state.is_none() {
            state = idx.pos_state(indexed, |h| view.header(h));
            if state.is_none() {
                say(&format!("no stake modifier for block {indexed}: index again from 0"));
                view.wait_for_blocks(Duration::from_secs(60));
                continue;
            }
        }
        view.set_busy(true);
        // a working set from the process' pool: waits if other chains hold it
        if !view.mem.take(&view.chain, LEASE, Duration::from_secs(10)) {
            continue;
        }
        let live_at = view.live_at();
        let t0 = Instant::now();
        let mut confirmed: Vec<Block> = Vec::new();
        let mut st = state.clone().unwrap();
        let result = (|| -> Result<u32, String> {
            let mut w = idx.env.write_txn().map_err(|e| e.to_string())?;
            let mut h = indexed;
            let mut n = 0;
            while h < stored && n < BATCH_BLOCKS && t0.elapsed() < BATCH_TIME && !view.stopping() {
                let next = h + 1;
                let Some(raw) = view.block(next) else { break };
                let b = Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {next} on disk does not parse: {e}"))?;
                index_block(&idx, &mut w, view.params, &rules, &b, next, &mut st, next > live_at, &|x| mtp(&view, x))
                    .map_err(|e| format!("block {next} breaks the rules: {e}"))?;
                if next > live_at {
                    confirmed.push(b);
                }
                h = next;
                n += 1;
            }
            idx.set_indexed(&mut w, h)?;
            w.commit().map_err(|e| e.to_string())?;
            Ok(h)
        })();
        view.mem.give_back(&view.chain, LEASE);
        match result {
            Ok(h) => {
                state = Some(st);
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
                // the state stays as it was before the batch (the batch was not written)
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

    /// A Kotia transaction (PPCoin layout: version, nTime, inputs, outputs, lock time), parsed back so its txid is real.
    fn tx(time: u32, inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)]) -> Tx {
        let mut v = 1i32.to_le_bytes().to_vec();
        v.extend(time.to_le_bytes());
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
        Tx::parse_with(&v, &arcade_chain::params::KOTIA_MAIN.format).unwrap()
    }

    fn open_tmp(n: &str) -> (Index, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("chaind-kot-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (Index::open(&d).unwrap(), d)
    }

    fn apply(i: &Index, t: &Tx, h: u32) -> Vec<SpentCoin> {
        let mut u = Undo::default();
        let mut w = i.env.write_txn().unwrap();
        let s = i.apply_tx(&mut w, t, h, &mut u).unwrap();
        w.commit().unwrap();
        s
    }

    #[test]
    fn a_coin_keeps_its_transaction_time_for_the_kernel() {
        let (i, d) = open_tmp("time");
        let cb = tx(1_600_000_000, &[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1))]);
        assert_eq!(cb.time, Some(1_600_000_000));
        apply(&i, &cb, 3);
        let pay = tx(1_600_000_100, &[(cb.txid, 0)], &[(40, p2pkh(2))]);
        let s = apply(&i, &pay, 30);
        assert_eq!(s[0].time, 1_600_000_000);
        assert_eq!((s[0].coin.value, s[0].coin.height, s[0].coin.coinbase), (50, 3, true));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn empty_outputs_are_not_coins_and_coinstake_outputs_mature_like_a_coinbase() {
        let (i, d) = open_tmp("stake");
        let cb = tx(1, &[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1))]);
        apply(&i, &cb, 1);
        // a coinstake: one input, output 0 empty, output 1 the staker's
        let cs = tx(2, &[(cb.txid, 0)], &[(0, vec![]), (70, p2pkh(1))]);
        assert!(cs.is_coinstake());
        apply(&i, &cs, 30);
        assert!(i.coin(&cs.txid, 0).is_none(), "the empty output is no coin");
        let c = i.coin(&cs.txid, 1).unwrap();
        assert!(c.coinbase, "a coinstake's output matures as a coinbase's");
        assert_eq!(i.utxo_count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn undo_takes_a_block_back_with_its_modifier() {
        let (i, d) = open_tmp("undo");
        let cb = tx(1, &[(Hash256::ZERO, 0xffff_ffff)], &[(50, p2pkh(1))]);
        apply(&i, &cb, 1);
        let pay = tx(2, &[(cb.txid, 0)], &[(50, p2pkh(2))]);
        let mut u = Undo::default();
        let mut w = i.env.write_txn().unwrap();
        i.apply_tx(&mut w, &pay, 2, &mut u).unwrap();
        i.undo.put(&mut w, &2u32.to_be_bytes()[..], &u.encode()).unwrap();
        i.put_pos(&mut w, 2, &Hash256([7; 32]), true).unwrap();
        w.commit().unwrap();
        assert_eq!(i.pos_at(2), Some((Hash256([7; 32]), true)));
        let mut w = i.env.write_txn().unwrap();
        i.unapply_block(&mut w, 2).unwrap();
        w.commit().unwrap();
        assert_eq!(i.coin(&cb.txid, 0).unwrap().value, 50);
        assert!(i.coin(&pay.txid, 0).is_none());
        assert_eq!(i.pos_at(2), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
