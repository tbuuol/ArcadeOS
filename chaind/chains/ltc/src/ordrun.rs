//! The Ordinals index on its own (step 4 of the index rebuild, user 2026-12-11): its own database (`<dir>/ord.rocks`)
//! and thread, LAG blocks behind the coin index and the txindex. It reads the raw blocks itself and keeps the values of
//! the outputs itself (sat ranges, or its `w` entries; as ord keeps OUTPOINT_TO_UTXO_ENTRY); the script and height of a
//! spent coin it needs only for a rune's commitment, and asks the txindex for them (as ord asks getrawtransaction).
//! The protocols (LTC-20, .ltc, .litemap) follow in the same thread and database, right after each block.
//! No undo (user 2026-12-06): a reorg deeper than LAG stops it loudly; deleting ord.rocks rebuilds Ord alone.

use crate::index::Index;
use crate::txindex::TxIndex;
use arcade_chain::{Block, Hash256};
use chaind_core::kv::Env;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_core::ChainView;
use chaind_ord::index::OrdSink;
use chaind_protocols::sink::ProtocolsSink;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Blocks per write transaction, and at most this long, and at most this much in the sat buffer
const PIECE: u32 = 20_000;
const PIECE_TIME: Duration = Duration::from_secs(10);
const BUFFER_MAX: u64 = 1 << 30;

/// Open Ord's own database and hand it to the sinks (before their RPC is used)
pub fn open(view: &ChainView, ord: &OrdSink, proto: Option<&ProtocolsSink>) -> Result<(), String> {
    let path = view.dir.join("ord.rocks");
    std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let env = Env::open(&path).map_err(|e| e.to_string())?;
    let mut w = env.write_txn().map_err(|e| e.to_string())?;
    ord.open(&env, &mut w)?;
    if let Some(p) = proto {
        p.open(&env, &mut w)?;
    }
    w.commit().map_err(|e| e.to_string())
}

struct ViewBlocks<'a>(&'a ChainView);

impl BlockSource for ViewBlocks<'_> {
    fn block(&self, height: u32) -> Option<Block> {
        Block::parse_with(&self.0.block(height)?, &self.0.params.format).ok()
    }
}

/// The thread
pub fn run(view: ChainView, ord: Arc<OrdSink>, proto: Option<Arc<ProtocolsSink>>, idx: Arc<Index>, tx: Arc<TxIndex>) {
    let say = |s: &str| chaind_core::log::log(&view.chain, &format!("ord: {s}"));
    let blocks = ViewBlocks(&view);
    // script and height of a spent output, for a rune's commitment: through the txindex
    let lookup = |txid: &[u8; 32], vout: u32| -> Result<Option<(Vec<u8>, u32)>, String> {
        let found = tx.find(&Hash256(*txid), &|h| blocks.block(h))?;
        Ok(found.and_then(|(h, _, t)| t.outputs.get(vout as usize).map(|o| (o.script_pubkey.clone(), h))))
    };
    let Ok((env, _)) = ord.db().map(|(e, s)| (e.clone(), s)) else { return };
    let done_now = || -> Result<(u32, Option<[u8; 32]>), String> {
        let r = env.read_txn().map_err(|e| e.to_string())?;
        Ok((ord.done(&r)?, ord.done_id(&r)?))
    };
    say(&format!("starts at block {}", done_now().map(|d| d.0).unwrap_or(0)));
    let (mut last_say, t_all) = (Instant::now(), Instant::now());
    let again = |e: String| {
        view.index_error("ord", Some(e.clone()));
        say(&format!("{e}; again in a minute"));
        view.wait_for_blocks(Duration::from_secs(60));
    };
    while !view.stopping() {
        let (done, id) = match done_now() {
            Ok(d) => d,
            Err(e) => {
                again(e);
                continue;
            }
        };
        view.index_at("ord", done, ord.lag());
        // no undo: a block it holds that is not the best chain's any more stops it
        if done > 0 && id.is_some() && view.id_at(done).map(|x| x.0) != id {
            again(format!("block {done} is not on the best chain any more; Ord has no undo: delete ord.rocks to rebuild Ord alone"));
            continue;
        }
        // the protocols catch up from Ord's movement log (a fresh table, after a reset)
        if let Some(p) = &proto {
            let step = || -> Result<bool, String> {
                let mut w = env.write_txn().map_err(|e| e.to_string())?;
                let more = p.pending_work(&mut w, &blocks, done)?;
                w.commit().map_err(|e| e.to_string())?;
                Ok(more)
            };
            match step() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    again(format!("protocols: {e}"));
                    continue;
                }
            }
        }
        let target = idx.indexed().min(tx.done().0).saturating_sub(ord.lag());
        if done >= target {
            view.index_error("ord", None);
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        let t0 = Instant::now();
        let bulk = target - done > PIECE;
        let piece = || -> Result<(u32, usize), String> {
            let mut w = env.write_txn().map_err(|e| e.to_string())?;
            if bulk {
                ord.buffer_begin();
            }
            let (mut h, mut n) = (done, 0usize);
            while h < target && h - done < PIECE && t0.elapsed() < PIECE_TIME && ord.buffered() < BUFFER_MAX && !view.stopping() {
                let next = h + 1;
                let (Some(id), Some(raw)) = (view.id_at(next), view.block(next)) else { break };
                let b = Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {next} does not parse: {e}"))?;
                ord.connect_own(&mut w, &b, next, id.0, &lookup).map_err(|e| format!("block {next}: {e}"))?;
                if let Some(p) = &proto {
                    p.connect(&mut w, &b, next, &[]).map_err(|e| format!("block {next}: {e}"))?;
                }
                n += b.txs.len();
                h = next;
            }
            ord.buffer_flush(&mut w)?;
            if h > done {
                w.commit().map_err(|e| e.to_string())?;
            }
            Ok((h, n))
        };
        let result = piece();
        if result.is_err() {
            ord.buffer_drop();
        }
        match result {
            Ok((top, _)) if top == done => view.wait_for_blocks(Duration::from_secs(2)),
            Ok((top, n)) => {
                view.index_at("ord", top, ord.lag());
                view.index_error("ord", None);
                if last_say.elapsed() > Duration::from_secs(60) || top == target && top - done > 1000 {
                    say(&format!("block {top} of {target}: {n} transactions in {:.1} s, {:.0} s since start, {} MB on disk", t0.elapsed().as_secs_f32(), t_all.elapsed().as_secs_f32(), env.size_on_disk() >> 20));
                    last_say = Instant::now();
                }
            }
            Err(e) => again(format!("stopped at block {}: {e}", done + 1)),
        }
    }
    say("stopped");
}
