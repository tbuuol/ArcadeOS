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
        // BRC2.0: a fresh EVM (brc20prog deleted) next to a filled table: the table replays with it
        if p.prog_fresh_check(&mut w)? {
            chaind_core::log::log(&view.chain, "protocols: the EVM is new, the table is cleared and replays from Ord's movement log");
        }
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
    // the RAM layer: for which (disk, top, id of top) it was built last, and when its time was last logged
    let (mut layer_of, mut last_layer_say) = (None::<(u32, u32, Option<[u8; 32]>)>, Instant::now() - Duration::from_secs(3600));
    // what the monitor sees: the layer's top (Ord answers up to it), else the disk as it is (no LAG excused: while
    // Ord or the protocols catch up the monitor shows how far behind it really is, user 2026-12-11)
    let report = |done: u32| match ord.layer_top() {
        Some(t) => view.index_at("ord", t.max(done), 0),
        None => view.index_at("ord", done, 0),
    };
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
        report(done);
        // no undo: a block it holds that is not the best chain's any more stops it
        if done > 0 && id.is_some() && view.id_at(done).map(|x| x.0) != id {
            ord.set_layer(None);
            again(format!("block {done} is not on the best chain any more; Ord has no undo: delete ord.rocks to rebuild Ord alone"));
            continue;
        }
        let top = idx.indexed().min(tx.done().0);
        let target = top.saturating_sub(ord.lag());
        // with BRC2.0's EVM (user 2026-12-11): while Ord is more than PROG_CHUNK blocks behind its target it runs alone
        // in big pieces (the EVM would hold it to PROG_CHUNK blocks per write); the protocols catch up from the
        // movement log afterwards, in PROG_CHUNK steps
        let ord_alone = proto.as_ref().is_some_and(|p| p.prog().is_some() && target > done + chaind_protocols::sink::PROG_CHUNK);
        // the protocols catch up from Ord's movement log (a fresh table, after a reset, after Ord ran alone)
        if let Some(p) = proto.as_ref().filter(|_| !ord_alone) {
            let step = || -> Result<bool, String> {
                let mut w = env.write_txn().map_err(|e| e.to_string())?;
                let more = p.pending_work(&mut w, &blocks, done)?;
                // rows of the protocols change on disk under the RAM layer: it is built again afterwards
                if w.bytes() > 0 {
                    // BRC2.0: the EVM's state before the table's (a crash in between: it is ahead, taken back at start)
                    p.prog_commit()?;
                    ord.set_layer(None);
                }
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
        if done >= target {
            // on disk at tip - LAG: the blocks above it into the RAM layer (user 2026-12-11: Ord up to the tip), built
            // again when the disk, the top or the chain under it changed
            let want = (done, top, view.id_at(top).map(|x| x.0));
            if layer_of != Some(want) || (top > done && ord.layer_top().is_none()) {
                let t0 = Instant::now();
                match build_layer(&view, &ord, proto.as_deref(), done, top, &lookup) {
                    // the chain moved while it was built: again in a moment (the old layer stays until then)
                    Ok(None) => {
                        view.wait_for_blocks(Duration::from_millis(500));
                        continue;
                    }
                    Ok(Some(n)) => {
                        layer_of = Some(want);
                        if n > 0 && (last_layer_say.elapsed() > Duration::from_secs(600) || t0.elapsed() > Duration::from_secs(2)) {
                            say(&format!("RAM layer: blocks {}..={top} ({n} transactions) in {:.2} s", done + 1, t0.elapsed().as_secs_f32()));
                            last_layer_say = Instant::now();
                        }
                    }
                    Err(e) => {
                        // without a layer the queries answer from the disk (tip - LAG), as before
                        ord.set_layer(None);
                        layer_of = None;
                        again(format!("RAM layer above block {done}: {e}"));
                        continue;
                    }
                }
            }
            report(done);
            view.index_error("ord", None);
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        let t0 = Instant::now();
        let bulk = target - done > PIECE;
        // with BRC2.0's EVM: pieces of at most PROG_CHUNK blocks (its commit comes first, see the sink)
        // (Ord alone: the protocols are left out of the piece, they catch up afterwards)
        let with_proto = proto.as_ref().filter(|_| !ord_alone);
        let piece_max = with_proto.map_or(PIECE, |p| p.chunk().min(PIECE));
        let piece = || -> Result<(u32, usize), String> {
            let mut w = env.write_txn().map_err(|e| e.to_string())?;
            if bulk {
                ord.buffer_begin();
            }
            let (mut h, mut n) = (done, 0usize);
            if let Some(p) = with_proto {
                // a RAM layer may have run blocks above the disk in the EVM
                p.prog_to_table(&w)?;
            }
            while h < target && h - done < piece_max && t0.elapsed() < PIECE_TIME && ord.buffered() < BUFFER_MAX && !view.stopping() {
                let next = h + 1;
                let (Some(id), Some(raw)) = (view.id_at(next), view.block(next)) else { break };
                let b = Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {next} does not parse: {e}"))?;
                ord.connect_own(&mut w, &b, next, id.0, &lookup).map_err(|e| format!("block {next}: {e}"))?;
                if let Some(p) = with_proto {
                    p.connect(&mut w, &b, next, &[]).map_err(|e| format!("block {next}: {e}"))?;
                }
                n += b.txs.len();
                h = next;
            }
            ord.buffer_flush(&mut w)?;
            if h > done {
                // the disk may go only as far as the RAM layer reaches (each of its keys holds the value of its top);
                // beyond it (more than LAG new blocks at once) the layer goes first and is built again afterwards
                if ord.layer_top().is_some_and(|t| h > t) {
                    ord.set_layer(None);
                }
                if let Some(p) = with_proto {
                    p.prog_commit()?;
                }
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
                report(top);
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

/// The RAM layer (user 2026-12-11: Ord up to the tip): blocks done+1 ..= top, entered with the same code as on disk
/// (Ord, then the protocols) into a write transaction that is never committed; it becomes Ord's layer. Nothing is
/// written, the disk stays at `done`. Returns the transactions it took in (0: no blocks above the disk, no layer), or
/// None when the chain moved while it was built (nothing changed, build it again).
fn build_layer(view: &ChainView, ord: &OrdSink, proto: Option<&ProtocolsSink>, done: u32, top: u32, lookup: chaind_ord::index::updater::Lookup) -> Result<Option<usize>, String> {
    if top <= done {
        ord.set_layer(None);
        return Ok(Some(0));
    }
    let (env, _) = ord.db()?;
    let mut w = env.write_txn().map_err(|e| e.to_string())?;
    if let Some(p) = proto {
        // BRC2.0: the EVM back to the disk (the old layer's blocks out of it; never committed)
        p.prog_to_table(&w)?;
    }
    let (mut ids, mut n) = (Vec::new(), 0usize);
    for h in done + 1..=top {
        let (Some(id), Some(raw)) = (view.id_at(h), view.block(h)) else { return Ok(None) };
        let b = Block::parse_with(&raw, &view.params.format).map_err(|e| format!("block {h} does not parse: {e}"))?;
        ord.connect_own(&mut w, &b, h, id.0, lookup).map_err(|e| format!("block {h}: {e}"))?;
        if let Some(p) = proto {
            p.connect(&mut w, &b, h, &[]).map_err(|e| format!("block {h}: {e}"))?;
        }
        ids.push(id.0);
        n += b.txs.len();
    }
    // the chain may have moved while it was built: a layer only of blocks that are still the best chain's
    if view.id_at(top).map(|x| x.0) != ids.last().copied() {
        return Ok(None);
    }
    let layer = w.into_layer().map_err(|e| e.to_string())?;
    ord.set_layer(Some(chaind_ord::index::OrdLayer { layer, settled: done, top, ids }));
    Ok(Some(n))
}
