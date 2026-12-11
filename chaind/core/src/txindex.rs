//! The transaction index, as Core's `txindex=1`: where every transaction of the chain lies, and nothing else.
//!
//! Its own RocksDB database beside the coin index (`<chain dir>/txindex.rocks`), with its own height: it can be moved
//! aside and made again without the coin index noticing. Its own thread reads the raw blocks and follows the coin
//! index, never ahead of it and never holding it up.
//!
//!   tx    the first 8 bytes of the txid | height u32 BE | position in the block u32 BE -> nothing
//!   meta  "done" -> the highest block it holds; "done_id" -> that block's id
//!
//! The txid is cut to 8 bytes: what a key promises is checked in the block it points to (which is read anyway to get
//! the transaction), so a key shared by two transactions costs one more read, never a wrong answer. A key left by a
//! block a reorg took away is the same: the block now at that height does not hold the transaction.

use arcade_chain::{Block, Hash256, Tx};
use crate::kv::{Env, Table};
use crate::ChainView;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// keys per commit while it catches up
const PIECE: usize = 4_000_000;
/// the longest a commit waits for more keys
const PIECE_TIME: Duration = Duration::from_secs(30);

pub struct TxIndex {
    env: Env,
    tx: Table,
    meta: Table,
}

fn key(txid: &Hash256, height: u32, pos: u32) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&txid.0[..8]);
    k[8..12].copy_from_slice(&height.to_be_bytes());
    k[12..].copy_from_slice(&pos.to_be_bytes());
    k
}

impl TxIndex {
    pub fn open(dir: &Path) -> Result<TxIndex, String> {
        let path = dir.join("txindex.rocks");
        std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let env = Env::open(&path).map_err(|e| e.to_string())?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        let tx = env.create_table(&mut w, "tx").map_err(|e| e.to_string())?;
        let meta = env.create_table(&mut w, "meta").map_err(|e| e.to_string())?;
        w.commit().map_err(|e| e.to_string())?;
        Ok(TxIndex { env, tx, meta })
    }

    /// The highest block it holds, and that block's id
    pub fn done(&self) -> (u32, Option<[u8; 32]>) {
        let Ok(r) = self.env.read_txn() else { return (0, None) };
        let h = self.meta.get(&r, b"done").ok().flatten().and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0);
        let id = self.meta.get(&r, b"done_id").ok().flatten().and_then(|v| v.try_into().ok());
        (h, id)
    }

    /// The blocks `from..` as one commit: their transactions' keys, sorted, and the new height. `blocks` are in height
    /// order and follow on the height it holds.
    pub fn add(&self, from: u32, blocks: &[Block]) -> Result<(), String> {
        let e = |x: crate::kv::Error| x.to_string();
        let mut keys: Vec<([u8; 16], Option<Box<[u8]>>)> = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            let h = from + i as u32;
            keys.extend(b.txs.iter().enumerate().map(|(p, t)| (key(&t.txid, h, p as u32), Some(Box::<[u8]>::from(&[][..])))));
        }
        keys.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let Some(last) = blocks.last() else { return Ok(()) };
        let mut w = self.env.write_txn().map_err(e)?;
        w.append(self.tx, keys.into_iter()).map_err(e)?;
        self.meta.put(&mut w, b"done", &(from + blocks.len() as u32 - 1).to_be_bytes()).map_err(e)?;
        self.meta.put(&mut w, b"done_id", &last.id.0).map_err(e)?;
        w.commit().map_err(e)
    }

    /// Back to a height (a reorg): the blocks above it come again. Their keys stay; a lookup checks the block.
    fn back_to(&self, h: u32, id: Option<Hash256>) -> Result<(), String> {
        let e = |x: crate::kv::Error| x.to_string();
        let mut w = self.env.write_txn().map_err(e)?;
        self.meta.put(&mut w, b"done", &h.to_be_bytes()).map_err(e)?;
        match id {
            Some(id) => self.meta.put(&mut w, b"done_id", &id.0).map_err(e)?,
            None => self.meta.delete(&mut w, b"done_id").map_err(e)?,
        }
        w.commit().map_err(e)
    }

    /// Where a transaction lies: (height, position, the transaction), checked in the block `block` gives for the height
    /// (the best chain's). None: not in the chain up to the height it holds.
    pub fn find(&self, txid: &Hash256, block: &dyn Fn(u32) -> Option<Block>) -> Result<Option<(u32, u32, Tx)>, String> {
        let r = self.env.read_txn().map_err(|e| e.to_string())?;
        let found: Vec<Vec<u8>> = self.tx.prefix_iter(&r, &txid.0[..8]).map_err(|e| e.to_string())?.map(|x| x.map(|(k, _)| k)).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        drop(r);
        for k in found {
            let h = u32::from_be_bytes(k[8..12].try_into().unwrap());
            let p = u32::from_be_bytes(k[12..16].try_into().unwrap());
            let Some(b) = block(h) else { continue };
            if let Some(t) = b.txs.into_iter().nth(p as usize) {
                if t.txid == *txid {
                    return Ok(Some((h, p, t)));
                }
            }
        }
        Ok(None)
    }

    /// How much it takes on disk (status)
    pub fn disk_bytes(&self) -> u64 {
        self.env.size_on_disk()
    }
}

