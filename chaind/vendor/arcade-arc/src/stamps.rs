//! Work stamps (docs/ARCADECHAIN.md §14.27, rules version 8): proof of work beside the storage draw.
//!
//! Storage still decides who writes each block and the proof of time when (§6); a stamp decides neither. A stamp is
//! work done on a recent block of the branch, in one of three lanes, and each lane shares its own pot, minted on top of
//! the 50 ARCADE of every block:
//!
//! - **Scrypt** (N=1024, r=1, p=1, as Litecoin and Dogecoin): Scrypt ASICs.
//! - **SHA-256d** (as Bitcoin): SHA-256 ASICs.
//! - **RandomX** (as Monero): ordinary CPUs.
//!
//! A stamp is a Bitcoin-style 80-byte header, so a stock miner mines it through stratum unchanged:
//!
//! ```text
//! version (4) | prev: the id of one of the branch's last STAMP_WINDOW blocks (32) | merkle root (32) | time (4) | bits (4) | nonce (4)
//! ```
//!
//! The merkle root is `sha256d(body)`, the body being what a stratum miner hashes as its coinbase:
//! `magic (8) | lane (1) | payout address (21) | extranonce (0 to 32)`. The magic ties the stamp to one network; the
//! payout address is where the lane's pot pays the stamp. Version, time and bits are the miner's: the rules read only
//! prev, the root and the work.
//!
//! The work: the lane's hash of the 80 bytes (RandomX keyed by the id of a block at least an epoch back, see
//! [`rx_key_height`]), read as a little-endian number as Bitcoin reads it, at most the lane's target. Each lane's target
//! is set every epoch so that about [`params::STAMPS_PER_EPOCH`] stamps go into its blocks; a block takes at most
//! [`params::MAX_STAMPS_PER_LANE`] of each lane.

use crate::block::Payout;
use crate::merkle::Hash;
use crate::params::{self, Net};
use crate::tagged;
use arcade_chain::hash::{sha256d, Hash256};
use arcade_chain::pow::{self, PowAlgo, U256};
use std::collections::VecDeque;

/// The three lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lane {
    Scrypt = 0,
    Sha256d = 1,
    RandomX = 2,
}

pub const LANES: usize = 3;

impl Lane {
    pub const ALL: [Lane; LANES] = [Lane::Scrypt, Lane::Sha256d, Lane::RandomX];

    pub fn from_u8(b: u8) -> Option<Lane> {
        Lane::ALL.get(b as usize).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Lane::Scrypt => "scrypt",
            Lane::Sha256d => "sha256d",
            Lane::RandomX => "randomx",
        }
    }

    pub fn by_name(s: &str) -> Option<Lane> {
        Lane::ALL.into_iter().find(|l| l.name() == s)
    }
}

/// Bytes of the body before the extranonce: magic, lane, payout address.
pub const BODY_FIXED: usize = 8 + 1 + 21;
/// The longest extranonce a body may carry.
pub const EXTRANONCE_MAX: usize = 32;

/// A stamp as a block carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub lane: Lane,
    pub header: [u8; 80],
    pub body: Vec<u8>,
}

/// The first 8 bytes of every stamp's body on `net`.
pub fn magic(net: &Net) -> [u8; 8] {
    tagged::hash(net, "stamp", &[])[..8].try_into().expect("8 bytes")
}

/// What a stratum job puts before the extranonces (its "coinbase 1"): magic, lane, payout.
pub fn body_head(net: &Net, lane: Lane, payout: &Payout) -> Vec<u8> {
    let mut b = magic(net).to_vec();
    b.push(lane as u8);
    b.extend_from_slice(payout);
    b
}

/// An 80-byte header as stratum miners make it: `version | prev | root | time | bits | nonce`, little-endian numbers.
pub fn header(version: u32, prev: &Hash256, root: &Hash256, time: u32, bits: u32, nonce: u32) -> [u8; 80] {
    let mut h = [0u8; 80];
    h[..4].copy_from_slice(&version.to_le_bytes());
    h[4..36].copy_from_slice(&prev.0);
    h[36..68].copy_from_slice(&root.0);
    h[68..72].copy_from_slice(&time.to_le_bytes());
    h[72..76].copy_from_slice(&bits.to_le_bytes());
    h[76..].copy_from_slice(&nonce.to_le_bytes());
    h
}

