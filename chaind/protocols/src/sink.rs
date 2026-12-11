//! The BlockSink: after the Ordinals sink in the same write transaction, with the same lag; its own done height and
//! its own catch-up from the movement log (fresh table, reset, or a sink attached to an indexed chain).

use crate::engine::{log_of, process_block, Extra};
use crate::prog::{evm_height, BlockInfo, Prog};
use crate::store::{Db, DONE, R};
use crate::Config;
use arcade_chain::Block;
use chaind_core::mempool::Coin;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_ord::index::OrdSink;
use chaind_core::kv::{Env, RoTxn, RwTxn};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// Blocks per catch-up step (one write transaction each)
pub const CHUNK: u32 = 1000;
/// Blocks per step with the EVM: its commit comes before the table's, so after a crash in between it is at most this
/// far ahead, within what it can take back (brc20-prog MAX_REORG_HISTORY_SIZE = 10)
pub const PROG_CHUNK: u32 = 10;

pub struct ProtocolsSink {
  cfg: Config,
  ord: Arc<OrdSink>,
  table: &'static str,
  db: OnceLock<(Env, Db)>,
  /// BRC2.0's EVM (Bitcoin; set once at the start)
  prog: OnceLock<Arc<dyn Prog>>,
  /// a dormant sink does nothing (tests: attach a fresh sink to an indexed chain)
  active: AtomicBool,
}

impl ProtocolsSink {
  /// Register it AFTER `ord` (its movement log of a block must be written first)
  pub fn new(cfg: Config, ord: Arc<OrdSink>) -> ProtocolsSink {
    ProtocolsSink { cfg, ord, table: "protocols", db: OnceLock::new(), prog: OnceLock::new(), active: AtomicBool::new(true) }
  }

  /// Another table name (tests run two of them side by side)
  pub fn with_table(mut self, table: &'static str) -> ProtocolsSink {
    self.table = table;
    self
  }

  /// Start dormant: nothing is processed until `activate`
  pub fn dormant(self) -> ProtocolsSink {
    self.active.store(false, Ordering::SeqCst);
    self
  }

  pub fn activate(&self) {
    self.active.store(true, Ordering::SeqCst);
  }

  pub fn config(&self) -> &Config {
    &self.cfg
  }

  /// BRC2.0 (Bitcoin): the EVM the protocols drive; before the first block
  pub fn set_prog(&self, p: Arc<dyn Prog>) {
    let _ = self.prog.set(p);
  }

  pub fn prog(&self) -> Option<&Arc<dyn Prog>> {
    self.prog.get()
  }

  /// The EVM back to the state after block `done` (drops blocks of the RAM layer, or of a write that never reached
  /// the disk); before blocks above `done` are run again. Nothing without an EVM.
  pub fn prog_rewind(&self, done: Option<u32>) -> R<()> {
    let Some(p) = self.prog.get() else { return Ok(()) };
    // nothing processed yet: the engine's genesis and the blocks below the start (OPI mines them empty)
    let want = done.map_or(u64::from(self.cfg.start), evm_height);
    let mut latest = p.latest()?;
    if latest > want {
      // the RAM layer's blocks were never committed (up to Ord's LAG, more than the EVM's reorg history of 10):
      // dropped; what is still above is a commit the table never got (a crash in between, at most PROG_CHUNK)
      p.discard()?;
      latest = p.latest()?;
    }
    if latest > want {
      p.reorg(want)?;
    } else if latest < want {
      return Err(format!(
        "protocols: the EVM is at block {latest}, the protocols need {want}; delete brc20prog and reset the protocols to rebuild both"
      ));
    }
    Ok(())
  }

  /// At the start (before any block): a fresh EVM (deleted brc20prog) next to a filled table cannot match it; the
  /// table is cleared and replays from the movement log with the EVM. True when it was cleared.
  pub fn prog_fresh_check(&self, w: &mut RwTxn) -> R<bool> {
    let Some(p) = self.prog.get() else { return Ok(false) };
    if p.latest()? != 0 || self.stored_done(w)?.is_none() {
      return Ok(false);
    }
    let (_, db) = self.db()?;
    db.clear(w)?;
    Ok(true)
  }

