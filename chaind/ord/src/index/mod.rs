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
use chaind_core::kv::{Env, Layer, RoTxn, RwTxn};
use crate::inscriptions::inscription_id::Txid;
use chaind_core::sink::BlockSource;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use store::Store;
pub use updater::{Heights, BTC_TESTNET4, LTC_MAINNET, LTC_TESTNET, REGTEST};

/// Bestaetigungen, die ein Block hat, bevor der Ord-Index ihn auf die Platte eintraegt (ohne Rueckweg, Nutzer 2026-12-06);
/// 21 seit 2026-12-11 (Nutzer: "reorg cap auf 21 Bloecke fuer ord", nach einem 10-Block-Reorg auf testnet4)
pub const LAG: u32 = 21;

/// Die Antwort, wenn eine Abfrage in einen Block der RAM-Schicht zeigt, den ein Reorg gerade ersetzt hat
pub const REORG: &str = "Ord folgt gerade einem Reorg, bitte nochmal fragen";

/// So viele Bloecke behaelt der txid-Zwischenspeicher (eine Seite Inscriptions liest bis zu 100)
const TXID_BLOCKS: usize = 256;

/// Ord bis zur Spitze (Nutzer 2026-12-11): auf der Platte steht Ord bei Spitze - LAG, ohne Rueckweg; die Bloecke
/// darueber traegt der Ord-Thread mit demselben Code in eine Schreib-Transaktion ein, die nie geschrieben wird
/// (kv::Layer). Abfragen lesen Platte + Schicht. Bei jedem neuen Block und jedem Reorg innerhalb der Schicht baut der
/// Thread sie neu; die Platte bleibt dabei unberuehrt.
pub struct OrdLayer {
  pub layer: Layer,
  /// die Hoehe auf der Platte, auf der die Schicht gebaut wurde
  pub settled: u32,
  /// ihr oberster Block
  pub top: u32,
  /// die Kennungen ihrer Bloecke settled+1 ..= top: Verweise in die Schicht gelten nur fuer genau diese Bloecke
  pub ids: Vec<[u8; 32]>,
}

thread_local! {
  /// Die Schicht, die ein Aufruf festhaelt (`OrdSink::pinned`): alle seine Lesezugriffe und Verweise sehen dieselbe;
  /// mit der Adresse des OrdSink, dem sie gehoert
  static PINNED: std::cell::RefCell<Option<(usize, Option<Arc<OrdLayer>>)>> = const { std::cell::RefCell::new(None) };
}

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
  /// Die letzten Bloecke ueber der Platte, nur im RAM (Nutzer 2026-12-11: Ord bis zur Spitze); None beim Aufholen
  layer: Mutex<Option<Arc<OrdLayer>>>,
}

impl OrdSink {
  /// Nur Inscriptions (ord ohne --index-runes)
  pub fn new(heights: Heights) -> OrdSink {
    OrdSink { heights, runes: None, sats: false, db: OnceLock::new(), lag: 0, blocks: OnceLock::new(), txids: Mutex::default(), layer: Mutex::default() }
  }

  /// Inscriptions und Runen (ord --index-runes)
  pub fn with_runes(heights: Heights, network: Network) -> OrdSink {
    OrdSink { heights, runes: Some(network), sats: false, db: OnceLock::new(), lag: 0, blocks: OnceLock::new(), txids: Mutex::default(), layer: Mutex::default() }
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

  /// Die txid der Tx an (Hoehe, Position) aus dem Rohblock. Auf der Platte haelt der Ord-Index nur Bloecke mit `lag`
  /// Bestaetigungen, die tauscht kein Reorg aus (ein tieferer haelt ihn an), darum darf der Zwischenspeicher dort nach
  /// Hoehe gehen. Ein Verweis in die RAM-Schicht gilt nur fuer deren Block: ist an der Hoehe inzwischen ein anderer
  /// (ein Reorg im selben Augenblick), lieber "nochmal" als eine falsche txid; diese Bloecke kommen in keinen Speicher.
  pub fn txid_at(&self, height: u32, pos: u32) -> Result<Txid, String> {
    if let Some(l) = self.layer().filter(|l| height > l.settled && height <= l.top) {
      let block = self.blocks.get().ok_or("ord: keine Rohbloecke")?.block(height).ok_or_else(|| format!("ord: Block {height} fehlt"))?;
      if block.id.0 != l.ids[(height - l.settled - 1) as usize] {
        return Err(format!("{REORG}: Block {height}"));
      }
      return block.txs.get(pos as usize).map(|tx| tx.txid.0).ok_or_else(|| format!("ord: Block {height} hat keine Tx {pos}"));
    }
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

  /// Die txid an (Hoehe, Position) aus dem Rohblock, wie die Kette jetzt ist: ohne Zwischenspeicher und ohne Blick auf
  /// die RAM-Schicht (fuer den Ord-Thread selbst, wenn er Bloecke ueber der Platte verarbeitet: die Protokolle lesen
  /// so ords Eltern aus den letzten Bloecken)
  pub fn txid_fresh(&self, height: u32, pos: u32) -> Result<Txid, String> {
    if height == 0 {
      return self.txid_at(0, pos);
    }
    let block = self.blocks.get().ok_or("ord: keine Rohbloecke")?.block(height).ok_or_else(|| format!("ord: Block {height} fehlt"))?;
    block.txs.get(pos as usize).map(|tx| tx.txid.0).ok_or_else(|| format!("ord: Block {height} hat keine Tx {pos}"))
  }

  /// Die neue Schicht ueber der Platte (None: keine, Abfragen lesen nur die Platte)
  pub fn set_layer(&self, layer: Option<OrdLayer>) {
    *self.layer.lock().unwrap_or_else(|e| e.into_inner()) = layer.map(Arc::new);
  }

  /// Die Schicht, mit der gelesen wird: die festgehaltene des laufenden Aufrufs, sonst die aktuelle
  pub fn layer(&self) -> Option<Arc<OrdLayer>> {
    let me = self as *const OrdSink as usize;
    if let Some(l) = PINNED.with(|p| p.borrow().as_ref().filter(|(at, _)| *at == me).map(|(_, l)| l.clone())) {
      return l;
    }
    self.layer.lock().unwrap_or_else(|e| e.into_inner()).clone()
  }

  /// Der oberste Block der aktuellen Schicht (None: keine)
  pub fn layer_top(&self) -> Option<u32> {
    self.layer.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|l| l.top)
  }

  /// `f` mit einer festen Schicht: was der Aufruf liest und an Verweisen aufloest, gehoert zu denselben Bloecken
  pub fn pinned<T>(&self, f: impl FnOnce() -> T) -> T {
    let me = self as *const OrdSink as usize;
    if PINNED.with(|p| p.borrow().as_ref().is_some_and(|(at, _)| *at == me)) {
      return f();
    }
    let l = self.layer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    struct Back(Option<(usize, Option<Arc<OrdLayer>>)>);
    impl Drop for Back {
      fn drop(&mut self) {
        PINNED.with(|p| *p.borrow_mut() = self.0.take());
      }
    }
    let _back = Back(PINNED.with(|p| p.replace(Some((me, l)))));
    f()
  }

  /// Eine Lese-Transaktion: Platte + Schicht (fuer die Abfragen; der Ord-Thread selbst liest die Platte allein)
  pub fn read_txn(&self) -> Result<RoTxn<'_>, String> {
    let (env, _) = self.db()?;
    match self.layer() {
      Some(l) => env.read_txn_with(&l.layer),
      None => env.read_txn(),
    }
    .map_err(|e| e.to_string())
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
