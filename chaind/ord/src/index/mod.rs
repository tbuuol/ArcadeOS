//! Der Ordinals-Index im ltcmain-Index von chaind: Inscriptions (Schritt 2) und Runen (Schritt 5b), ohne Sat-Index,
//! als BlockSink in derselben LMDB-Umgebung und Schreib-Transaktion wie der Index (wie chaind-omni).

pub mod entry;
pub mod lot;
pub mod query;
pub mod rune_entry;
pub mod rune_updater;
pub mod store;
pub mod updater;

#[cfg(test)]
mod tests;

use crate::runes::Network;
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
  /// Runen-Index (ord --index-runes) mit den Regeln dieses Netzes
  runes: Option<Network>,
  db: OnceLock<(Env, Store)>,
}

impl OrdSink {
  /// Nur Inscriptions (ord ohne --index-runes)
  pub fn new(heights: Heights) -> OrdSink {
    OrdSink { heights, runes: None, db: OnceLock::new() }
  }

  /// Inscriptions und Runen (ord --index-runes)
  pub fn with_runes(heights: Heights, network: Network) -> OrdSink {
    OrdSink { heights, runes: Some(network), db: OnceLock::new() }
  }

  pub fn has_rune_index(&self) -> bool {
    self.runes.is_some()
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
    // ord index.rs: beim Anlegen des Index mit --index-runes auf Mainnet die Genesis-Rune (Hoehe 0, kein Rueckweg noetig:
    // so tief wird nie zurueckgenommen)
    if self.runes == Some(Network::Bitcoin) && s.get(w, &entry::key::statistic(entry::Statistic::Runes))?.is_none() {
      let mut b = s.batch(w, 0);
      rune_updater::genesis_rune(&mut b)?;
    }
    let _ = self.db.set((env.clone(), s));
    Ok(())
  }

  fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
    let (_, store) = self.db()?;
    updater::index_block(store, w, self.heights, self.runes, block, height, spent)?;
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
