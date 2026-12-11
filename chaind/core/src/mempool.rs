//! Unconfirmed transactions, the same for every chain: checked as a block's would be (the coins they spend exist and
//! are not spent twice, amounts, coinbase maturity, lock time, scripts with the next block's flags) plus a minimum
//! fee; dropped when a block confirms them or spends what they spend. Where the coins come from is the module's
//! (its index): it hands the core a `CoinSource`. The memory the mempool holds is taken from the process' one pool.
//!
//! The checks are those of chaind 0.1's mempool (src/mempool.rs), unchanged.
//!
//! A peer's transaction that spends a coin we do not know is set aside for a while and checked again after the next
//! block (user 2026-12-09): the network may have a block before our index does, and what spends its coins was refused
//! and forgotten for good (tLTC: 21 of 21 missing transactions spent coins of the block we were late with).

use crate::consensus::{self, Spent};
use crate::ram::Pool;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use std::collections::HashMap;

/// The minimum fee per 1000 bytes: 0.001 coins, as chaind 0.1 had it. A chain's conf may set `min_fee_per_kb` (what the
/// coin's own nodes relay is the coin's own rule; a fee below theirs only means the transaction waits).
pub const DEFAULT_MIN_FEE_PER_KB: u64 = 100_000;
/// The largest transaction taken: Core's MAX_STANDARD_TX_WEIGHT (400,000 weight units = 100 kvB). Weight = size without
/// witness x 3 + full size, so witness data (inscriptions) counts a quarter (until 2026-12-11 the full size was held
/// against 100,000 bytes: a reveal over 100 kB was refused with tx-size although Core relays it).
pub const MAX_TX_WEIGHT: usize = 400_000;
/// Why a transaction is refused whose coin is not there: unknown (yet) or spent.
pub const MISSING: &str = "bad-txns-inputs-missingorspent";
/// Transactions set aside at most, and for how long (Core: DEFAULT_MAX_ORPHAN_TRANSACTIONS, ORPHAN_TX_EXPIRE_TIME).
pub const MAX_WAITING: usize = 100;
pub const WAIT_FOR: std::time::Duration = std::time::Duration::from_secs(20 * 60);

/// A coin as the mempool and the checks need it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coin {
    pub value: u64,
    pub height: u32,
    pub coinbase: bool,
    /// a Litecoin MWEB peg-out (a HogEx output after the first): it matures too, sooner
    pub pegout: bool,
    pub script: Vec<u8>,
}

/// The confirmed coins, as the module's index has them.
pub trait CoinSource: Send + Sync {
    fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin>;
    /// The block the coins are at (the index's height).
    fn height(&self) -> u32;
}

pub type OutKey = [u8; 36];

pub fn outkey(txid: &Hash256, vout: u32) -> OutKey {
    let mut k = [0u8; 36];
    k[..32].copy_from_slice(&txid.0);
    k[32..].copy_from_slice(&vout.to_be_bytes());
    k
}

pub struct MemTx {
    pub tx: Tx,
    pub fee: u64,
    pub time: u64,
}

/// A peer's transaction whose coins were not there at block `at`.
struct Waiting {
    id: Hash256,
    raw: Vec<u8>,
    /// the connection it came from
    from: u64,
    at: u32,
    since: std::time::Instant,
}

pub struct Mempool {
    chain: String,
    pool: std::sync::Arc<Pool>,
    pub txs: HashMap<Hash256, MemTx>,
    /// outpoint -> the mempool transaction spending it
    spent_by: HashMap<OutKey, Hash256>,
    /// in the order they came
    pub order: Vec<Hash256>,
    pub bytes: u64,
    pub min_fee_per_kb: u64,
    /// set aside, oldest first
    waiting: Vec<Waiting>,
}