impl Stamp {
    /// The block the stamp was mined on.
    pub fn prev(&self) -> Hash256 {
        Hash256(self.header[4..36].try_into().expect("32 bytes"))
    }

    /// Where the lane's pot pays it.
    pub fn payout(&self) -> Payout {
        self.body[9..BODY_FIXED].try_into().expect("checked by form()")
    }

    /// What tells two stamps apart: one stamp goes into a branch once.
    pub fn id(&self) -> Hash {
        let mut b = Vec::with_capacity(81);
        b.push(self.lane as u8);
        b.extend_from_slice(&self.header);
        sha256d(&b).0
    }

    /// The stamp's shape, without its work: the body is this network's and this lane's, pays an address of this
    /// network, and is what the header's root covers.
    pub fn form(&self, net: &Net) -> Result<(), &'static str> {
        if self.body.len() < BODY_FIXED || self.body.len() > BODY_FIXED + EXTRANONCE_MAX {
            return Err("stamp: the body's length");
        }
        if self.body[..8] != magic(net) {
            return Err("stamp: not this network's");
        }
        if self.body[8] != self.lane as u8 {
            return Err("stamp: the body names another lane");
        }
        if crate::script::pay_to(net, &self.payout()).is_none() {
            return Err("stamp: the payout isn't an address of this network");
        }
        if sha256d(&self.body).0 != self.header[36..68] {
            return Err("stamp: the header's root isn't the body's");
        }
        Ok(())
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.lane as u8);
        out.extend_from_slice(&self.header);
        out.extend_from_slice(&self.body);
    }

    /// The payload as [`Stamp::encode`] wrote it (the body runs to its end).
    pub fn decode(p: &[u8]) -> Option<Stamp> {
        let lane = Lane::from_u8(*p.first()?)?;
        let header: [u8; 80] = p.get(1..81)?.try_into().ok()?;
        let body = p.get(81..)?.to_vec();
        (body.len() >= BODY_FIXED && body.len() <= BODY_FIXED + EXTRANONCE_MAX).then_some(Stamp { lane, header, body })
    }

    /// The stamp's work hash (RandomX keyed by `rx_key`).
    pub fn hash(&self, rx_key: &Hash) -> Option<Hash256> {
        work_hash(self.lane, &self.header, rx_key)
    }
}

/// The lane's hash of an 80-byte header.
pub fn work_hash(lane: Lane, header: &[u8; 80], rx_key: &Hash) -> Option<Hash256> {
    match lane {
        Lane::Scrypt => Some(pow::pow_hash(PowAlgo::Scrypt, header)),
        Lane::Sha256d => Some(pow::pow_hash(PowAlgo::Sha256d, header)),
        Lane::RandomX => rx::hash(rx_key, header).map(Hash256),
    }
}

/// Whether `hash` is within `bits`.
pub fn meets(hash: &Hash256, bits: u32) -> bool {
    pow::meets_target(hash, bits)
}

/// The block whose id keys RandomX for stamps in the block at `height`: the first block of the epoch before, so the
/// key is known an epoch ahead (miners build their dataset in time) and is deeper than any branch may split off
/// (§6.3's 100 blocks) for most of the epoch. 0 (block 0) for the first two epochs.
pub fn rx_key_height(height: u64) -> u64 {
    (height / params::EPOCH_BLOCKS * params::EPOCH_BLOCKS).saturating_sub(params::EPOCH_BLOCKS)
}

/// The RandomX key when it is block 0: block 0 isn't in the registry's list, so its key is a fixed hash.
pub fn rx_genesis_key(net: &Net) -> Hash {
    tagged::hash(net, "randomx key", &[])
}

/// About how many hashes a stamp takes in each lane when the lanes start (rules version 8's first block): a lane only
/// gets harder from there, by at most [`params::STAMP_RETARGET_CLAMP`] an epoch. A local test chain (block time under
/// [`params::BLOCK_SECONDS`]) starts every lane at 2^10 so a test mines on one core.
pub fn start_bits(net: &Net, lane: Lane) -> u32 {
    let hashes: u64 = if net.block_seconds < params::BLOCK_SECONDS {
        1 << 10
    } else {
        match lane {
            Lane::Scrypt => 1 << 22,
            Lane::Sha256d => 1 << 32,
            Lane::RandomX => 1 << 13,
        }
    };
    pow::bits_from_target(U256::MAX.div_u64(hashes))
}