  /// Blocks per write transaction (with the EVM: PROG_CHUNK)
  pub fn chunk(&self) -> u32 {
    if self.prog.get().is_some() {
      PROG_CHUNK
    } else {
      CHUNK
    }
  }

  /// The EVM to the table's done height as `r` sees it (before blocks above it run: a piece, a new RAM layer)
  pub fn prog_to_table(&self, r: &RoTxn) -> R<()> {
    if self.prog.get().is_none() || !self.active.load(Ordering::SeqCst) {
      return Ok(());
    }
    self.prog_rewind(self.stored_done(r)?)
  }

  /// Write the EVM's state (before the protocols' write transaction is committed: after a crash in between the EVM is
  /// ahead and `prog_rewind` takes it back)
  pub fn prog_commit(&self) -> R<()> {
    match self.prog.get() {
      Some(p) => p.commit(),
      None => Ok(()),
    }
  }

  /// Time and hash of block `h` for the EVM (block 0: the genesis block, chaind keeps blocks from 1)
  fn info(&self, h: u32, block: Option<&Block>) -> R<BlockInfo> {
    let owned;
    let b = match block {
      Some(b) => b,
      None if h == 0 => {
        owned = chaind_ord::sat::with_coin(self.ord.coin(), chaind_ord::index::updater::genesis_block);
        &owned
      }
      None => return Err(format!("protocols: block {h} needed for the EVM")),
    };
    let id = if h == 0 { b.header.hash() } else { b.id };
    let time = u64::from(b.header.time);
    if time == 0 {
      return Err(format!("protocols: block {h} has time 0 (OPI stops there)"));
    }
    Ok(BlockInfo { height: h, time, hash: chaind_ord::inscriptions::inscription_id::txid_hex(&id.0) })
  }

  pub fn ord(&self) -> &Arc<OrdSink> {
    &self.ord
  }

  pub fn db(&self) -> R<&(Env, Db)> {
    self.db.get().ok_or_else(|| "protocols: table not open".to_string())
  }

  /// Read with the table and a read transaction
  pub fn read<T>(&self, f: impl FnOnce(&RoTxn, &Db) -> R<T>) -> R<T> {
    let (_, db) = self.db()?;
    // the same picture as Ord's queries: disk + Ord's RAM layer (the protocols' rows of those blocks are in it too)
    let r = self.ord.read_txn()?;
    f(&r, db)
  }

  /// The last block processed; None = nothing yet (fresh table)
  pub fn stored_done(&self, r: &RoTxn) -> R<Option<u32>> {
    let (_, db) = self.db()?;
    Ok(db.get(r, DONE)?.and_then(|v| v.as_slice().try_into().ok()).map(u32::from_be_bytes))
  }

  /// The tip the queries answer for: the last processed block, if it is at or above the start height
  pub fn tip(&self) -> R<Option<u32>> {
    self.read(|r, _| Ok(self.stored_done(r)?.filter(|&d| d >= self.cfg.start)))
  }

  /// Drop the whole table (not ord's); the next catch-up replays from the start height
  pub fn reset(&self) -> R<()> {
    let (env, db) = self.db()?;
    let mut w = env.write_txn().map_err(|e| e.to_string())?;
    db.clear(&mut w)?;
    w.commit().map_err(|e| e.to_string())
  }

  fn set_done(&self, w: &mut RwTxn, h: u32) -> R<()> {
    let (_, db) = self.db()?;
    db.put(w, DONE, &h.to_be_bytes())
  }

  fn ord_done(&self, r: &RoTxn) -> R<u32> {
    self.ord.done(r)
  }

  /// One block from the movement log; the raw block is only read when the log has entries
  fn process(&self, w: &mut RwTxn, h: u32, block: Option<&Block>, blocks: Option<&dyn BlockSource>) -> R<()> {
    crate::with_chain(self.cfg.chain, || self.process_(w, h, block, blocks))
  }