impl Mempool {
    pub fn new(chain: &str, pool: std::sync::Arc<Pool>, min_fee_per_kb: u64) -> Mempool {
        Mempool { chain: chain.to_string(), pool, txs: HashMap::new(), spent_by: HashMap::new(), order: Vec::new(), bytes: 0, min_fee_per_kb, waiting: Vec::new() }
    }

    /// An output of a mempool transaction (an unconfirmed parent).
    pub fn coin(&self, k: &OutKey) -> Option<Coin> {
        let txid = Hash256(k[..32].try_into().unwrap());
        let vout = u32::from_be_bytes(k[32..].try_into().unwrap());
        let t = self.txs.get(&txid)?;
        let o = t.tx.outputs.get(vout as usize)?;
        Some(Coin { value: o.value, height: u32::MAX, coinbase: false, pegout: false, script: o.script_pubkey.clone() })
    }

    /// The mempool transaction that spends an outpoint, if one does.
    pub fn spends(&self, k: &OutKey) -> Option<Hash256> {
        self.spent_by.get(k).copied()
    }

    fn remove(&mut self, txid: &Hash256) {
        if let Some(t) = self.txs.remove(txid) {
            for i in &t.tx.inputs {
                self.spent_by.remove(&outkey(&i.prevout.txid, i.prevout.vout));
            }
            self.order.retain(|x| x != txid);
            self.bytes = self.bytes.saturating_sub(t.tx.raw.len() as u64);
            self.pool.give_back(&self.chain, t.tx.raw.len() as u64);
            // whatever spent its outputs goes too
            for v in 0..t.tx.outputs.len() as u32 {
                if let Some(child) = self.spent_by.get(&outkey(txid, v)).copied() {
                    self.remove(&child);
                }
            }
        }
    }

    /// A block came: its transactions are confirmed, and what spends the same coins as they do is void.
    pub fn block_connected(&mut self, txs: &[Tx]) {
        for t in txs {
            self.remove(&t.txid);
            if !t.is_coinbase() {
                for i in &t.inputs {
                    if let Some(c) = self.spent_by.get(&outkey(&i.prevout.txid, i.prevout.vout)).copied() {
                        self.remove(&c);
                    }
                }
            }
        }
    }

    /// A reorg: what was checked against the old branch is not known to hold; start empty.
    pub fn clear(&mut self) {
        let ids: Vec<Hash256> = self.order.clone();
        for id in ids {
            self.remove(&id);
        }
    }