/// A lane's bits for the next epoch, from this epoch's: `count` stamps went into its blocks, against
/// [`params::STAMPS_PER_EPOCH`] wanted. The target scales by wanted ÷ count, by at most the clamp either way; with no
/// stamp at all it eases by the clamp. Never easier than the lane's start ([`start_bits`]).
pub fn retarget(net: &Net, lane: Lane, bits: u32, count: u64) -> u32 {
    let Some(t) = pow::target_from_bits(bits) else { return start_bits(net, lane) };
    let clamp = params::STAMP_RETARGET_CLAMP;
    let want = params::STAMPS_PER_EPOCH;
    let new = if count == 0 {
        t.mul_u64(clamp).unwrap_or(U256::MAX)
    } else {
        // t × want ÷ count, clamped to [t ÷ clamp, t × clamp].
        let scaled = t.mul_u64(want).map(|x| x.div_u64(count)).unwrap_or_else(|| t.div_u64(count).mul_u64(want).unwrap_or(U256::MAX));
        let lo = t.div_u64(clamp);
        let hi = t.mul_u64(clamp).unwrap_or(U256::MAX);
        scaled.max(lo).min(hi)
    };
    let cap = pow::target_from_bits(start_bits(net, lane)).unwrap_or(U256::MAX);
    let new = if new > cap { cap } else { new };
    // Never 0: a lane always has a target something can meet.
    pow::bits_from_target(if new.is_zero() { U256([1, 0, 0, 0]) } else { new })
}

/// About how many hashes a stamp at `bits` takes.
pub fn hashes_for(bits: u32) -> f64 {
    let w = pow::work_from_bits(bits);
    w.0.iter().enumerate().map(|(i, l)| *l as f64 * 2f64.powi(64 * i as i32)).sum()
}

/// A lane's state on a branch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaneState {
    /// The lane's target this epoch (0: not set yet, the lane's [`start_bits`]).
    pub bits: u32,
    /// Minted for the lane and not shared yet.
    pub pot: u64,
}

/// The work stamps' state on a branch (kept by the registry, §14.27).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub lanes: [LaneState; LANES],
    /// This epoch's stamps, in block order: (lane, payout).
    pub tally: Vec<(Lane, Payout)>,
    /// The stamps of the last blocks: (height, [(lane, stamp id)]), oldest first. A stamp may go into a branch once.
    pub recent: VecDeque<(u64, Vec<(Lane, Hash)>)>,
}

/// What a block changed in [`Work`], to take it back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkUndo {
    lanes: [LaneState; LANES],
    tally_len: usize,
    cleared: Option<Vec<(Lane, Payout)>>,
    pushed: bool,
    popped: Vec<(u64, Vec<(Lane, Hash)>)>,
}

impl Work {
    /// `lane`'s target bits for the next block.
    pub fn bits(&self, net: &Net, lane: Lane) -> u32 {
        match self.lanes[lane as usize].bits {
            0 => start_bits(net, lane),
            b => b,
        }
    }

    /// Whether a stamp is in one of the last blocks already.
    pub fn seen(&self, id: &Hash) -> bool {
        self.recent.iter().any(|(_, v)| v.iter().any(|(_, i)| i == id))
    }

    /// Stamps of `lane` the block at `height` holds so far.
    pub fn in_block(&self, height: u64, lane: Lane) -> usize {
        self.recent.back().filter(|(h, _)| *h == height).map_or(0, |(_, v)| v.iter().filter(|(l, _)| *l == lane).count())
    }

    /// This epoch's stamps of `lane` so far.
    pub fn counted(&self, lane: Lane) -> usize {
        self.tally.iter().filter(|(l, _)| *l == lane).count()
    }

    /// Take in the stamps of the block at `height`, checked: (lane, payout, id).
    pub fn take(&mut self, height: u64, stamps: &[(Lane, Payout, Hash)]) {
        if stamps.is_empty() {
            return;
        }
        if self.recent.back().is_none_or(|(h, _)| *h != height) {
            self.recent.push_back((height, Vec::new()));
        }
        let back = &mut self.recent.back_mut().expect("pushed").1;
        for (lane, pay, id) in stamps {
            back.push((*lane, *id));
            self.tally.push((*lane, *pay));
        }
    }

    /// Before a block's stamps are taken in: what [`Work::undo`] needs.
    pub fn mark(&self) -> WorkUndo {
        WorkUndo { lanes: self.lanes, tally_len: self.tally.len(), ..Default::default() }
    }