/// getrawtransaction <txid> [height]: from the mempool, else from the block at `height` of the active chain, else
/// (no height) where the txindex says, checked in that block: {"hex", "height": h | null}
pub fn getrawtransaction(view: &ChainView, tx: Option<&TxIndex>, p: &[Value]) -> Result<Value, crate::module::RpcError> {
    let txid = p.first().and_then(Value::as_str).and_then(|s| arcade_chain::Hash256::from_hex(s).ok()).ok_or((-8, "txid (hex) [height]".to_string()))?;
    let height = match p.get(1) {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().and_then(|h| u32::try_from(h).ok()).ok_or((-8, "height: a block height".to_string()))?),
    };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    if let Some(t) = view.mempool.lock().unwrap().txs.get(&txid) {
        return Ok(json!({"hex": hex(&t.tx.raw), "height": null}));
    }
    let v = view;
    let Some(h) = height else {
        let tx = tx.ok_or_else(|| (-5, format!("No such mempool transaction {} (a confirmed one needs its block height)", txid.to_hex())))?;
        let block = |h: u32| v.block(h).and_then(|raw| arcade_chain::Block::parse_with(&raw, &v.params.format).ok());
        return match tx.find(&txid, &block).map_err(|e| (-1, e))? {
            Some((h, _, t)) => Ok(json!({"hex": hex(&t.raw), "height": h})),
            None => Err((-5, format!("No such mempool or blockchain transaction {} (the txindex is at block {})", txid.to_hex(), tx.done().0))),
        };
    };
    let not_found = || (-5, format!("No such mempool transaction {} nor in that block", txid.to_hex()));
    let b = v.block(h).and_then(|raw| arcade_chain::Block::parse_with(&raw, &v.params.format).ok()).ok_or_else(|| (-5, format!("Block {h} is not on disk")))?;
    let t = b.txs.iter().find(|t| t.txid == txid).ok_or_else(not_found)?;
    Ok(json!({"hex": hex(&t.raw), "height": h}))
}