  fn process_(&self, w: &mut RwTxn, h: u32, block: Option<&Block>, blocks: Option<&dyn BlockSource>) -> R<()> {
    let (_, db) = self.db()?;
    let (_, ord) = self.ord.db()?;
    if h >= self.cfg.start {
      let moves = log_of(ord, w, h)?;
      let prog = self.prog.get().map(|p| p.as_ref());
      let owned;
      // the raw block when the log has entries, and for the EVM every block (its time and hash; not block 0)
      let block = match (block, moves.is_empty() && (prog.is_none() || h == 0)) {
        (_, true) => None,
        (Some(b), false) => Some(b),
        (None, false) => {
          owned = blocks.and_then(|s| s.block(h)).ok_or_else(|| format!("protocols: block {h} not readable"))?;
          Some(&owned)
        }
      };
      let info = match prog {
        Some(_) => Some(self.info(h, block)?),
        None => None,
      };
      // ord's parents (Bitcoin): blocks LAG deep are settled (cached by Ord); nearer ones are read as they are now
      let ord_sink = &self.ord;
      let txid_at = move |ph: u32, pos: u32| -> R<String> {
        let t = if ph + ord_sink.lag() > h { ord_sink.txid_fresh(ph, pos)? } else { ord_sink.txid_at(ph, pos)? };
        Ok(chaind_ord::inscriptions::inscription_id::txid_hex(&t))
      };
      let extra = Extra { prog, info, txid_at: Some(&txid_at) };
      process_block(db, ord, w, &self.cfg, block, h, &moves, &extra)?;
    }
    self.set_done(w, h)
  }
}

impl BlockSink for ProtocolsSink {
  fn name(&self) -> &'static str {
    self.table
  }

  fn open(&self, env: &Env, w: &mut RwTxn) -> R<()> {
    let db = Db::open(env, w, self.table)?;
    let _ = self.db.set((env.clone(), db));
    Ok(())
  }

  fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, _spent: &[Vec<Coin>]) -> R<()> {
    if !self.active.load(Ordering::SeqCst) {
      return Ok(());
    }
    match self.stored_done(w)? {
      Some(d) if height <= d => Ok(()),
      Some(d) if height == d + 1 => self.process(w, height, Some(block), None),
      // fresh: blocks below the start need nothing
      None if height < self.cfg.start => self.set_done(w, height),
      None if height == self.cfg.start => self.process(w, height, Some(block), None),
      // a gap (fresh table after a reset, a sink attached late): the catch-up (pending_work) processes it from the
      // movement log before the index takes new blocks
      _ => Ok(()),
    }
  }

  fn disconnect(&self, _w: &mut RwTxn, height: u32) -> R<()> {
    if !self.active.load(Ordering::SeqCst) {
      return Ok(());
    }
    Err(format!("protocols: block {height} should be taken back; there is no undo (reset and replay instead)"))
  }

  fn pending_work(&self, w: &mut RwTxn, blocks: &dyn BlockSource, _indexed: u32) -> R<bool> {
    if !self.active.load(Ordering::SeqCst) {
      return Ok(false);
    }
    let target = self.ord_done(w)?;
    let stored = self.stored_done(w)?;
    // the next block to process; start 0 (Bitcoin testnet4): block 0 itself
    let mut next = match stored {
      Some(d) => d + 1,
      None if self.cfg.start == 0 => 0,
      None => {
        // fresh: nothing below the start height
        let d = target.min(self.cfg.start - 1);
        self.set_done(w, d)?;
        d + 1
      }
    };
    if self.cfg.start > 0 && next < self.cfg.start && next <= target {
      let d = target.min(self.cfg.start - 1);
      self.set_done(w, d)?;
      next = d + 1;
    }
    if next > target {
      return Ok(false);
    }
    // the EVM to where the table is (a layer of Ord's may have run blocks above it)
    self.prog_rewind(stored)?;
    let end = target.min(next.saturating_add(self.chunk() - 1));
    for h in next..=end {
      self.process(w, h, None, Some(blocks))?;
    }
    Ok(end < target)
  }

  fn lag(&self) -> u32 {
    self.ord.lag()
  }

  fn done(&self, r: &RoTxn) -> R<u32> {
    // fresh or dormant: as far as ord (the catch-up does the rest), so the index does not feed it every block again
    if !self.active.load(Ordering::SeqCst) {
      return self.ord_done(r);
    }
    match self.stored_done(r)? {
      Some(d) => Ok(d),
      None => self.ord_done(r),
    }
  }

  fn catches_up(&self) -> bool {
    true
  }
}