    /// The end of the block at `height` (rules version 8): at an epoch's end each lane's pot is shared equally among its
    /// stamps of the epoch (whole units; what doesn't divide stays in the pot) and its target is set for the next
    /// epoch; then the block mints [`params::STAMP_LANE_REWARD`] into each lane's pot. What each address earned.
    pub fn end_block(&mut self, net: &Net, height: u64, u: &mut WorkUndo) -> Vec<(Payout, u64)> {
        let mut credits: std::collections::BTreeMap<Payout, u64> = std::collections::BTreeMap::new();
        if height.is_multiple_of(params::EPOCH_BLOCKS) {
            for lane in Lane::ALL {
                let n = self.counted(lane) as u64;
                let bits = self.bits(net, lane);
                let st = &mut self.lanes[lane as usize];
                if let Some(share) = st.pot.checked_div(n) {
                    if share > 0 {
                        for (_, pay) in self.tally.iter().filter(|(l, _)| *l == lane) {
                            *credits.entry(*pay).or_default() += share;
                        }
                        st.pot -= share * n;
                    }
                }
                st.bits = retarget(net, lane, bits, n);
            }
            if !self.tally.is_empty() {
                u.cleared = Some(std::mem::take(&mut self.tally));
            }
        }
        for st in &mut self.lanes {
            st.pot += params::STAMP_LANE_REWARD;
        }
        u.pushed = self.recent.back().is_some_and(|(h, _)| *h == height);
        // Kept: blocks a stamp for the next block could already be in (its prev at least height + 1 - STAMP_WINDOW).
        while self.recent.front().is_some_and(|(h, _)| h + params::STAMP_WINDOW < height + 2) {
            u.popped.push(self.recent.pop_front().expect("checked"));
        }
        credits.into_iter().collect()
    }

    /// Take back a block: `u` from its [`Work::mark`] and [`Work::end_block`].
    pub fn undo(&mut self, u: WorkUndo) {
        self.lanes = u.lanes;
        if let Some(t) = u.cleared {
            self.tally = t;
        }
        self.tally.truncate(u.tally_len);
        if u.pushed {
            self.recent.pop_back();
        }
        for p in u.popped.into_iter().rev() {
            self.recent.push_front(p);
        }
    }
}

