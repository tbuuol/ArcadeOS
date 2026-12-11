//! The BlockSink: after the Ordinals sink in the same write transaction, with the same lag; its own done height and
//! its own catch-up from the movement log (fresh table, reset, or a sink attached to an indexed chain).

use crate::engine::{log_of, process_block};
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

pub struct ProtocolsSink {
  cfg: Config,
  ord: Arc<OrdSink>,
  table: &'static str,
  db: OnceLock<(Env, Db)>,
  /// a dormant sink does nothing (tests: attach a fresh sink to an indexed chain)
  active: AtomicBool,
}

impl ProtocolsSink {
  /// Register it AFTER `ord` (its movement log of a block must be written first)
  pub fn new(cfg: Config, ord: Arc<OrdSink>) -> ProtocolsSink {
    ProtocolsSink { cfg, ord, table: "protocols", db: OnceLock::new(), active: AtomicBool::new(true) }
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
    let (_, db) = self.db()?;
    let (_, ord) = self.ord.db()?;
    if h >= self.cfg.start {
      let moves = log_of(ord, w, h)?;
      let owned;
      let block = match (block, moves.is_empty()) {
        (_, true) => None,
        (Some(b), false) => Some(b),
        (None, false) => {
          owned = blocks.and_then(|s| s.block(h)).ok_or_else(|| format!("protocols: block {h} not readable"))?;
          Some(&owned)
        }
      };
      process_block(db, ord, w, &self.cfg, block, h, &moves)?;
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
    let mut done = match self.stored_done(w)? {
      Some(d) => d,
      None => {
        // fresh: nothing below the start height
        let d = target.min(self.cfg.start.saturating_sub(1));
        self.set_done(w, d)?;
        d
      }
    };
    if done < self.cfg.start.saturating_sub(1) && done < target {
      done = target.min(self.cfg.start.saturating_sub(1));
      self.set_done(w, done)?;
    }
    let end = target.min(done.saturating_add(CHUNK));
    for h in done + 1..=end {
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
