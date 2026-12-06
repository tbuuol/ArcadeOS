//! Der Ordinals-Index im ltcmain-Index von chaind (Schritt 2: Inscriptions ohne Sat-Index), als BlockSink in derselben
//! LMDB-Umgebung und Schreib-Transaktion wie der Index (wie chaind-omni).

pub mod entry;
pub mod query;
pub mod store;
pub mod updater;

#[cfg(test)]
mod tests;

use arcade_chain::Block;
use chaind_core::mempool::Coin;
use chaind_core::sink::BlockSink;
use heed::{Env, RwTxn};
use std::sync::OnceLock;
use store::Store;
pub use updater::{Heights, LTC_MAINNET, REGTEST};

/// so tief kann der Index zuruecknehmen (chaind-ltc UNDO_KEEP); aelterer Rueckweg wird vergessen
pub const UNDO_KEEP: u32 = 300;

pub struct OrdSink {
  heights: Heights,
  db: OnceLock<(Env, Store)>,
}

impl OrdSink {
  pub fn new(heights: Heights) -> OrdSink {
    OrdSink { heights, db: OnceLock::new() }
  }

  pub fn db(&self) -> Result<&(Env, Store), String> {
    self.db.get().ok_or_else(|| "ord: Tabellen nicht offen".to_string())
  }
}

impl BlockSink for OrdSink {
  fn name(&self) -> &'static str {
    "ord"
  }

  fn open(&self, env: &Env, w: &mut RwTxn) -> Result<(), String> {
    let s = Store::open(env, w)?;
    let _ = self.db.set((env.clone(), s));
    Ok(())
  }

  fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
    let (_, store) = self.db()?;
    let values: Vec<Vec<u64>> = spent.iter().map(|c| c.iter().map(|c| c.value).collect()).collect();
    updater::index_block(store, w, self.heights, block, height, &values)?;
    if height > UNDO_KEEP {
      store.forget_block(w, height - UNDO_KEEP)?;
    }
    Ok(())
  }

  fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
    let (_, store) = self.db()?;
    store.undo_block(w, height)
  }
}
