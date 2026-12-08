//! Atomic swaps (plan step S3): who spent a watched coin. A small extra index in the index pass (chaind_core::sink),
//! on the testnets only (ltctest, btctest).
//!
//!   watch set   owners (33 bytes, as `owner::owner_of`), in memory and in `<chain dir>/swapwatch.json` (hex list)
//!   spent       outpoint (36: txid | vout u32 BE)  -> spending txid (32) | height u32 BE
//!               "h" | height u32 BE (5)            -> the outpoints written at that height (n x 36), to take them back
//!
//! Only coins of watched owners are stored, so a rebuild does not make the table grow. Swaps are new: no history is
//! needed, the sink attaches to an index that already holds blocks (`catches_up`) and records from then on.

use crate::index::UNDO_KEEP;
use crate::owner::{owner_of, Owner};
use arcade_chain::{Block, Hash256};
use chaind_core::mempool::Coin;
use heed::types::Bytes;
use heed::{Database, RwTxn};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const TABLE: &str = "spent";
const FILE: &str = "swapwatch.json";

pub struct SwapWatch {
    file: PathBuf,
    watch: Mutex<HashSet<Owner>>,
    db: OnceLock<(heed::Env, Database<Bytes, Bytes>)>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn height_key(h: u32) -> [u8; 5] {
    let mut k = [b'h'; 5];
    k[1..].copy_from_slice(&h.to_be_bytes());
    k
}

impl SwapWatch {
    /// The watch set of the chain in `dir` (read from its swapwatch.json, empty without one)
    pub fn new(dir: &std::path::Path) -> Result<SwapWatch, String> {
        let file = dir.join(FILE);
        let mut watch = HashSet::new();
        match std::fs::read(&file) {
            Ok(b) => {
                let v: serde_json::Value = serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", file.display()))?;
                for s in v.as_array().ok_or_else(|| format!("{}: not a list", file.display()))? {
                    let o = s.as_str().and_then(unhex).and_then(|b| Owner::try_from(b.as_slice()).ok());
                    watch.insert(o.ok_or_else(|| format!("{}: not an owner: {s}", file.display()))?);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", file.display())),
        }
        Ok(SwapWatch { file, watch: Mutex::new(watch), db: OnceLock::new() })
    }

    fn save(&self, set: &HashSet<Owner>) -> Result<(), String> {
        let mut l: Vec<String> = set.iter().map(|o| hex(o)).collect();
        l.sort();
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&l).unwrap()).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.file).map_err(|e| format!("{}: {e}", self.file.display()))
    }

    /// Watch an owner (true = it is watched now, also if it was before); persisted
    pub fn watch(&self, o: Owner) -> Result<(), String> {
        let mut s = self.watch.lock().unwrap();
        if s.insert(o) {
            if let Err(e) = self.save(&s) {
                s.remove(&o);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Stop watching an owner; what was recorded for it stays
    pub fn unwatch(&self, o: &Owner) -> Result<(), String> {
        let mut s = self.watch.lock().unwrap();
        if s.remove(o) {
            if let Err(e) = self.save(&s) {
                s.insert(*o);
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn is_watched(&self, o: &Owner) -> bool {
        self.watch.lock().unwrap().contains(o)
    }

    /// The confirmed spender of an outpoint: (spending txid, height)
    pub fn spender(&self, op: &[u8; 36]) -> Option<(Hash256, u32)> {
        let (env, db) = self.db.get()?;
        let r = env.read_txn().ok()?;
        let v = db.get(&r, &op[..]).ok()??;
        Some((Hash256(v.get(..32)?.try_into().ok()?), u32::from_be_bytes(v.get(32..36)?.try_into().ok()?)))
    }

    fn table(&self) -> Result<&Database<Bytes, Bytes>, String> {
        self.db.get().map(|(_, d)| d).ok_or_else(|| "not open".to_string())
    }

    /// How many records the table holds (outpoints and height lists): for tests
    #[cfg(test)]
    pub fn len(&self) -> u64 {
        let (env, db) = self.db.get().unwrap();
        db.len(&env.read_txn().unwrap()).unwrap()
    }
}

impl chaind_core::sink::BlockSink for SwapWatch {
    fn name(&self) -> &'static str {
        TABLE
    }

    fn open(&self, env: &heed::Env, w: &mut RwTxn) -> Result<(), String> {
        let db = env.create_database::<Bytes, Bytes>(w, Some(TABLE)).map_err(|e| e.to_string())?;
        let _ = self.db.set((env.clone(), db));
        Ok(())
    }

    fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
        let db = *self.table()?;
        if height > UNDO_KEEP {
            // a reorg never reaches below the index's undo: that height's list is no longer needed
            db.delete(w, &height_key(height - UNDO_KEEP)[..]).map_err(|e| e.to_string())?;
        }
        let watch = self.watch.lock().unwrap();
        if watch.is_empty() {
            return Ok(());
        }
        let mut written: Vec<u8> = Vec::new();
        for (tx, coins) in block.txs.iter().zip(spent) {
            for (i, c) in tx.inputs.iter().zip(coins) {
                if !owner_of(&c.script).is_some_and(|o| watch.contains(&o)) {
                    continue;
                }
                let op = chaind_core::mempool::outkey(&i.prevout.txid, i.prevout.vout);
                let mut v = [0u8; 36];
                v[..32].copy_from_slice(&tx.txid.0);
                v[32..].copy_from_slice(&height.to_be_bytes());
                db.put(w, &op[..], &v[..]).map_err(|e| e.to_string())?;
                written.extend_from_slice(&op[..]);
            }
        }
        if !written.is_empty() {
            db.put(w, &height_key(height)[..], &written).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let db = *self.table()?;
        let k = height_key(height);
        let Some(list) = db.get(w, &k[..]).map_err(|e| e.to_string())?.map(<[u8]>::to_vec) else { return Ok(()) };
        for op in list.chunks_exact(36) {
            db.delete(w, op).map_err(|e| e.to_string())?;
        }
        db.delete(w, &k[..]).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn catches_up(&self) -> bool {
        true
    }
}

