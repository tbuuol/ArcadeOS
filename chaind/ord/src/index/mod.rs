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
use chaind_core::kv::{Env, RwTxn};
use crate::inscriptions::inscription_id::Txid;
use chaind_core::sink::BlockSource;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use store::Store;
pub use updater::{Heights, BTC_TESTNET4, LTC_MAINNET, LTC_TESTNET, REGTEST};

/// Bestaetigungen, die ein Block auf ltcmain hat, bevor der Ord-Index ihn eintraegt (ohne Rueckweg, Nutzer 2026-12-06)
pub const LAG: u32 = 6;

/// So viele Bloecke behaelt der txid-Zwischenspeicher (eine Seite Inscriptions liest bis zu 100)
const TXID_BLOCKS: usize = 256;

pub struct OrdSink {
  heights: Heights,
  /// Runen-Index (ord --index-runes) mit den Regeln dieses Netzes
  runes: Option<Network>,
  /// Sat-Index (ord --index-sats, Schritt 7): Sat-Ranges je Ausgang ab Genesis; nur beim Anlegen waehlbar
  sats: bool,
  db: OnceLock<(Env, Store)>,
  /// Bestaetigungen vor dem Eintragen (BlockSink::lag): ltcmain `LAG`, die Tests 0
  lag: u32,
  /// Die Rohbloecke der aktiven Kette: die Verweise (Hoehe, Position) werden beim Abfragen zu txids (Nutzer
  /// 2026-12-07 "pointers only"); `txids`: die txids der zuletzt gelesenen Bloecke
  blocks: OnceLock<Box<dyn BlockSource + Send + Sync>>,
  txids: Mutex<HashMap<u32, Arc<Vec<Txid>>>>,
}

impl OrdSink {
  /// Nur Inscriptions (ord ohne --index-runes)
  pub fn new(heights: Heights) -> OrdSink {
    OrdSink { heights, runes: None, sats: false, db: OnceLock::new(), lag: 0, blocks: OnceLock::new(), txids: Mutex::default() }
  }

  /// Inscriptions und Runen (ord --index-runes)
  pub fn with_runes(heights: Heights, network: Network) -> OrdSink {
    OrdSink { heights, runes: Some(network), sats: false, db: OnceLock::new(), lag: 0, blocks: OnceLock::new(), txids: Mutex::default() }
  }

  pub fn has_rune_index(&self) -> bool {
    self.runes.is_some()
  }

  /// Dazu der Sat-Index (ord --index-sats)
  pub fn with_sats(mut self) -> OrdSink {
    self.sats = true;
    self
  }

  /// Erst Bloecke mit so vielen Bestaetigungen eintragen (ohne Rueckweg)
  pub fn with_lag(mut self, lag: u32) -> OrdSink {
    self.lag = lag;
    self
  }

  /// Woher die Abfragen die Rohbloecke lesen (einmal beim Start)
  pub fn set_blocks(&self, blocks: Box<dyn BlockSource + Send + Sync>) {
    let _ = self.blocks.set(blocks);
  }

  /// Die txid der Tx an (Hoehe, Position) aus dem Rohblock. Der Ord-Index haelt nur Bloecke mit `lag` Bestaetigungen,
  /// die tauscht kein Reorg aus (ein tieferer haelt ihn an), darum darf der Zwischenspeicher nach Hoehe gehen.
  pub fn txid_at(&self, height: u32, pos: u32) -> Result<Txid, String> {
    let cached = self.txids.lock().map_err(|_| "ord: txid-Speicher vergiftet")?.get(&height).cloned();
    let txids = match cached {
      Some(t) => t,
      None => {
        let block = if height == 0 {
          // ord liest Block 0 mit, chaind beginnt bei 1
          crate::sat::with_coin(self.heights.coin, updater::genesis_block)
        } else {
          self.blocks.get().ok_or("ord: keine Rohbloecke")?.block(height).ok_or_else(|| format!("ord: Block {height} fehlt"))?
        };
        let t = Arc::new(block.txs.iter().map(|tx| tx.txid.0).collect::<Vec<Txid>>());
        let mut m = self.txids.lock().map_err(|_| "ord: txid-Speicher vergiftet")?;
        if m.len() >= TXID_BLOCKS {
          m.clear();
        }
        m.insert(height, t.clone());
        t
      }
    };
    txids.get(pos as usize).copied().ok_or_else(|| format!("ord: Block {height} hat keine Tx {pos}"))
  }

  /// Das Netz der Sats dieser Kette (Heights::coin): die RPC rechnet damit (rpc::call)
  pub fn coin(&self) -> crate::sat::Coin {
    self.heights.coin
  }

  pub fn has_sat_index(&self) -> bool {
    self.sats
  }

  pub fn db(&self) -> Result<&(Env, Store), String> {
    self.db.get().ok_or_else(|| "ord: Tabellen nicht offen".to_string())
  }