/// The thread: follows the coin index (`indexed`), never ahead of it. `back`: the blocks it makes again after a
/// reorg (as many as the chain module's coin index keeps for one).
pub fn run(view: ChainView, tx: Arc<TxIndex>, back: u32, indexed: impl Fn() -> u32) {
    let say = |s: &str| crate::log::log(&view.chain, &format!("txindex: {s}"));
    let parse = |h: u32| -> Result<Block, String> {
        let raw = view.block(h).ok_or_else(|| format!("block {h} is not on disk"))?;
        Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {h} does not parse: {e}"))
    };
    let (start, _) = tx.done();
    say(&format!("starts at block {start}"));
    let mut last_say = Instant::now();
    let t_all = Instant::now();
    while !view.stopping() {
        let (done, id) = tx.done();
        view.index_at("txindex", done, 0);
        // a reorg: the block it holds last is not the best chain's any more
        if done > 0 && id.is_some() && view.id_at(done).map(|x| x.0) != id {
            let to = done.saturating_sub(back);
            say(&format!("block {done} is not on the best chain: back to {to}"));
            if let Err(e) = tx.back_to(to, view.id_at(to)) {
                view.index_error("txindex", Some(format!("cannot go back: {e}")));
                say(&format!("cannot go back: {e}; again in a minute"));
                view.wait_for_blocks(Duration::from_secs(60));
            }
            continue;
        }
        let target = indexed();
        if done >= target {
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        let t0 = Instant::now();
        let (mut blocks, mut n) = (Vec::new(), 0);
        let mut h = done + 1;
        while h <= target && n < PIECE && t0.elapsed() < PIECE_TIME && !view.stopping() {
            match parse(h) {
                Ok(b) => {
                    n += b.txs.len();
                    blocks.push(b);
                }
                Err(e) => {
                    view.index_error("txindex", Some(e.clone()));
                    say(&format!("{e}; again in a minute"));
                    break;
                }
            }
            h += 1;
        }
        if blocks.is_empty() {
            view.wait_for_blocks(Duration::from_secs(60));
            continue;
        }
        let top = done + blocks.len() as u32;
        // the last block must still be the best chain's when it is written (a reorg while reading)
        if view.id_at(top).map(|x| x.0) != blocks.last().map(|b| b.id.0) {
            continue;
        }
        if let Err(e) = tx.add(done + 1, &blocks) {
            view.index_error("txindex", Some(format!("stopped at block {}: {e}", done + 1)));
            say(&format!("stopped at block {}: {e}; again in a minute", done + 1));
            view.wait_for_blocks(Duration::from_secs(60));
            continue;
        }
        view.index_at("txindex", top, 0);
        view.index_error("txindex", None);
        if last_say.elapsed() > Duration::from_secs(60) || top == target && top - done > 1000 {
            say(&format!("block {top} of {target}: {n} transactions in {:.1} s, {:.0} s since start, {} MB on disk", t0.elapsed().as_secs_f32(), t_all.elapsed().as_secs_f32(), tx.disk_bytes() >> 20));
            last_say = Instant::now();
        }
    }
    say("stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: u8, txs: Vec<Tx>) -> Block {
        Block { id: Hash256([id; 32]), header: arcade_chain::Header::parse(&[0u8; 80]), auxpow: None, txs, sig: None, extra: Vec::new() }
    }

    fn tx(salt: u32) -> Tx {
        let mut v = 1i32.to_le_bytes().to_vec();
        v.push(1);
        v.extend([0u8; 32]);
        v.extend(0xffff_ffffu32.to_le_bytes());
        v.push(4);
        v.extend(salt.to_le_bytes());
        v.extend(0xffff_ffffu32.to_le_bytes());
        v.push(1);
        v.extend(50u64.to_le_bytes());
        v.push(1);
        v.push(0x51);
        v.extend(0u32.to_le_bytes());
        Tx::parse(&v).unwrap()
    }

    #[test]
    fn finds_every_transaction_and_checks_the_block() {
        let d = std::env::temp_dir().join(format!("chaind-txindex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let t = TxIndex::open(&d).unwrap();
        let chain: Vec<Block> = (1..=5u32).map(|h| block(h as u8, (0..h).map(|i| tx(h * 100 + i)).collect())).collect();
        t.add(1, &chain[..2]).unwrap();
        t.add(3, &chain[2..]).unwrap();
        assert_eq!(t.done(), (5, Some([5u8; 32])));
        let at = |h: u32| chain.get(h as usize - 1).cloned();
        for (i, b) in chain.iter().enumerate() {
            for (p, x) in b.txs.iter().enumerate() {
                let (h, pos, got) = t.find(&x.txid, &at).unwrap().unwrap();
                assert_eq!((h, pos, got.txid), (i as u32 + 1, p as u32, x.txid));
            }
        }
        assert!(t.find(&tx(999).txid, &at).unwrap().is_none());
        // a reorg replaced block 5: its old transactions are not found, though their keys are still there
        let gone = chain[4].txs[0].txid;
        let other = |h: u32| if h == 5 { Some(block(9, vec![tx(7)])) } else { at(h) };
        assert!(t.find(&gone, &other).unwrap().is_none());
        // two transactions whose txids share the first 8 bytes: both found
        let mut twin = chain[0].txs[0].clone();
        twin.txid.0[31] ^= 1;
        let with_twin = |h: u32| if h == 6 { Some(block(6, vec![tx(1), twin.clone()])) } else { at(h) };
        t.add(6, &[block(6, vec![tx(1), twin.clone()])]).unwrap();
        assert_eq!(t.find(&twin.txid, &with_twin).unwrap().unwrap().0, 6);
        assert_eq!(t.find(&chain[0].txs[0].txid, &with_twin).unwrap().unwrap().0, 1);
        t.back_to(3, Some(Hash256([3; 32]))).unwrap();
        assert_eq!(t.done(), (3, Some([3u8; 32])));
        drop(t);
        let _ = std::fs::remove_dir_all(&d);
    }
}