    /// Check a transaction against the confirmed coins and the mempool and take it in. Ok(txid) or Core's reason.
    pub fn accept(&mut self, params: &ChainParams, raw: &[u8], coins: &dyn CoinSource) -> Result<Hash256, String> {
        let tx = Tx::parse_with(raw, &params.format).map_err(|_| "TX decode failed".to_string())?;
        if tx.is_coinbase() {
            return Err("coinbase".into());
        }
        if tx.inputs.is_empty() || tx.outputs.is_empty() {
            return Err("bad-txns-vin-empty / vout-empty".into());
        }
        if tx.encode_legacy().len() * 3 + raw.len() > MAX_TX_WEIGHT {
            return Err("tx-size".into());
        }
        if self.txs.contains_key(&tx.txid) {
            return Err("txn-already-in-mempool".into());
        }
        let tip = coins.height();
        let height = tip + 1;
        let mut seen = std::collections::HashSet::new();
        let mut spent = Vec::with_capacity(tx.inputs.len());
        for i in &tx.inputs {
            let k = outkey(&i.prevout.txid, i.prevout.vout);
            if !seen.insert(k) {
                return Err("bad-txns-inputs-duplicate".into());
            }
            if self.spends(&k).is_some() {
                return Err("txn-mempool-conflict".into());
            }
            let c = match self.coin(&k) {
                Some(c) => c,
                None => coins.coin(&i.prevout.txid, i.prevout.vout).ok_or(MISSING)?,
            };
            spent.push(c);
        }
        let vr = params.value_rules.ok_or("no coin rules for this chain")?;
        let (mut vin, mut vout) = (0u128, 0u128);
        for c in &spent {
            vin += c.value as u128;
            if c.coinbase && c.height != u32::MAX && height.saturating_sub(c.height) < (vr.maturity)(c.height) {
                return Err("bad-txns-premature-spend-of-coinbase".into());
            }
        }
        for o in &tx.outputs {
            if o.value > vr.max_money {
                return Err("bad-txns-vout-toolarge".into());
            }
            vout += o.value as u128;
        }
        if vin < vout {
            return Err("bad-txns-in-belowout".into());
        }
        let fee = (vin - vout) as u64;
        // per 1000 vbytes, as Core counts them: a SegWit transaction's witness weighs a quarter (BIP141); until 2026-12-01
        // the raw size was taken, so a SegWit payment at the coin's minimum rate was refused
        let vsize = (tx.encode_legacy().len() * 3 + raw.len()).div_ceil(4) as u64;
        let need = self.min_fee_per_kb * vsize / 1000;
        if fee < need {
            return Err(format!("min relay fee not met: {fee} < {need} (66: insufficient priority)"));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if !arcade_chain::sigops::is_final(&tx, height, now as u32) {
            return Err("non-final".into());
        }
        if let Some(flags) = consensus::script_flags(params, height, true) {
            let sp: Vec<Spent> = spent.iter().map(|c| Spent { value: c.value, script: &c.script, height: c.height.min(tip), coinbase: c.coinbase, pegout: c.pegout }).collect();
            consensus::tx_scripts(params, &tx, &sp, height, flags).map_err(|e| format!("mandatory-script-verify-flag-failed ({})", e.why))?;
        }
        // its memory comes from the process' pool: a full pool refuses it (the chain's own work goes first)
        if !self.pool.try_take(&self.chain, raw.len() as u64) {
            return Err("mempool full".into());
        }
        let txid = tx.txid;
        for i in &tx.inputs {
            self.spent_by.insert(outkey(&i.prevout.txid, i.prevout.vout), txid);
        }
        self.bytes += raw.len() as u64;
        self.order.push(txid);
        self.txs.insert(txid, MemTx { tx, fee, time: now });
        Ok(txid)
    }

    // ---- set aside until the next block ----

    /// Set a transaction aside that was refused with [`MISSING`] at block `at`. The oldest one makes room.
    pub fn set_aside(&mut self, id: Hash256, raw: &[u8], from: u64, at: u32) {
        if self.is_waiting(&id) {
            return;
        }
        if self.waiting.len() >= MAX_WAITING {
            self.drop_waiting(0);
        }
        if self.pool.try_take(&self.chain, raw.len() as u64) {
            self.waiting.push(Waiting { id, raw: raw.to_vec(), from, at, since: std::time::Instant::now() });
        }
    }

    pub fn is_waiting(&self, id: &Hash256) -> bool {
        self.waiting.iter().any(|w| w.id == *id)
    }

    fn drop_waiting(&mut self, i: usize) -> Waiting {
        let w = self.waiting.remove(i);
        self.pool.give_back(&self.chain, w.raw.len() as u64);
        w
    }

    /// Check again what was set aside at another block than the coins are at now (nothing to do while no block came).
    /// What passes is in the mempool; returned with the connection it came from. What still misses a coin stays until
    /// WAIT_FOR is over; what fails for any other reason goes.
    pub fn recheck(&mut self, params: &ChainParams, coins: &dyn CoinSource) -> Vec<(Hash256, u64)> {
        let mut taken = Vec::new();
        let mut i = 0;
        while i < self.waiting.len() {
            if self.waiting[i].since.elapsed() >= WAIT_FOR || self.txs.contains_key(&self.waiting[i].id) {
                self.drop_waiting(i);
            } else {
                i += 1;
            }
        }
        let tip = coins.height();
        if self.waiting.iter().all(|w| w.at == tip) {
            return taken;
        }
        // again while one was taken: another may spend its outputs
        loop {
            let before = taken.len();
            let mut i = 0;
            while i < self.waiting.len() {
                let raw = std::mem::take(&mut self.waiting[i].raw);
                let r = self.accept(params, &raw, coins);
                self.waiting[i].raw = raw;
                match r {
                    Err(e) if e == MISSING => i += 1,
                    Ok(id) => {
                        let w = self.drop_waiting(i);
                        taken.push((id, w.from));
                    }
                    Err(_) => {
                        self.drop_waiting(i);
                    }
                }
            }
            if taken.len() == before {
                break;
            }
        }
        for w in &mut self.waiting {
            w.at = tip;
        }
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Coins a test hands the mempool: anyone-can-spend scripts (OP_TRUE), so no signature is needed and the script
    /// check still runs.
    struct Coins(HashMap<OutKey, Coin>, u32);

    impl CoinSource for Coins {
        fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin> {
            self.0.get(&outkey(txid, vout)).cloned()
        }
        fn height(&self) -> u32 {
            self.1
        }
    }

    fn tx(inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut v = 2i32.to_le_bytes().to_vec();
        v.push(inputs.len() as u8);
        for (t, n) in inputs {
            v.extend(t.0);
            v.extend(n.to_le_bytes());
            v.push(0);
            v.extend(0xffff_fffeu32.to_le_bytes());
        }
        v.push(outputs.len() as u8);
        for (val, s) in outputs {
            v.extend(val.to_le_bytes());
            v.push(s.len() as u8);
            v.extend(s);
        }
        v.extend(0u32.to_le_bytes());
        v
    }

    fn setup() -> (Mempool, Coins, &'static ChainParams) {
        let p = &arcade_chain::params::LITECOIN_REGTEST;
        let mut m = HashMap::new();
        let op_true = vec![0x51];
        m.insert(outkey(&Hash256([1; 32]), 0), Coin { value: 10_000_000, height: 10, coinbase: false, pegout: false, script: op_true.clone() });
        m.insert(outkey(&Hash256([2; 32]), 0), Coin { value: 10_000_000, height: 195, coinbase: true, pegout: false, script: op_true });
        (Mempool::new("t", Arc::new(Pool::new(64 << 20)), DEFAULT_MIN_FEE_PER_KB), Coins(m, 200), p)
    }

    #[test]
    fn a_good_transaction_is_taken_and_its_coins_are_marked_spent() {
        let (mut mp, coins, p) = setup();
        let raw = tx(&[(Hash256([1; 32]), 0)], &[(9_000_000, vec![0x51])]);
        let id = mp.accept(p, &raw, &coins).unwrap();
        assert!(mp.txs.contains_key(&id));
        assert_eq!(mp.spends(&outkey(&Hash256([1; 32]), 0)), Some(id));
        assert_eq!(mp.txs[&id].fee, 1_000_000);
        // the same again, or another spending the same coin: refused
        assert_eq!(mp.accept(p, &raw, &coins).unwrap_err(), "txn-already-in-mempool");
        let other = tx(&[(Hash256([1; 32]), 0)], &[(8_000_000, vec![0x51])]);
        assert_eq!(mp.accept(p, &other, &coins).unwrap_err(), "txn-mempool-conflict");
        // a child of the unconfirmed one is fine
        let child = tx(&[(id, 0)], &[(8_000_000, vec![0x51])]);
        assert!(mp.accept(p, &child, &coins).is_ok());
        // a block confirms the parent: both leave (the child spends what the block made, it is not void: but it is
        // checked again only when it comes again; chaind 0.1 dropped it too)
        let t = Tx::parse(&raw).unwrap();
        mp.block_connected(&[t]);
        assert!(!mp.txs.contains_key(&id));
    }

    /// Size is weight (Core MAX_STANDARD_TX_WEIGHT): a 150 kB witness (an inscription's reveal) is taken, the same
    /// bytes without witness are not
    #[test]
    fn size_is_weight_witness_counts_a_quarter() {
        let (mut mp, mut coins, p) = setup();
        // P2WSH coin whose script drops 300 items and leaves OP_TRUE
        let script: Vec<u8> = std::iter::repeat_n(0x6d, 150).chain([0x51]).collect();
        let spk: Vec<u8> = [&[0x00, 0x20][..], &arcade_chain::hash::sha256(&script)].concat();
        coins.0.insert(outkey(&Hash256([3; 32]), 0), Coin { value: 10_000_000, height: 10, coinbase: false, pegout: false, script: spk });
        let base = tx(&[(Hash256([3; 32]), 0)], &[(5_000_000, vec![0x51])]);
        let mut raw = base[..4].to_vec();
        raw.extend([0x00, 0x01]);
        raw.extend(&base[4..base.len() - 4]);
        raw.extend([0xfd, 0x2d, 0x01]); // 301 items
        for _ in 0..300 {
            raw.extend([0xfd, 0xf4, 0x01]);
            raw.extend([7u8; 500]);
        }
        raw.push(script.len() as u8);
        raw.extend(&script);
        raw.extend(0u32.to_le_bytes());
        assert!(raw.len() > 150_000);
        mp.accept(p, &raw, &coins).unwrap();
        // 110 kB in the base part (an output script that big) weighs 440,000: refused
        let mut big = tx(&[(Hash256([1; 32]), 0)], &[(9_000_000, vec![0x51])]);
        let n = big.len();
        big.truncate(n - 4 - 1 - 1); // drop output script (len + OP_TRUE) and locktime
        big.extend([0xfe]);
        big.extend(110_000u32.to_le_bytes());
        big.extend(vec![0x51; 110_000]);
        big.extend(0u32.to_le_bytes());
        assert_eq!(mp.accept(p, &big, &coins).unwrap_err(), "tx-size");
    }

    #[test]
    fn the_checks_refuse_what_they_should() {
        let (mut mp, coins, p) = setup();
        // missing coin
        assert_eq!(mp.accept(p, &tx(&[(Hash256([9; 32]), 0)], &[(1, vec![0x51])]), &coins).unwrap_err(), "bad-txns-inputs-missingorspent");
        // more out than in
        assert_eq!(mp.accept(p, &tx(&[(Hash256([1; 32]), 0)], &[(20_000_000, vec![0x51])]), &coins).unwrap_err(), "bad-txns-in-belowout");
        // fee too low
        assert!(mp.accept(p, &tx(&[(Hash256([1; 32]), 0)], &[(9_999_999, vec![0x51])]), &coins).unwrap_err().starts_with("min relay fee"));
        // a young coinbase coin (made at 195, the next block is 201: regtest maturity 100)
        assert_eq!(mp.accept(p, &tx(&[(Hash256([2; 32]), 0)], &[(1, vec![0x51])]), &coins).unwrap_err(), "bad-txns-premature-spend-of-coinbase");
        // duplicate input
        assert_eq!(mp.accept(p, &tx(&[(Hash256([1; 32]), 0), (Hash256([1; 32]), 0)], &[(1, vec![0x51])]), &coins).unwrap_err(), "bad-txns-inputs-duplicate");
        assert!(mp.txs.is_empty());
    }

    #[test]
    fn a_script_that_fails_is_refused() {
        let (mut mp, mut coins, p) = setup();
        // OP_FALSE: nobody can spend it
        coins.0.insert(outkey(&Hash256([3; 32]), 0), Coin { value: 10_000_000, height: 10, coinbase: false, pegout: false, script: vec![0x00] });
        let e = mp.accept(p, &tx(&[(Hash256([3; 32]), 0)], &[(9_000_000, vec![0x51])]), &coins).unwrap_err();
        assert!(e.starts_with("mandatory-script-verify-flag-failed"), "{e}");
    }

    #[test]
    fn its_memory_comes_from_the_pool_and_goes_back() {
        let p = &arcade_chain::params::LITECOIN_REGTEST;
        let pool = Arc::new(Pool::new(64 << 20));
        let (_, coins, _) = setup();
        let mut mp = Mempool::new("t", pool.clone(), DEFAULT_MIN_FEE_PER_KB);
        let raw = tx(&[(Hash256([1; 32]), 0)], &[(9_000_000, vec![0x51])]);
        mp.accept(p, &raw, &coins).unwrap();
        assert_eq!(pool.used_by("t"), raw.len() as u64);
        mp.clear();
        assert_eq!(pool.used_by("t"), 0);
        assert!(mp.txs.is_empty() && mp.order.is_empty());
    }

    #[test]
    fn what_misses_a_coin_waits_for_the_next_block() {
        let (mut mp, mut coins, p) = setup();
        // a child of a child of a coin that the next block brings
        let a = tx(&[(Hash256([7; 32]), 0)], &[(9_000_000, vec![0x51])]);
        let ida = Tx::parse(&a).unwrap().txid;
        let b = tx(&[(ida, 0)], &[(8_000_000, vec![0x51])]);
        let idb = Tx::parse(&b).unwrap().txid;
        // and one whose coin never comes
        let never = tx(&[(Hash256([8; 32]), 0)], &[(1, vec![0x51])]);
        let idn = Tx::parse(&never).unwrap().txid;
        for (raw, id, from) in [(&b, idb, 5), (&never, idn, 6), (&a, ida, 4)] {
            assert_eq!(mp.accept(p, raw, &coins).unwrap_err(), MISSING);
            mp.set_aside(id, raw, from, coins.height());
        }
        // no new block: nothing is checked, even if the coin were there
        coins.0.insert(outkey(&Hash256([7; 32]), 0), Coin { value: 10_000_000, height: 201, coinbase: false, pegout: false, script: vec![0x51] });
        assert!(mp.recheck(p, &coins).is_empty());
        // the block is there: the parent first, then its child; each with the peer it came from
        coins.1 += 1;
        assert_eq!(mp.recheck(p, &coins), vec![(ida, 4), (idb, 5)]);
        assert!(mp.txs.contains_key(&ida) && mp.txs.contains_key(&idb));
        assert!(mp.is_waiting(&idn) && !mp.is_waiting(&ida));
        assert!(mp.recheck(p, &coins).is_empty());
        // its time is over
        mp.waiting[0].since = std::time::Instant::now().checked_sub(WAIT_FOR).unwrap();
        assert!(mp.recheck(p, &coins).is_empty());
        assert!(!mp.is_waiting(&idn));
    }

    #[test]
    fn what_fails_otherwise_after_the_block_goes_and_the_room_is_limited() {
        let (mut mp, mut coins, p) = setup();
        // its coin comes, but it pays out more than that
        let bad = tx(&[(Hash256([7; 32]), 0)], &[(20_000_000, vec![0x51])]);
        let id = Tx::parse(&bad).unwrap().txid;
        mp.set_aside(id, &bad, 1, coins.height());
        coins.0.insert(outkey(&Hash256([7; 32]), 0), Coin { value: 10_000_000, height: 201, coinbase: false, pegout: false, script: vec![0x51] });
        coins.1 += 1;
        assert!(mp.recheck(p, &coins).is_empty());
        assert!(!mp.is_waiting(&id) && mp.txs.is_empty());
        // at most MAX_WAITING: the oldest makes room
        for n in 0..=MAX_WAITING as u32 {
            let mut h = [9u8; 32];
            h[..4].copy_from_slice(&n.to_le_bytes());
            mp.set_aside(Hash256(h), &bad, 1, coins.height());
        }
        assert_eq!(mp.waiting.len(), MAX_WAITING);
        let mut first = [9u8; 32];
        first[..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(!mp.is_waiting(&Hash256(first)));
    }
}
