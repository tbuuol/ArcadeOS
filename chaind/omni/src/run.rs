//! The Omni index on its own (step 3 of the index rebuild, user 2026-12-11): its own database (`<dir>/omni.rocks`) and
//! thread, behind the coin index. It reads only the Omni list the coin index writes (chaind_omni::list: every
//! transaction that could be Omni, with the script and value of each input) and the block headers (time, id): it never
//! looks up a coin and never reads a block. A reorg it takes back with its own undo; the cases where Omni Core reads
//! everything again (freeze types) it reads the list again. To rebuild Omni alone: delete omni.rocks.

use crate::list::OmniList;
use crate::state::{Listed, OmniSink};
use chaind_core::kv::Env;
use chaind_core::sink::{BlockSink, IndexReader};
use chaind_core::ChainView;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Blocks per write transaction, and at most this long
const PIECE: u32 = 20_000;
const PIECE_TIME: Duration = Duration::from_secs(10);
/// While catching up (more than a piece behind): Omni's tables in memory for the write transaction, if they take at
/// most this much (Store::hold); its reads then ask the disk no more
const HOLD_MAX: u64 = 512 << 20;
/// The coin index keeps the ids of its last UNDO_KEEP (300) blocks: its id is compared only this close to its height
const RECENT: u32 = 1000;

/// Open Omni's own database and hand it to the sink (before its RPC is used)
pub fn open(view: &ChainView, omni: &OmniSink) -> Result<(), String> {
    let path = view.dir.join("omni.rocks");
    std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let env = Env::open(&path).map_err(|e| e.to_string())?;
    let mut w = env.write_txn().map_err(|e| e.to_string())?;
    omni.open(&env, &mut w)?;
    w.commit().map_err(|e| e.to_string())
}

/// Block `h` as the Omni index takes it: the candidates from the list, time and id from the headers. The list and the
/// coin index's own id of the block are read in one transaction; None while the headers are on another branch than
/// the coin index (a reorg under way: again later).
fn listed(view: &ChainView, idx: &dyn IndexReader, list: &OmniList, h: u32) -> Result<Option<Listed>, String> {
    Ok(listed_range(view, idx, list, h, h, h)?.pop())
}

/// Blocks `from..=to` as `listed`, the list read in one pass and one transaction; ends early at the first block whose
/// headers are on another branch than the coin index. `tip`: the coin index's height (its ids are compared near it).
fn listed_range(view: &ChainView, idx: &dyn IndexReader, list: &OmniList, from: u32, to: u32, tip: u32) -> Result<Vec<Listed>, String> {
    let r = idx.env().read_txn().map_err(|e| e.to_string())?;
    let mut entries = list.range(&r, from, to)?;
    let mut out = Vec::with_capacity((to + 1 - from) as usize);
    for h in from..=to {
        let (Some(id), Some(head)) = (view.id_at(h), view.header(h)) else { break };
        if h + RECENT > tip && idx.id_in(&r, h).is_some_and(|o| o != id.0) {
            break;
        }
        let mut txs = Vec::new();
        for (pos, raw, coins) in entries.remove(&h).unwrap_or_default() {
            let tx = arcade_chain::Tx::parse_with(&raw, &view.params.format).map_err(|e| format!("omni list: block {h}/{pos} does not parse: {e}"))?;
            txs.push((pos as usize, tx, coins));
        }
        out.push(Listed { time: head.time, id, txs });
    }
    Ok(out)
}

/// The thread: follows the coin index (`idx.indexed()`), never ahead of it
pub fn run(view: ChainView, omni: Arc<OmniSink>, list: Arc<OmniList>, idx: Arc<dyn IndexReader>) {
    let say = |s: &str| chaind_core::log::log(&view.chain, &format!("omni: {s}"));
    let (start, _) = omni.done();
    say(&format!("starts at block {start}"));
    let mut last_say = Instant::now();
    let t_all = Instant::now();
    let again = |e: String| {
        view.index_error("omni", Some(e.clone()));
        say(&format!("{e}; again in a minute"));
        view.wait_for_blocks(Duration::from_secs(60));
    };
    while !view.stopping() {
        let Ok(env) = omni.env() else { return };
        let (done, id) = omni.done();
        view.index_at("omni", done, 0);
        // a reorg: the block it holds last is not the best chain's any more; one block back with its own undo
        if done > 0 && id.is_some() && view.id_at(done).map(|x| x.0) != id {
            let step = || -> Result<(), String> {
                let mut w = env.write_txn().map_err(|e| e.to_string())?;
                omni.disconnect(&mut w, done)?;
                omni.set_done(&mut w, done - 1, view.id_at(done - 1).map(|x| x.0))?;
                w.commit().map_err(|e| e.to_string())
            };
            match step() {
                Ok(()) => say(&format!("block {done} is not on the best chain: taken back")),
                Err(e) => again(format!("cannot take block {done} back: {e}")),
            }
            continue;
        }
        // a full read again (Omni Core's rewind after a freeze type in a reorg): from the list, in pieces
        if omni.reparse_pending().unwrap_or(false) {
            let step = || -> Result<bool, String> {
                let mut w = env.write_txn().map_err(|e| e.to_string())?;
                let more = omni.reparse_listed(&mut w, done, &|h| listed(&view, &*idx, &list, h)?.ok_or_else(|| format!("block {h}: the headers are on another branch")))?;
                w.commit().map_err(|e| e.to_string())?;
                Ok(more)
            };
            match step() {
                Ok(true) => {}
                Ok(false) => say("read again from the list"),
                Err(e) => again(format!("reading again: {e}")),
            }
            continue;
        }
        let target = idx.indexed();
        if done >= target {
            view.index_error("omni", None);
            view.wait_for_blocks(Duration::from_secs(2));
            continue;
        }
        let t0 = Instant::now();
        let piece = || -> Result<(u32, usize), String> {
            let mut w = env.write_txn().map_err(|e| e.to_string())?;
            if target - done > PIECE {
                omni.hold(&mut w, HOLD_MAX)?;
            }
            let (mut h, mut n, mut last) = (done + 1, 0usize, None);
            for l in listed_range(&view, &*idx, &list, done + 1, target.min(done + PIECE), target)? {
                if t0.elapsed() >= PIECE_TIME || view.stopping() {
                    break;
                }
                n += l.txs.len();
                omni.connect_listed(&mut w, h, &l)?;
                last = Some(l.id.0);
                h += 1;
            }
            let top = h - 1;
            if top > done {
                omni.set_done(&mut w, top, last)?;
                w.commit().map_err(|e| e.to_string())?;
            }
            Ok((top, n))
        };
        match piece() {
            Ok((top, _)) if top == done => view.wait_for_blocks(Duration::from_secs(2)),
            Ok((top, n)) => {
                view.index_at("omni", top, 0);
                view.index_error("omni", None);
                if last_say.elapsed() > Duration::from_secs(60) || top == target && top - done > 1000 {
                    say(&format!("block {top} of {target}: {n} candidates in {:.1} s, {:.0} s since start, {} MB on disk", t0.elapsed().as_secs_f32(), t_all.elapsed().as_secs_f32(), env.size_on_disk() >> 20));
                    last_say = Instant::now();
                }
            }
            Err(e) => again(format!("stopped at block {}: {e}", done + 1)),
        }
    }
    say("stopped");
}