/// RandomX, light mode (a 256 MB cache per key) for checking stamps. One thread owns the caches: the library's caches
/// and machines aren't shared between threads by the Rust wrapper. Recent answers are remembered, since a stamp is
/// checked when it arrives, when a block is made and when the block is taken in.
pub mod rx {
    use super::Hash;
    use randomx_rs::{RandomXCache, RandomXFlag, RandomXVM};
    use std::collections::{HashMap, VecDeque};
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};

    type Ask = (Hash, Vec<u8>, Sender<Option<[u8; 32]>>);

    /// Keys whose caches are kept (the epoch's and the next).
    const KEYS_KEPT: usize = 2;
    /// Answers remembered.
    const MEMO: usize = 4_096;

    static WORKER: OnceLock<Mutex<Sender<Ask>>> = OnceLock::new();
    type Memo = Option<(HashMap<(Hash, Vec<u8>), [u8; 32]>, VecDeque<(Hash, Vec<u8>)>)>;
    static ANSWERS: Mutex<Memo> = Mutex::new(None);

    fn worker() -> Sender<Ask> {
        WORKER
            .get_or_init(|| {
                let (tx, rx) = channel::<Ask>();
                std::thread::Builder::new()
                    .name("randomx".into())
                    .spawn(move || {
                        let flags = RandomXFlag::get_recommended_flags();
                        let mut vms: VecDeque<(Hash, RandomXVM)> = VecDeque::new();
                        for (key, input, reply) in rx {
                            if !vms.iter().any(|(k, _)| *k == key) {
                                let vm = RandomXCache::new(flags, &key).and_then(|c| RandomXVM::new(flags, Some(c), None));
                                match vm {
                                    Ok(vm) => {
                                        vms.push_back((key, vm));
                                        if vms.len() > KEYS_KEPT {
                                            vms.pop_front();
                                        }
                                    }
                                    Err(_) => {
                                        let _ = reply.send(None);
                                        continue;
                                    }
                                }
                            }
                            let out = vms.iter().find(|(k, _)| *k == key).and_then(|(_, vm)| vm.calculate_hash(&input).ok()).and_then(|h| h.try_into().ok());
                            let _ = reply.send(out);
                        }
                    })
                    .expect("a thread for RandomX");
                Mutex::new(tx)
            })
            .lock()
            .unwrap()
            .clone()
    }

    /// RandomX of `input` under `key`, or None when the library can't make a cache (no memory).
    pub fn hash(key: &Hash, input: &[u8]) -> Option<[u8; 32]> {
        let k = (*key, input.to_vec());
        if let Some((m, _)) = ANSWERS.lock().unwrap().as_ref() {
            if let Some(h) = m.get(&k) {
                return Some(*h);
            }
        }
        let (tx, rx) = channel();
        worker().send((*key, input.to_vec(), tx)).ok()?;
        let h = rx.recv().ok()??;
        let mut a = ANSWERS.lock().unwrap();
        let (m, order) = a.get_or_insert_with(Default::default);
        if m.insert(k.clone(), h).is_none() {
            order.push_back(k);
            if order.len() > MEMO {
                if let Some(old) = order.pop_front() {
                    m.remove(&old);
                }
            }
        }
        Some(h)
    }

    /// A miner's RandomX: one machine per thread on a shared cache (light, 256 MB) or dataset (full, about 2 GB: some
    /// eight times faster). The cache and dataset are read only once made, as RandomX's own miners share them.
    pub struct Miner {
        flags: RandomXFlag,
        cache: RandomXCache,
        dataset: Option<randomx_rs::RandomXDataset>,
    }

    // SAFETY: RandomX's cache and dataset are read-only once initialised; RandomX's documentation and its miners
    // (xmrig, monerod) share one between many machines on many threads. Each machine stays on the thread that made it.
    unsafe impl Send for Miner {}
    unsafe impl Sync for Miner {}

    impl Miner {
        pub fn new(key: &Hash, full: bool) -> Option<Miner> {
            let mut flags = RandomXFlag::get_recommended_flags();
            let cache = RandomXCache::new(flags, key).ok()?;
            let dataset = if full {
                flags |= RandomXFlag::FLAG_FULL_MEM;
                Some(randomx_rs::RandomXDataset::new(RandomXFlag::FLAG_DEFAULT, cache.clone(), 0).ok()?)
            } else {
                None
            };
            Some(Miner { flags, cache, dataset })
        }

        /// A machine for the calling thread.
        pub fn machine(&self) -> Option<Machine> {
            let vm = match &self.dataset {
                Some(d) => RandomXVM::new(self.flags, None, Some(d.clone())),
                None => RandomXVM::new(self.flags, Some(self.cache.clone()), None),
            };
            vm.ok().map(Machine)
        }
    }

    /// One thread's RandomX machine.
    pub struct Machine(RandomXVM);

    impl Machine {
        pub fn hash(&self, input: &[u8]) -> Option<[u8; 32]> {
            self.0.calculate_hash(input).ok().and_then(|h| h.try_into().ok())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::TESTNET;

    fn pay() -> Payout {
        let mut p = [7u8; 21];
        p[0] = TESTNET.p2pkh_version;
        p
    }

    /// A stamp in `lane` on `prev`, mined to `bits` (an easy target).
    pub(crate) fn mined(net: &Net, lane: Lane, prev: &Hash256, bits: u32, key: &Hash, extra: u8) -> Stamp {
        let mut body = body_head(net, lane, &pay());
        body.extend_from_slice(&[extra, 0, 0, 0]);
        let root = sha256d(&body);
        for nonce in 0.. {
            let h = header(0x2000_0000, prev, &root, 1_700_000_000, bits, nonce);
            if meets(&work_hash(lane, &h, key).unwrap(), bits) {
                return Stamp { lane, header: h, body };
            }
        }
        unreachable!()
    }

    #[test]
    fn a_stamp_reads_back_and_its_form_is_checked() {
        let bits = pow::bits_from_target(U256::MAX.div_u64(16));
        let s = mined(&TESTNET, Lane::Sha256d, &Hash256([3; 32]), bits, &[0; 32], 1);
        assert_eq!(s.form(&TESTNET), Ok(()));
        let mut e = Vec::new();
        s.encode(&mut e);
        assert_eq!(Stamp::decode(&e), Some(s.clone()));
        assert_eq!(s.prev(), Hash256([3; 32]));
        assert_eq!(s.payout(), pay());
        assert!(meets(&s.hash(&[0; 32]).unwrap(), bits));
        // Another network's, another lane's, a changed body, a body too long.
        assert_eq!(s.form(&crate::params::MAINNET), Err("stamp: not this network's"));
        assert_eq!(Stamp { lane: Lane::Scrypt, ..s.clone() }.form(&TESTNET), Err("stamp: the body names another lane"));
        let mut b = s.clone();
        b.body[BODY_FIXED] ^= 1;
        assert_eq!(b.form(&TESTNET), Err("stamp: the header's root isn't the body's"));
        let mut long = s.clone();
        long.body.extend_from_slice(&[0; EXTRANONCE_MAX]);
        assert_eq!(long.form(&TESTNET), Err("stamp: the body's length"));
        assert_eq!(Stamp::decode(&e[..e.len() - 5]), None);
    }

    #[test]
    fn each_lane_hashes_as_its_coin_does() {
        // Litecoin's genesis header: scrypt as Litecoin, sha256d as Bitcoin reads it.
        let root = Hash256::from_hex("97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9").unwrap();
        let h = header(1, &Hash256::ZERO, &root, 1317972665, 0x1e0ffff0, 2084524493);
        assert_eq!(sha256d(&h).to_hex(), "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2", "the header is laid out as Bitcoin's");
        let s = work_hash(Lane::Scrypt, &h, &[0; 32]).unwrap();
        assert!(meets(&s, 0x1e0ffff0), "Litecoin's genesis meets its own target under scrypt");
        assert_eq!(work_hash(Lane::Sha256d, &h, &[0; 32]).unwrap(), sha256d(&h));
        // RandomX: the same input under two keys, two hashes; the same key, the same hash (from the memo too).
        let a = work_hash(Lane::RandomX, &h, &[1; 32]).unwrap();
        assert_eq!(work_hash(Lane::RandomX, &h, &[1; 32]).unwrap(), a);
        assert_ne!(work_hash(Lane::RandomX, &h, &[2; 32]).unwrap(), a);
        // A miner's machine agrees with the checker.
        let m = rx::Miner::new(&[1; 32], false).unwrap();
        assert_eq!(m.machine().unwrap().hash(&h).unwrap(), a.0);
    }

    #[test]
    fn retarget_follows_the_count_within_the_clamp() {
        let net = TESTNET;
        let b = start_bits(&net, Lane::Sha256d);
        let t = |bits: u32| pow::target_from_bits(bits).unwrap();
        let want = params::STAMPS_PER_EPOCH;
        let clamp = params::STAMP_RETARGET_CLAMP;
        // As many as wanted: no change (to compact rounding).
        assert_eq!(retarget(&net, Lane::Sha256d, b, want), b);
        // Twice as many: half the target.
        let half = retarget(&net, Lane::Sha256d, b, want * 2);
        assert_eq!(half, pow::bits_from_target(t(b).div_u64(2)));
        // Far too many: the clamp.
        assert_eq!(retarget(&net, Lane::Sha256d, b, want * 100), pow::bits_from_target(t(b).div_u64(clamp)));
        // Too few or none: easier, but never past the lane's start.
        assert_eq!(retarget(&net, Lane::Sha256d, b, 0), b);
        let hard = pow::bits_from_target(t(b).div_u64(64));
        assert_eq!(retarget(&net, Lane::Sha256d, hard, 0), pow::bits_from_target(t(hard).mul_u64(clamp).unwrap()));
        assert_eq!(retarget(&net, Lane::Sha256d, hard, want / 2), pow::bits_from_target(t(hard).mul_u64(2).unwrap()));
        // Start points: SHA-256 hardest, RandomX easiest; a local chain starts all at 2^10.
        assert!(hashes_for(start_bits(&net, Lane::Sha256d)) > hashes_for(start_bits(&net, Lane::Scrypt)));
        assert!(hashes_for(start_bits(&net, Lane::Scrypt)) > hashes_for(start_bits(&net, Lane::RandomX)));
        let local = Net { block_seconds: 5, ..TESTNET };
        assert!((hashes_for(start_bits(&local, Lane::Sha256d)) - 1024.0).abs() < 2.0);
    }

    #[test]
    fn the_randomx_key_is_an_epoch_back() {
        let e = params::EPOCH_BLOCKS;
        assert_eq!(rx_key_height(1), 0);
        assert_eq!(rx_key_height(e * 2 - 1), 0);
        assert_eq!(rx_key_height(e * 2), e);
        assert_eq!(rx_key_height(e * 3 + 99), e * 2);
    }
}