  /// Der eigene Ord-Index (Schritt 4 des Index-Neubaus, eigene DB ord.rocks): einen Block mit eigenen Betraegen
  /// eintragen (updater::index_block_own), dazu die erreichte Hoehe und die Kennung des Blocks
  pub fn connect_own(&self, w: &mut RwTxn, block: &Block, height: u32, id: [u8; 32], lookup: updater::Lookup) -> Result<(), String> {
    let (_, store) = self.db()?;
    updater::index_block_own(store, w, self.heights, self.sats, self.runes, block, height, lookup)?;
    store.put_raw(w, &entry::key::done(), &height.to_be_bytes())?;
    store.put_raw(w, DONE_ID, &id)
  }

  /// Die Kennung des zuletzt eingetragenen Blocks (eigener Ord-Index; None = keiner oder der Sink im Index-Durchgang)
  pub fn done_id(&self, r: &chaind_core::kv::RoTxn) -> Result<Option<[u8; 32]>, String> {
    let (_, store) = self.db()?;
    Ok(store.get(r, DONE_ID)?.and_then(|v| v.try_into().ok()))
  }
}

/// Schluessel der Kennung zu `done` (eigener Ord-Index); die Vorsilbe `x` hat sonst keine Art
const DONE_ID: &[u8] = b"xdone-id";

impl BlockSink for OrdSink {
  fn name(&self) -> &'static str {
    "ord"
  }

  fn open(&self, env: &Env, w: &mut RwTxn) -> Result<(), String> {
    let s = Store::open(env, w)?;
    // ord: index_sats wird beim Anlegen festgelegt (Statistik IndexSats) und laesst sich spaeter nicht aendern
    let fresh = s.is_empty(w)?;
    let index_sats_key = entry::key::statistic(entry::Statistic::IndexSats);
    if fresh {
      s.put_raw(w, &index_sats_key, &u64::from(self.sats).to_be_bytes())?;
    } else {
      let stored = s.get(w, &index_sats_key)?.map(|v| v.as_slice() == 1u64.to_be_bytes()).unwrap_or(false);
      if stored != self.sats {
        return Err(format!(
          "ord: der Index wurde {} Sat-Index angelegt; Umschalten braucht einen Neuaufbau",
          if stored { "mit" } else { "ohne" }
        ));
      }
    }
    if fresh && self.sats {
      // ord liest Block 0 mit, chaind beginnt bei Block 1
      updater::index_genesis(&s, w, self.heights)?;
    }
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
    updater::index_block(store, w, self.heights, self.sats, self.runes, block, height, spent)?;
    store.put_raw(w, &entry::key::done(), &height.to_be_bytes())?;
    Ok(())
  }

  /// Ohne Rueckweg: ein Sink mit Abstand bekommt keinen Block zurueck (der Index haelt vorher laut an); ohne Abstand
  /// (Tests) ist jede Reorg in den Ord-Index ein Fehler
  fn disconnect(&self, _w: &mut RwTxn, height: u32) -> Result<(), String> {
    Err(format!("ord: Block {height} soll zurueckgenommen werden; der Ord-Index hat keinen Rueckweg und braucht einen Neuaufbau"))
  }

  fn lag(&self) -> u32 {
    self.lag
  }

  fn buffer_begin(&self) {
    if let Ok((_, store)) = self.db() {
      store.buffer_begin();
    }
  }

  fn buffered(&self) -> u64 {
    self.db().map_or(0, |(_, store)| store.buffered())
  }

  fn buffer_flush(&self, w: &mut RwTxn) -> Result<(), String> {
    self.db()?.1.buffer_flush(w)
  }

  fn buffer_drop(&self) {
    if let Ok((_, store)) = self.db() {
      store.buffer_drop();
    }
  }

  fn done(&self, r: &chaind_core::kv::RoTxn) -> Result<u32, String> {
    let (_, store) = self.db()?;
    Ok(store.get(r, &entry::key::done())?.map(|v| u32::from_be_bytes(v.as_slice().try_into().unwrap_or_default())).unwrap_or(0))
  }
}

/// tBTC (2026-12-11): ein frischer Sat-Index von Bitcoin testnet4 legt Block 0 mit Bitcoin's Sats an
#[cfg(test)]
mod testnet4 {
  use super::*;

  #[test]
  fn a_fresh_sat_index_gives_the_genesis_coinbase_the_first_50_btc() {
    let dir = std::env::temp_dir().join(format!("chaind-ord-testnet4-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ord = OrdSink::with_runes(BTC_TESTNET4, Network::Testnet4).with_sats().with_lag(LAG);
    assert_eq!(ord.coin(), crate::sat::Coin::Bitcoin);
    let env = Env::open(&dir).unwrap();
    let mut w = env.write_txn().unwrap();
    ord.open(&env, &mut w).unwrap();
    w.commit().unwrap();
    let coinbase = crate::sat::with_coin(ord.coin(), updater::genesis_block).txs[0].txid.0;
    let list = ord.list(entry::OutPoint { txid: coinbase, vout: 0 }, true).unwrap();
    assert_eq!(list, Some(vec![(0, 50 * crate::sat::COIN_VALUE)]));
    // Block 0 is Bitcoin's: its coinbase is testnet4's, not Litecoin's
    assert_ne!(coinbase, updater::genesis_block().txs[0].txid.0);
    let _ = std::fs::remove_dir_all(&dir);
  }
}
