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
  /// Sat-Index (ord --index-sats, Schritt 7): Sat-Ranges je Ausgang ab Genesis; nur beim Anlegen waehlbar
  sats: bool,
  db: OnceLock<(Env, Store)>,
  /// ord-metaprotocols (LTC-20, .ltc, .litemap; Schritt 6): eigene Engine, Tabellen `meta`/`meta_undo`
  meta: Option<Meta>,
}

impl OrdSink {
  /// Nur Inscriptions (ord ohne --index-runes)
  pub fn new(heights: Heights) -> OrdSink {
    OrdSink { heights, runes: None, sats: false, db: OnceLock::new(), meta: None }
  }

  /// Inscriptions und Runen (ord --index-runes)
  pub fn with_runes(heights: Heights, network: Network) -> OrdSink {
    OrdSink { heights, runes: Some(network), sats: false, db: OnceLock::new(), meta: None }
  }

  pub fn has_rune_index(&self) -> bool {
    self.runes.is_some()
  }

  /// Dazu der Sat-Index (ord --index-sats)
  pub fn with_sats(mut self) -> OrdSink {
    self.sats = true;
    self
  }

  pub fn has_sat_index(&self) -> bool {
    self.sats
  }

  pub fn db(&self) -> Result<&(Env, Store), String> {
    self.db.get().ok_or_else(|| "ord: Tabellen nicht offen".to_string())
  }

  /// Dazu ord-metaprotocols mit den Litecoin-Plugins (ltc20, ltc_names, litemaps) dieses Netzes und Profils
  pub fn with_meta(mut self, network: crate::meta::config::Network, profile: crate::meta::config::ProtocolProfile) -> Result<OrdSink, String> {
    let chain = crate::meta::config::Chain::Litecoin;
    let registry = crate::meta::plugins::Registry::with_profile(chain, network, &[], profile).map_err(|e| e.to_string())?;
    self.meta = Some(Meta { params: chain.params(network), registry, store: OnceLock::new() });
    Ok(self)
  }

  pub fn meta(&self) -> Option<&Meta> {
    self.meta.as_ref()
  }
}

/// ord-metaprotocols im Index: Kette/Netz, Plugins und die Tabelle `meta`
pub struct Meta {
  pub params: crate::meta::config::ChainParams,
  pub registry: crate::meta::plugins::Registry,
  store: OnceLock<Store>,
}

impl Meta {
  pub fn store(&self) -> Result<&Store, String> {
    self.store.get().ok_or_else(|| "meta: Tabellen nicht offen".to_string())
  }

  /// Indexer::run_session der Referenz: vor dem Einlesen die Aktivitaet in Runden zu 1000 nachtragen, bis sie
  /// vollstaendig ist (leerer Index: sofort; legt den Fortschritt an, ab dann schreibt jeder Block mit)
  fn backfill(&self, w: &mut RwTxn, store: &Store) -> Result<(), String> {
    let setup = self.registry.setup();
    {
      // Store::open der Referenz: die Index-Identitaet
      let mut b = store.batch(w, 0);
      crate::meta::routes::record_identity(&mut crate::meta::store::MetaBatch(&mut b))
        .map_err(|e| format!("meta: Identitaet: {e}"))?;
    }
    loop {
      // Rueckweg-Hoehe 0: es wird nur ohne Rueckweg geschrieben (Hilfstabellen)
      let mut b = store.batch(w, 0);
      let done = crate::meta::activity::backfill_activity_batch(
        &mut crate::meta::store::MetaBatch(&mut b),
        &setup,
        self.params,
        self.params.first_inscription(),
        1000,
      )
      .map_err(|e| format!("meta: Aktivitaet nachtragen: {e}"))?;
      if done {
        return Ok(());
      }
    }
  }

  /// Ein Block: ab der ersten Inscription-Hoehe (Wiedergabe-Untergrenze der Referenz) durch die Engine
  fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
    let store = self.store()?;
    if height >= self.params.first_inscription() {
      let mut b = store.batch(w, height);
      let mut kv = crate::meta::store::MetaBatch(&mut b);
      let empty = crate::meta::store::tip(&kv).map_err(|e| format!("meta: {e}"))?.is_none();
      if height == 1 && self.params.first_inscription() == 0 && empty {
        // chaind beginnt bei Block 1; die Referenz traegt bei Wiedergabe ab 0 den Genesis-Block ein (Regtest)
        crate::meta::indexer::apply_genesis(&mut kv, &self.registry, self.params).map_err(|e| format!("meta: Genesis: {e}"))?;
      }
      let wire_bytes = block.txs.iter().map(|tx| tx.raw.len() as u64).sum();
      crate::meta::indexer::apply_block(&mut kv, &self.registry, self.params, height, block, spent, wire_bytes)
        .map_err(|e| format!("meta: Hoehe {height}: {e}"))?;
    }
    if height > UNDO_KEEP {
      store.forget_block(w, height - UNDO_KEEP)?;
    }
    Ok(())
  }

  /// Store::rollback_tip: Aktivitaet, Block-Eintrag, Zaehler (ohne Rueckweg) und die Zustands-Zeilen (Rueckweg)
  fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
    let store = self.store()?;
    if height >= self.params.first_inscription() {
      let mut b = store.batch(w, height);
      let mut kv = crate::meta::store::MetaBatch(&mut b);
      crate::meta::store::rollback(&mut kv, height).map_err(|e| format!("meta: Hoehe {height}: {e}"))?;
      if height == 1 && self.params.first_inscription() == 0 {
        // der Genesis-Eintrag kam mit Block 1 (sein Zustand steht in dessen Rueckweg)
        crate::meta::store::rollback(&mut kv, 0).map_err(|e| format!("meta: Genesis: {e}"))?;
      }
    }
    store.undo_block(w, height)
  }
}

impl BlockSink for OrdSink {
  fn name(&self) -> &'static str {
    "ord"
  }

  fn open(&self, env: &Env, w: &mut RwTxn) -> Result<(), String> {
    let s = Store::open(env, w)?;
    // ord: index_sats wird beim Anlegen festgelegt (Statistik IndexSats) und laesst sich spaeter nicht aendern
    let fresh = s.len(w)? == 0;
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
    if let Some(meta) = &self.meta {
      let store = Store::open_named(env, w, "meta", "meta_undo")?;
      meta.backfill(w, &store)?;
      let _ = meta.store.set(store);
    }
    Ok(())
  }

  fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
    let (_, store) = self.db()?;
    updater::index_block(store, w, self.heights, self.sats, self.runes, block, height, spent)?;
    if height > UNDO_KEEP {
      store.forget_block(w, height - UNDO_KEEP)?;
    }
    if let Some(meta) = &self.meta {
      meta.connect(w, block, height, spent)?;
    }
    Ok(())
  }

  /// Plan Schritt 10.2: gesetzte Bloecke ohne Rueckweg, fuer ord- und meta-Tabellen
  fn set_settled(&self, height: u32) {
    if let Ok((_, store)) = self.db() {
      store.set_settled(height);
    }
    if let Some(Ok(store)) = self.meta.as_ref().map(|m| m.store()) {
      store.set_settled(height);
    }
  }

  fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
    let (_, store) = self.db()?;
    store.undo_block(w, height)?;
    if let Some(meta) = &self.meta {
      meta.disconnect(w, height)?;
    }
    Ok(())
  }
}
