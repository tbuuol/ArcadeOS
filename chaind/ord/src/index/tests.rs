//! ord 0.29.1 src/index.rs Tests (Inscriptions), durch den echten chaind-ltc-Index (wie die Omni-Szenarien).
//! Der Testaufbau bildet ord's `index::testing::Context` und `mockcore` nach: broadcast_tx (TransactionTemplate:
//! Eingaenge als (Block, Tx, Ausgang, Witness), Ausgaenge zu gleichen Teilen nach Abzug der Gebuehr, optional OP_RETURN),
//! mine_blocks (Coinbase = Subsidy + Gebuehren der Mempool-Txs, Zeit = Hoehe), invalidate_tip.
//! Die Testfaelle sind Zeile fuer Zeile uebernommen; geaendert sind nur die Aufrufe (`context.index.x` / `context.core.x`
//! -> `context.x`, `compute_txid()` -> `txid.0`). Die reinen Sat-Index-Faelle (list_*/find_*/lost_sat_ranges/
//! lost_rare_sats) stehen in tests/sats.rs (Schritt 7). Nicht hier: ord-Interna ohne Gegenstueck (Schema,
//! height_limit, --no-index-inscriptions, Event-Kanaele), Adressen und Runes (eigene Schritte).
//! `Context::configurations()` ist wie bei ord: ohne und mit --index-sats.

mod rpc;
mod runes;
mod sats;
mod addresses;
mod lag;
mod mweb;
mod moves;

use super::entry::{unbound_outpoint, InscriptionEntry, OutPoint, SatPoint, Statistic};
use super::{Heights, OrdSink, REGTEST};
use super::rune_entry::RuneEntry;
use crate::runes::{Network, RuneId, Runestone};
use std::collections::HashMap;
use crate::inscriptions::test_support::{envelope, inscription};
use crate::inscriptions::{Inscription, InscriptionId};
use crate::sat::COIN_VALUE;
use crate::script::{self, opcodes, ScriptBuf, Witness};
use crate::{Charm, Sat};
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::module::Progress;
use chaind_core::ram::Pool;
use chaind_core::mempool::Mempool;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_core::store::ChainStore;
use chaind_core::ChainView;
use chaind_ltc::Index;
use std::cell::RefCell;
use std::iter;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type Txid = [u8; 32];

fn default<T: Default>() -> T {
  Default::default()
}

/// Litecoin-Regtest ohne Muenz- und Block-Regeln (wie die Omni-Szenarien): Coinbases sofort ausgebbar, beliebige Betraege
fn test_params() -> &'static ChainParams {
  static P: OnceLock<ChainParams> = OnceLock::new();
  P.get_or_init(|| ChainParams { value_rules: None, block_rules: None, ..arcade_chain::params::LITECOIN_REGTEST.clone() })
}

#[derive(Clone)]
pub struct TransactionTemplate<'a> {
  pub fee: u64,
  pub inputs: &'a [(usize, usize, usize, Witness)],
  pub op_return: Option<ScriptBuf>,
  pub op_return_index: Option<usize>,
  pub op_return_value: Option<u64>,
  pub output_values: &'a [u64],
  pub outputs: usize,
  pub p2tr: bool,
}

impl Default for TransactionTemplate<'_> {
  fn default() -> Self {
    Self {
      fee: 0,
      inputs: &[],
      op_return: None,
      op_return_index: None,
      op_return_value: None,
      output_values: &[],
      outputs: 1,
      p2tr: false,
    }
  }
}

#[derive(Clone, Copy)]
pub enum Chain {
  Regtest,
  Mainnet,
}

pub struct ContextBuilder {
  chain: Chain,
  runes: bool,
  /// --index-sats (Schritt 7)
  sats: bool,
  /// --index-addresses (Schritt 8: die addr-Tabelle von chaind)
  addresses: bool,
  /// Bestaetigungen vor dem Eintragen (OrdSink::with_lag; ltcmain 6)
  lag: u32,
}

impl ContextBuilder {
  pub fn lag(mut self, lag: u32) -> Self {
    self.lag = lag;
    self
  }

  pub fn build(self) -> Context {
    let heights = match self.chain {
      Chain::Regtest => REGTEST,
      Chain::Mainnet => super::LTC_MAINNET,
    };
    let mut context =
      Context::start_full(heights, self.runes.then(|| self.chain.network()), self.sats, self.lag);
    context.chain = self.chain;
    context.addresses = self.addresses;
    context
  }

  /// ord-Argumente: --index-runes, --index-sats, --index-addresses
  pub fn arg(mut self, arg: &str) -> Self {
    match arg {
      "--index-runes" => self.runes = true,
      "--index-sats" => self.sats = true,
      "--index-addresses" => self.addresses = true,
      _ => panic!("unbekanntes Argument {arg}"),
    }
    self
  }

  pub fn chain(mut self, chain: Chain) -> Self {
    self.chain = chain;
    self
  }
}

fn compact(v: &mut Vec<u8>, n: usize) {
  arcade_chain::encode::write_varint(v, n as u64);
}

/// Eine Transaktion, echt serialisiert (mit Witness, wenn ein Eingang einen hat) und gelesen
fn raw_tx(inputs: &[(Txid, u32, Vec<u8>, Witness)], outputs: &[(u64, Vec<u8>)]) -> Tx {
  let segwit = inputs.iter().any(|i| !i.3 .0.is_empty());
  let mut v = 2i32.to_le_bytes().to_vec();
  if segwit {
    v.extend([0, 1]);
  }
  compact(&mut v, inputs.len());
  for (txid, vout, script_sig, _) in inputs {
    v.extend(txid);
    v.extend(vout.to_le_bytes());
    compact(&mut v, script_sig.len());
    v.extend(script_sig);
    v.extend(0xffff_ffffu32.to_le_bytes());
  }
  compact(&mut v, outputs.len());
  for (value, script) in outputs {
    v.extend(value.to_le_bytes());
    compact(&mut v, script.len());
    v.extend(script);
  }
  if segwit {
    for (_, _, _, witness) in inputs {
      compact(&mut v, witness.0.len());
      for element in &witness.0 {
        compact(&mut v, element.len());
        v.extend(element);
      }
    }
  }
  v.extend(0u32.to_le_bytes());
  Tx::parse(&v).unwrap()
}

struct State {
  /// blocks[h] = die Transaktionen des Blocks h (0 = ord's Genesis: leer, chaind traegt ab 1 ein)
  blocks: Vec<Vec<Tx>>,
  mempool: Vec<Tx>,
  nonce: u32,
}

/// Die Bloecke im Store (fuer get_inscription_by_id)
struct StoreBlocks<'a>(&'a ChainStore);

impl BlockSource for StoreBlocks<'_> {
  fn block(&self, height: u32) -> Option<Block> {
    Block::parse_with(&self.0.block(height)?, &test_params().format).ok()
  }
}

/// Dasselbe, besessen (OrdSink::set_blocks: die Verweise des Ord-Index werden daraus zu txids)
struct OwnStoreBlocks(Arc<ChainStore>);

impl BlockSource for OwnStoreBlocks {
  fn block(&self, height: u32) -> Option<Block> {
    StoreBlocks(&self.0).block(height)
  }
}

pub struct Context {
  i: Arc<Index>,
  ord: Arc<OrdSink>,
  dir: std::path::PathBuf,
  store: Arc<ChainStore>,
  progress: Arc<Progress>,
  run: Option<std::thread::JoinHandle<()>>,
  state: RefCell<State>,
  /// --index-addresses: OrdChain meldet den Adress-Index (die Daten fuehrt chaind ohnehin)
  addresses: bool,
  /// ord's Chain (fuer OrdChain::chain in den RPC-Tests)
  chain: Chain,
  /// Plan Schritt 10.2: so viele Bloecke liegen die Koepfe vor dem Index (gesetzte Bloecke ohne Rueckweg)
  ahead: std::cell::Cell<u32>,
  /// Schritt 4 des Index-Neubaus: derselbe Ord-Index mit eigenen Betraegen (OrdSink::connect_own, eigene DB) laeuft
  /// jedem Test hinterher; am Ende muss er Eintrag fuer Eintrag gleich sein (ohne `w` und `x`, die es nur dort gibt)
  shadow: (Arc<OrdSink>, chaind_core::kv::Env),
  shadow_done: std::cell::Cell<u32>,
  /// eine Reorg unter den Schatten-Stand: kein Vergleich (Ord hat keinen Rueckweg)
  tainted: std::cell::Cell<bool>,
}

impl Drop for Context {
  fn drop(&mut self) {
    if !std::thread::panicking() && !self.tainted.get() {
      self.shadow_compare();
    }
    self.progress.stop.store(true, Ordering::SeqCst);
    self.progress.wake();
    if let Some(t) = self.run.take() {
      let _ = t.join();
    }
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

impl Context {
  pub fn builder() -> ContextBuilder {
    ContextBuilder { chain: Chain::Regtest, runes: false, sats: false, addresses: false, lag: 0 }
  }

  /// ord: [ohne --index-sats, mit --index-sats]
  pub fn configurations() -> Vec<Context> {
    vec![Context::builder().build(), Context::builder().arg("--index-sats").build()]
  }

  /// `sats`: --index-sats
  fn start_full(heights: Heights, runes: Option<Network>, sats: bool, lag: u32) -> Context {
    static N: AtomicU32 = AtomicU32::new(0);
    let tag = format!("ord{}", N.fetch_add(1, Ordering::SeqCst));
    let dir = std::env::temp_dir().join(format!("chaind-ord-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ord = match runes {
      Some(network) => OrdSink::with_runes(heights, network),
      None => OrdSink::new(heights),
    };
    let ord = match sats {
      true => ord.with_sats().with_lag(lag),
      false => ord.with_lag(lag),
    };
    let ord = Arc::new(ord);
    let shadow = {
      let o = match runes {
        Some(network) => OrdSink::with_runes(heights, network),
        None => OrdSink::new(heights),
      };
      let o = Arc::new(if sats { o.with_sats() } else { o });
      std::fs::create_dir_all(dir.join("shadow")).unwrap();
      let env = chaind_core::kv::Env::open(&dir.join("shadow")).unwrap();
      let mut w = env.write_txn().unwrap();
      o.open(&env, &mut w).unwrap();
      w.commit().unwrap();
      (o, env)
    };
    // wie ltcmain (Schritt 9): Omni (hier OmniLite-Regtest) laeuft im selben Durchlauf mit
    let omni = Arc::new(chaind_omni::state::OmniSink::new(&chaind_omni::params::OMNILITE_LTCREGTEST));
    let i = Arc::new(Index::open_with(&dir, vec![ord.clone() as Arc<dyn BlockSink>, omni as Arc<dyn BlockSink>]).unwrap());
    let store = Arc::new(ChainStore::open(&dir.join("blocks")).unwrap());
    ord.set_blocks(Box::new(OwnStoreBlocks(store.clone())));
    let progress = Arc::new(Progress::default());
    progress.live.store(true, Ordering::SeqCst);
    // keine Skripte (die Eingaenge sind nicht signiert), kein Mempool
    progress.live_at.store(u32::MAX, Ordering::SeqCst);
    let pool = Arc::new(Pool::new(1 << 30));
    let mempool = Arc::new(Mutex::new(Mempool::new(&tag, pool.clone(), 1000)));
    let view = ChainView {
      chain: tag.clone(),
      params: test_params(),
      dir: dir.clone(),
      store: store.clone(),
      progress: progress.clone(),
      mem: pool,
      mempool,
      blocks_out: Default::default(),
    };
    let idx = i.clone();
    let run = Some(std::thread::spawn(move || chaind_ltc::run(view, idx)));
    Context {
      i,
      ord,
      dir,
      store,
      progress,
      run,
      state: RefCell::new(State { blocks: vec![Vec::new()], mempool: Vec::new(), nonce: 0 }),
      chain: Chain::Regtest,
      addresses: false,
      ahead: std::cell::Cell::new(0),
      shadow,
      shadow_done: std::cell::Cell::new(0),
      tainted: std::cell::Cell::new(false),
    }
  }

  /// Der Schatten-Index (eigene Betraege) bis dorthin, wo der Ord-Index steht
  fn shadow_sync(&self) {
    let target = {
      let (env, _) = self.ord.db().unwrap();
      let r = env.read_txn().unwrap();
      self.ord.done(&r).unwrap()
    };
    let (o, env) = &self.shadow;
    let state = self.state.borrow();
    // Skript und Hoehe einer ausgegebenen Muenze (wie im Betrieb ueber den txindex)
    let lookup = |txid: &Txid, vout: u32| -> Result<Option<(Vec<u8>, u32)>, String> {
      Ok(state.blocks.iter().enumerate().find_map(|(h, txs)| {
        txs.iter().find(|t| &t.txid.0 == txid).and_then(|t| t.outputs.get(vout as usize)).map(|o| (o.script_pubkey.clone(), h as u32))
      }))
    };
    for h in self.shadow_done.get() + 1..=target {
      let b = StoreBlocks(&self.store).block(h).unwrap();
      let mut w = env.write_txn().unwrap();
      o.connect_own(&mut w, &b, h, self.store.id_at(h).unwrap().0, &lookup).unwrap_or_else(|e| panic!("Schatten-Index, Block {h}: {e}"));
      w.commit().unwrap();
      self.shadow_done.set(h);
    }
  }

  /// Ord-Index (Muenzen aus dem chaind-Index) und Schatten-Index (eigene Betraege) Eintrag fuer Eintrag
  fn shadow_compare(&self) {
    self.shadow_sync();
    let (env, store) = self.ord.db().unwrap();
    let main = store.all(&env.read_txn().unwrap()).unwrap();
    let (o, senv) = &self.shadow;
    let own = o.db().unwrap().1.all(&senv.read_txn().unwrap()).unwrap();
    let own: Vec<_> = own.into_iter().filter(|(k, _)| k[0] != b'w' && k[0] != b'x').collect();
    if main != own {
      let a: std::collections::BTreeMap<_, _> = main.iter().cloned().collect();
      let b: std::collections::BTreeMap<_, _> = own.iter().cloned().collect();
      let diff: Vec<_> = a.keys().chain(b.keys()).collect::<std::collections::BTreeSet<_>>().into_iter().filter(|k| a.get(*k) != b.get(*k)).take(5).map(|k| (k.clone(), a.get(k).cloned(), b.get(k).cloned())).collect();
      panic!("Schatten-Index (eigene Betraege) weicht ab: {} gegen {} Eintraege, zuerst {diff:02x?}", main.len(), own.len());
    }
  }

  /// core.height()
  pub fn height(&self) -> u64 {
    self.state.borrow().blocks.len() as u64 - 1
  }

  /// core.tx(block, transaction)
  pub fn tx(&self, block: usize, transaction: usize) -> Tx {
    self.state.borrow().blocks[block][transaction].clone()
  }

  fn output(&self, txid: &Txid, vout: u32) -> u64 {
    let s = self.state.borrow();
    s.blocks.iter().flatten().find(|t| &t.txid.0 == txid).unwrap().outputs[vout as usize].value
  }

  fn script(&self, p2tr: bool) -> Vec<u8> {
    let mut s = self.state.borrow_mut();
    s.nonce += 1;
    let mut k = [0u8; 32];
    k[..4].copy_from_slice(&s.nonce.to_le_bytes());
    if p2tr {
      let mut v = vec![0x51, 32];
      v.extend(k);
      v
    } else {
      let mut v = vec![0x00, 20];
      v.extend(&k[..20]);
      v
    }
  }

  /// mockcore State::broadcast_tx
  pub fn broadcast_tx(&self, template: TransactionTemplate) -> Txid {
    let mut total_value = 0;
    let mut input = Vec::new();
    for (height, tx, vout, witness) in template.inputs.iter() {
      let tx = self.tx(*height, *tx);
      let tx_out = tx.outputs.get(*vout).unwrap_or_else(|| panic!("invalid output index {vout}"));
      total_value += tx_out.value;
      input.push((tx.txid.0, *vout as u32, Vec::new(), witness.clone()));
    }

    let value_per_output = if template.outputs > 0 { (total_value - template.fee) / template.outputs as u64 } else { 0 };

    if template.outputs > 0 {
      assert_eq!(value_per_output * template.outputs as u64 + template.fee, total_value);
    }

    let mut outputs: Vec<(u64, Vec<u8>)> = (0..template.outputs)
      .map(|i| (template.output_values.get(i).cloned().unwrap_or(value_per_output), self.script(template.p2tr)))
      .collect();

    if let Some(script_pubkey) = template.op_return {
      outputs.insert(
        template.op_return_index.unwrap_or(outputs.len()),
        (template.op_return_value.unwrap_or_default(), script_pubkey.into_bytes()),
      );
    }

    let tx = raw_tx(&input, &outputs);
    let txid = tx.txid.0;
    self.state.borrow_mut().mempool.push(tx);
    txid
  }


  /// Eine Tx mit selbst gewaehlten Ausgaengen (Betrag, Skript) in den Mempool (fuer Tests, die einem Besitzer folgen)
  pub fn broadcast_to(&self, inputs: &[(usize, usize, usize, Witness)], outputs: &[(u64, Vec<u8>)]) -> Txid {
    let input: Vec<_> = inputs
      .iter()
      .map(|(height, tx, vout, witness)| (self.tx(*height, *tx).txid.0, *vout as u32, Vec::new(), witness.clone()))
      .collect();
    let tx = raw_tx(&input, outputs);
    let txid = tx.txid.0;
    self.state.borrow_mut().mempool.push(tx);
    txid
  }
  pub fn mine_blocks(&self, n: u64) -> Vec<Block> {
    self.mine_blocks_with_subsidy(n, 50 * COIN_VALUE)
  }

  pub fn mine_blocks_with_subsidy(&self, n: u64, subsidy: u64) -> Vec<Block> {
    (0..n).map(|_| self.mine_block(subsidy)).collect()
  }

  /// mockcore State::mine_block
  fn mine_block(&self, subsidy: u64) -> Block {
    let h = self.height() as u32 + 1;
    let mempool = std::mem::take(&mut self.state.borrow_mut().mempool);
    let mut fees = 0;
    for tx in &mempool {
      let input: u64 = tx.inputs.iter().map(|i| self.output(&i.prevout.txid.0, i.prevout.vout)).sum();
      let output: u64 = tx.outputs.iter().map(|o| o.value).sum();
      fees += input - output;
    }
    let mut script_sig = vec![4];
    script_sig.extend(h.to_le_bytes());
    let coinbase = raw_tx(&[([0; 32], u32::MAX, script_sig, Witness::new())], &[(subsidy + fees, self.script(false))]);
    let mut txs = vec![coinbase];
    txs.extend(mempool);

    // Block 1 haengt am Regtest-Genesis (ord-metaprotocols prueft die Verkettung ab Genesis)
    let prev = if h == 1 { test_params().genesis_hash() } else { self.store.id_at(h - 1).unwrap() };
    let mut header = arcade_chain::Header::parse(&[0u8; 80]);
    header.version = 4;
    header.prev = prev;
    header.time = h;
    header.bits = 0x207f_ffff;
    let mut b = Block { id: Hash256::ZERO, header, auxpow: None, txs, sig: None, extra: Vec::new() };
    b.header.merkle_root = b.computed_merkle_root();
    let mut raw = b.header.encode().to_vec();
    compact(&mut raw, b.txs.len());
    for t in &b.txs {
      raw.extend(&t.raw);
    }
    let b = Block::parse_with(&raw, &test_params().format).unwrap();
    self.store.put_header(h, &b.id, &b.header).unwrap();
    self.store.put_block(h, &raw).unwrap();
    self.progress.htip.store(h + self.ahead.get(), Ordering::SeqCst);
    self.progress.stored.store(h, Ordering::SeqCst);
    assert!(self.wait_index(h), "der Index kam nicht ueber Block {h}");
    self.state.borrow_mut().blocks.push(b.txs.clone());
    if !self.tainted.get() {
      self.shadow_sync();
    }
    b
  }

  /// core.invalidate_tip(): die Kette wird kuerzer, der Index nimmt den Block als Reorg zurueck
  pub fn invalidate_tip(&self) {
    let h = self.height() as u32 - 1;
    self.progress.htip.store(h, Ordering::SeqCst);
    self.progress.stored.store(h, Ordering::SeqCst);
    assert!(self.wait_index(h), "Reorg auf {h}");
    self.state.borrow_mut().blocks.pop();
    if self.shadow_done.get() > h {
      self.tainted.set(true);
    }
  }

  fn wait_index(&self, h: u32) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(10) {
      if self.progress.indexed.load(Ordering::SeqCst) == h && self.i.indexed() == h {
        return true;
      }
      self.progress.wake();
      std::thread::sleep(std::time::Duration::from_micros(200));
    }
    false
  }

  // ------------------------------------------------------------ ord Index (Lese-Seite)

  pub fn statistic(&self, statistic: Statistic) -> u64 {
    self.ord.statistic(statistic).unwrap()
  }

  pub fn inscription_number(&self, inscription_id: InscriptionId) -> i32 {
    self.get_inscription_entry(inscription_id).unwrap().unwrap().inscription_number
  }

  pub fn get_inscription_entry(&self, inscription_id: InscriptionId) -> Result<Option<InscriptionEntry>, String> {
    self.ord.get_inscription_entry(inscription_id)
  }

  pub fn get_inscription_satpoint_by_id(&self, inscription_id: InscriptionId) -> Result<Option<SatPoint>, String> {
    self.ord.get_inscription_satpoint_by_id(inscription_id)
  }

  pub fn get_inscription_by_id(&self, inscription_id: InscriptionId) -> Result<Option<Inscription>, String> {
    self.ord.get_inscription_by_id(inscription_id, &StoreBlocks(&self.store))
  }

  pub fn inscription_exists(&self, inscription_id: InscriptionId) -> Result<bool, String> {
    self.ord.inscription_exists(inscription_id)
  }

  pub fn get_inscriptions_for_output(&self, outpoint: OutPoint) -> Result<Option<Vec<InscriptionId>>, String> {
    self.ord.get_inscriptions_for_output(outpoint)
  }

  pub fn get_inscriptions_on_output_with_satpoints(
    &self,
    outpoint: OutPoint,
  ) -> Result<Option<Vec<(SatPoint, InscriptionId)>>, String> {
    self.ord.get_inscriptions_on_output_with_satpoints(outpoint)
  }

  pub fn get_inscriptions_paginated(&self, page_size: u32, page_index: u32) -> Result<(Vec<InscriptionId>, bool), String> {
    self.ord.get_inscriptions_paginated(page_size, page_index)
  }

  pub fn get_inscription_id_by_inscription_number(&self, n: i32) -> Result<Option<InscriptionId>, String> {
    self.ord.get_inscription_id_by_inscription_number(n)
  }

  pub fn get_parents_by_inscription_id(&self, inscription_id: InscriptionId) -> Vec<InscriptionId> {
    self.ord.get_parents_by_inscription_id(inscription_id).unwrap()
  }

  pub fn get_children_by_inscription_id(&self, inscription_id: InscriptionId) -> Result<Vec<InscriptionId>, String> {
    self.ord.get_children_by_inscription_id(inscription_id)
  }

  /// Index::assert_inscription_location
  #[track_caller]
  pub fn assert_inscription_location(&self, inscription_id: InscriptionId, satpoint: SatPoint, sat: Option<u64>) {
    let sequence_number = self.ord.sequence_number(inscription_id).unwrap().unwrap();

    // der Eintrag haelt nur einen Verweis auf die Reveal-Tx (Hoehe, Position): er muss zur Id zurueckfuehren, auch
    // wenn die Inscription ueber die Gebuehr in die Coinbase wanderte
    let entry = self.ord.get_inscription_entry(inscription_id).unwrap().unwrap();
    assert_eq!(self.ord.id_of(&entry).unwrap(), inscription_id);

    assert_eq!(self.ord.sequence_number_satpoint(sequence_number).unwrap().unwrap(), satpoint);

    let parsed_inscriptions = self.ord.utxo_inscriptions(satpoint.outpoint).unwrap();
    let satpoint_offsets: Vec<u64> = parsed_inscriptions
      .iter()
      .copied()
      .filter_map(|(seq, offset)| (seq == sequence_number).then_some(offset))
      .collect();
    assert!(satpoint_offsets == [satpoint.offset]);

    match sat {
      Some(sat) => {
        if self.index_sats() {
          // unbound inscriptions should not be assigned to a sat
          assert_ne!(satpoint.outpoint, unbound_outpoint());

          assert!(self
            .ord
            .read(|r, s| Ok(s.get(r, &crate::index::entry::key::sat_sequence(sat, sequence_number))?.is_some()))
            .unwrap());

          // we do not track common sats (only the sat ranges)
          if !Sat(sat).common() {
            assert_eq!(self.ord.rare_sat_satpoint(Sat(sat)).unwrap().unwrap(), satpoint);
          }
        }
      }
      None => {
        if self.index_sats() {
          assert_eq!(satpoint.outpoint, unbound_outpoint())
        }
      }
    }
  }

  /// ord: index.has_sat_index() / context.index.index_sats
  pub fn index_sats(&self) -> bool {
    self.ord.has_sat_index()
  }

  /// Index::list (Ausgaenge ohne Sats: [] solange unverbraucht, wie ord)
  pub fn list(&self, outpoint: OutPoint) -> Option<Vec<(u64, u64)>> {
    let unspent = self.i.coin(&Hash256(outpoint.txid), outpoint.vout).is_some();
    self.ord.list(outpoint, unspent).unwrap()
  }

  /// Index::find (ord CLI `ord find`; nur fuer die Tests, kein RPC – Nutzer S2): alle Sat-Ranges durchsuchen
  pub fn find(&self, sat: Sat) -> Option<SatPoint> {
    if self.height() as u32 + 1 <= sat.height().0 {
      return None;
    }
    self
      .ord
      .read(|r, s| {
        for (k, v) in s.prefix(r, b"R")? {
          let outpoint = OutPoint::load(&k[1..]).unwrap();
          let mut offset = 0;
          for chunk in v.chunks_exact(11) {
            let (start, end) = crate::index::entry::sat_range_load(chunk.try_into().unwrap());
            if start <= sat.n() && sat.n() < end {
              return Ok(Some(SatPoint { outpoint, offset: offset + sat.n() - start }));
            }
            offset += end - start;
          }
        }
        Ok(None)
      })
      .unwrap()
  }
}

// ================================================================== ord src/index.rs Tests

#[test]
fn inscriptions_below_first_inscription_height_are_skipped() {
  let inscription = inscription("text/plain;charset=utf-8", "hello");
  let template = TransactionTemplate { inputs: &[(1, 0, 0, inscription.to_witness())], ..default() };

  {
    let context = Context::builder().build();
    context.mine_blocks(1);
    let txid = context.broadcast_tx(template.clone());
    let inscription_id = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);

    assert_eq!(context.get_inscription_by_id(inscription_id).unwrap(), Some(inscription));

    assert_eq!(
      context.get_inscription_satpoint_by_id(inscription_id).unwrap(),
      Some(SatPoint { outpoint: OutPoint { txid, vout: 0 }, offset: 0 })
    );
  }

  {
    let context = Context::builder().chain(Chain::Mainnet).build();
    context.mine_blocks(1);
    let txid = context.broadcast_tx(template);
    let inscription_id = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);

    assert_eq!(context.get_inscription_satpoint_by_id(inscription_id).unwrap(), None,);
  }
}

#[test]
fn inscriptions_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscriptions_without_sats_are_unbound() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, Default::default())],
      fee: 50 * 100_000_000,
      ..default()
    });

    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 0,
      },
      None,
    );

    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(4, 0, 0, Default::default())],
      fee: 50 * 100_000_000,
      ..default()
    });

    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(5, 1, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 1,
      },
      None,
    );
  }
}

#[test]
fn unaligned_inscriptions_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    let send_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, Default::default()), (2, 1, 0, Default::default())],
      ..default()
    });

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: send_txid,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn merged_inscriptions_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let first_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let first_inscription_id = InscriptionId {
      txid: first_txid,
      index: 0,
    };

    let second_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/png", [1; 100]).to_witness())],
      ..default()
    });
    let second_inscription_id = InscriptionId {
      txid: second_txid,
      index: 0,
    };

    context.mine_blocks(1);

    let merged_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 1, 0, Default::default()), (3, 2, 0, Default::default())],
      ..default()
    });

    context.mine_blocks(1);

    context.assert_inscription_location(
      first_inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: merged_txid,
          vout: 0,
        },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second_inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: merged_txid,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(100 * COIN_VALUE),
    );
  }
}

#[test]
fn inscriptions_that_are_sent_to_second_output_are_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    let send_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, Default::default()), (2, 1, 0, Default::default())],
      outputs: 2,
      ..default()
    });

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: send_txid,
          vout: 1,
        },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn one_input_fee_spent_inscriptions_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, Default::default())],
      fee: 50 * COIN_VALUE,
      ..default()
    });

    let coinbase_tx = context.mine_blocks(1)[0].txs[0].txid.0;

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: coinbase_tx,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn two_input_fee_spent_inscriptions_are_tracked_correctly() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, Default::default()), (3, 1, 0, Default::default())],
      fee: 50 * COIN_VALUE,
      ..default()
    });

    let coinbase_tx = context.mine_blocks(1)[0].txs[0].txid.0;

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: coinbase_tx,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscription_can_be_fee_spent_in_first_transaction() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    let coinbase_tx = context.mine_blocks(1)[0].txs[0].txid.0;

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: coinbase_tx,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn lost_inscriptions() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks_with_subsidy(1, 0);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn multiple_inscriptions_can_be_lost() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let first_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    let first_inscription_id = InscriptionId {
      txid: first_txid,
      index: 0,
    };

    context.mine_blocks_with_subsidy(1, 0);
    context.mine_blocks(1);

    let second_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    let second_inscription_id = InscriptionId {
      txid: second_txid,
      index: 0,
    };

    context.mine_blocks_with_subsidy(1, 0);

    context.assert_inscription_location(
      first_inscription_id,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second_inscription_id,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: 50 * COIN_VALUE,
      },
      Some(150 * COIN_VALUE),
    );
  }
}

#[test]
fn lost_inscriptions_get_lost_satpoints() {
  for context in Context::configurations() {
    context.mine_blocks_with_subsidy(1, 0);
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "hello").to_witness())],
      outputs: 2,
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 1, 1, Default::default()), (3, 1, 0, Default::default())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    context.mine_blocks_with_subsidy(1, 0);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: 75 * COIN_VALUE,
      },
      Some(100 * COIN_VALUE),
    );
  }
}

#[test]
fn inscription_skips_zero_value_first_output_of_inscribe_transaction() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      outputs: 2,
      output_values: &[0, 50 * COIN_VALUE],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 1 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscription_can_be_lost_in_first_transaction() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };
    context.mine_blocks_with_subsidy(1, 0);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint::null(),
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscriptions_on_output() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context
        .get_inscriptions_for_output(OutPoint { txid, vout: 0 })
        .unwrap()
        .unwrap_or_default(),
      []
    );

    context.mine_blocks(1);

    assert_eq!(
      context
        .get_inscriptions_for_output(OutPoint { txid, vout: 0 })
        .unwrap()
        .unwrap_or_default(),
      [inscription_id]
    );

    let send_id = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, Default::default())],
      ..default()
    });

    context.mine_blocks(1);

    assert_eq!(
      context
        .get_inscriptions_for_output(OutPoint { txid, vout: 0 })
        .unwrap()
        .unwrap_or_default(),
      []
    );

    assert_eq!(
      context
        .get_inscriptions_for_output(OutPoint {
          txid: send_id,
          vout: 0,
        })
        .unwrap()
        .unwrap_or_default(),
      [inscription_id]
    );
  }
}

#[test]
fn inscriptions_on_same_sat_after_the_first_are_not_unbound() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let first = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId {
      txid: first,
      index: 0,
    };

    assert_eq!(
      context
        .get_inscriptions_for_output(OutPoint {
          txid: first,
          vout: 0
        })
        .unwrap()
        .unwrap_or_default(),
      [inscription_id]
    );

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: first,
          vout: 0,
        },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    let second = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let inscription_id = InscriptionId {
      txid: second,
      index: 0,
    };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: second,
          vout: 0,
        },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    assert!(
      context
        .get_inscription_by_id(InscriptionId {
          txid: second,
          index: 0
        })
        .unwrap()
        .is_some()
    );

    assert!(
      context
        .get_inscription_by_id(InscriptionId {
          txid: second,
          index: 0
        })
        .unwrap()
        .is_some()
    );
  }
}

#[test]
fn get_latest_inscriptions_with_no_more() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    let (inscriptions, more) = context.get_inscriptions_paginated(100, 0).unwrap();
    assert_eq!(inscriptions, &[inscription_id]);
    assert!(!more);
  }
}

#[test]
fn get_latest_inscriptions_with_more() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let mut ids = Vec::new();

    for i in 0..101 {
      let txid = context.broadcast_tx(TransactionTemplate {
        inputs: &[(i + 1, 0, 0, inscription("text/plain", "hello").to_witness())],
        ..default()
      });
      context.mine_blocks(1);
      ids.push(InscriptionId { txid, index: 0 });
    }

    ids.reverse();
    ids.pop();

    assert_eq!(ids.len(), 100);

    let (inscriptions, more) = context.get_inscriptions_paginated(100, 0).unwrap();
    assert_eq!(inscriptions, ids);
    assert!(more);
  }
}

#[test]
fn unrecognized_even_field_inscriptions_are_cursed_and_unbound() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[2],
      b"bar",
      &[4],
      b"ord",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 0,
      },
      None,
    );

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

#[test]
fn unrecognized_even_field_inscriptions_are_unbound_after_jubilee() {
  for context in Context::configurations() {
    context.mine_blocks(109);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[2],
      b"bar",
      &[4],
      b"ord",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 0,
      },
      None,
    );

    assert_eq!(context.inscription_number(inscription_id), 0);
  }
}

#[test]
fn inscriptions_are_uncursed_after_jubilee() {
  for context in Context::configurations() {
    context.mine_blocks(108);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[1],
      b"text/plain;charset=utf-8",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness.clone())],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.height(), 109);

    assert_eq!(context.inscription_number(inscription_id), -1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.height(), 110);

    assert_eq!(context.inscription_number(inscription_id), 0);
  }
}

#[test]
fn duplicate_field_inscriptions_are_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[1],
      b"text/plain;charset=utf-8",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

#[test]
fn incomplete_field_inscriptions_are_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let witness = envelope(&[b"ord", &[1]]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

#[test]
fn inscriptions_with_pushnum_opcodes_are_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([])
      .push_opcode(opcodes::OP_PUSHNUM_1)
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

#[test]
fn inscriptions_with_stutter_are_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([])
      .push_opcode(opcodes::OP_PUSHNUM_1)
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

// https://github.com/ordinals/ord/issues/2062
#[test]
fn zero_value_transaction_inscription_not_cursed_but_unbound() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, Default::default())],
      fee: 50 * 100_000_000,
      ..default()
    });

    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 0,
      },
      None,
    );

    assert_eq!(context.inscription_number(inscription_id), 0);
  }
}

#[test]
fn transaction_with_inscription_inside_zero_value_2nd_input_should_be_unbound_and_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    // create zero value input
    context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, Default::default())],
      fee: 50 * 100_000_000,
      ..default()
    });

    context.mine_blocks(1);

    let witness = inscription("text/plain", "hello").to_witness();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, witness.clone()), (2, 1, 0, witness.clone())],
      ..default()
    });

    let second_inscription_id = InscriptionId { txid, index: 1 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      second_inscription_id,
      SatPoint {
        outpoint: unbound_outpoint(),
        offset: 0,
      },
      None,
    );

    assert_eq!(context.inscription_number(second_inscription_id), -1);
  }
}

#[test]
fn multiple_inscriptions_in_same_tx_all_but_first_input_are_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);
    context.mine_blocks(1);
    context.mine_blocks(1);

    let witness = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (1, 0, 0, witness.clone()),
        (2, 0, 0, witness.clone()),
        (3, 0, 0, witness.clone()),
      ],
      ..default()
    });

    let first = InscriptionId { txid, index: 0 };
    let second = InscriptionId { txid, index: 1 };
    let third = InscriptionId { txid, index: 2 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      first,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 50 * COIN_VALUE,
      },
      Some(100 * COIN_VALUE),
    );

    context.assert_inscription_location(
      third,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 100 * COIN_VALUE,
      },
      Some(150 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(first), 0);
    assert_eq!(context.inscription_number(second), -1);
    assert_eq!(context.inscription_number(third), -2);
  }
}

#[test]
fn multiple_inscriptions_same_input_are_cursed_reinscriptions() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"foo")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"bar")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"qix")
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let first = InscriptionId { txid, index: 0 };
    let second = InscriptionId { txid, index: 1 };
    let third = InscriptionId { txid, index: 2 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      first,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      third,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(first), 0);
    assert_eq!(context.inscription_number(second), -1);
    assert_eq!(context.inscription_number(third), -2);
  }
}

#[test]
fn multiple_inscriptions_different_inputs_and_same_inputs() {
  for context in Context::configurations() {
    context.mine_blocks(1);
    context.mine_blocks(1);
    context.mine_blocks(1);

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"foo")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"bar")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"qix")
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (1, 0, 0, witness.clone()),
        (2, 0, 0, witness.clone()),
        (3, 0, 0, witness.clone()),
      ],
      ..default()
    });

    let first = InscriptionId { txid, index: 0 }; // normal
    let second = InscriptionId { txid, index: 1 }; // cursed reinscription
    let fourth = InscriptionId { txid, index: 3 }; // cursed but bound
    let ninth = InscriptionId { txid, index: 8 }; // cursed reinscription

    context.mine_blocks(1);

    context.assert_inscription_location(
      first,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      fourth,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 50 * COIN_VALUE,
      },
      Some(100 * COIN_VALUE),
    );

    context.assert_inscription_location(
      ninth,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 100 * COIN_VALUE,
      },
      Some(150 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(first), 0);

    assert_eq!(
      context
        .get_inscription_id_by_inscription_number(-3)
        .unwrap()
        .unwrap(),
      fourth
    );

    assert_eq!(context.inscription_number(fourth), -3);

    assert_eq!(context.inscription_number(ninth), -8);
  }
}

#[test]
fn inscription_fee_distributed_evenly() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"foo")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"bar")
      .push_opcode(opcodes::OP_ENDIF)
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([1])
      .push_slice(b"text/plain;charset=utf-8")
      .push_slice([])
      .push_slice(b"qix")
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      fee: 33,
      ..default()
    });

    let first = InscriptionId { txid, index: 0 };
    let second = InscriptionId { txid, index: 1 };

    context.mine_blocks(1);

    assert_eq!(
      context
        .get_inscription_entry(first)
        .unwrap()
        .unwrap()
        .fee,
      11
    );

    assert_eq!(
      context
        .get_inscription_entry(second)
        .unwrap()
        .unwrap()
        .fee,
      11
    );
  }
}

#[test]
fn reinscription_on_cursed_inscription_is_not_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);
    context.mine_blocks(1);

    let witness = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

    let cursed_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness.clone()), (2, 0, 0, witness.clone())],
      outputs: 2,
      ..default()
    });

    let cursed = InscriptionId {
      txid: cursed_txid,
      index: 1,
    };

    context.mine_blocks(1);

    context.assert_inscription_location(
      cursed,
      SatPoint {
        outpoint: OutPoint {
          txid: cursed_txid,
          vout: 1,
        },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(cursed), -1);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[],
      b"reinscription on cursed",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 1, 1, witness)],
      ..default()
    });

    let reinscription_on_cursed = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      reinscription_on_cursed,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(reinscription_on_cursed), 1);
  }
}

#[test]
fn second_reinscription_on_cursed_inscription_is_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);
    context.mine_blocks(1);

    let witness = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

    let cursed_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness.clone()), (2, 0, 0, witness.clone())],
      outputs: 2,
      ..default()
    });

    let cursed = InscriptionId {
      txid: cursed_txid,
      index: 1,
    };

    context.mine_blocks(1);

    context.assert_inscription_location(
      cursed,
      SatPoint {
        outpoint: OutPoint {
          txid: cursed_txid,
          vout: 1,
        },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(cursed), -1);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[],
      b"reinscription on cursed",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 1, 1, witness)],
      ..default()
    });

    let reinscription_on_cursed = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      reinscription_on_cursed,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(reinscription_on_cursed), 1);

    let witness = envelope(&[
      b"ord",
      &[1],
      b"text/plain;charset=utf-8",
      &[],
      b"second reinscription on cursed",
    ]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(4, 1, 0, witness)],
      ..default()
    });

    let second_reinscription_on_cursed = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    context.assert_inscription_location(
      second_reinscription_on_cursed,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    assert_eq!(
      context
        .inscription_number(second_reinscription_on_cursed),
      -2
    );

    assert_eq!(
      vec![
        cursed,
        reinscription_on_cursed,
        second_reinscription_on_cursed
      ],
      context
        .get_inscriptions_on_output_with_satpoints(OutPoint { txid, vout: 0 })
        .unwrap()
        .unwrap_or_default()
        .iter()
        .map(|(_satpoint, inscription_id)| *inscription_id)
        .collect::<Vec<InscriptionId>>()
    )
  }
}

#[test]
fn reinscriptions_on_output_correctly_ordered_and_transferred() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        1,
        0,
        0,
        inscription("text/plain;charset=utf-8", "hello").to_witness(),
      )],
      ..default()
    });

    let first = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        1,
        0,
        inscription("text/plain;charset=utf-8", "hello").to_witness(),
      )],
      ..default()
    });

    let second = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);
    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        3,
        1,
        0,
        inscription("text/plain;charset=utf-8", "hello").to_witness(),
      )],
      ..default()
    });

    let third = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    let location = SatPoint {
      outpoint: OutPoint { txid, vout: 0 },
      offset: 0,
    };

    assert_eq!(
      vec![(location, first), (location, second), (location, third)],
      context
        .get_inscriptions_on_output_with_satpoints(OutPoint { txid, vout: 0 })
        .unwrap()
        .unwrap_or_default()
    )
  }
}

#[test]
fn reinscriptions_are_ordered_correctly_for_many_outpoints() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let mut inscription_ids = Vec::new();
    for i in 1..=21 {
      let txid = context.broadcast_tx(TransactionTemplate {
        inputs: &[(
          i,
          if i == 1 { 0 } else { 1 },
          0,
          inscription("text/plain;charset=utf-8", format!("hello {i}")).to_witness(),
        )], // for the first inscription use coinbase, otherwise use the previous tx
        ..default()
      });

      inscription_ids.push(InscriptionId { txid, index: 0 });

      context.mine_blocks(1);
    }

    let final_txid = inscription_ids.last().unwrap().txid;
    let location = SatPoint {
      outpoint: OutPoint {
        txid: final_txid,
        vout: 0,
      },
      offset: 0,
    };

    let expected_result = inscription_ids
      .iter()
      .map(|id| (location, *id))
      .collect::<Vec<(SatPoint, InscriptionId)>>();

    assert_eq!(
      expected_result,
      context
        .get_inscriptions_on_output_with_satpoints(OutPoint {
          txid: final_txid,
          vout: 0
        })
        .unwrap()
        .unwrap_or_default()
    )
  }
}




#[test]
fn inscription_without_parent_tag_has_no_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert!(
      context
        .get_inscription_entry(inscription_id)
        .unwrap()
        .unwrap()
        .parents
        .is_empty()
    );
  }
}

#[test]
fn inscription_with_parent_tag_without_parent_has_no_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        0,
        0,
        Inscription {
          content_type: Some("text/plain".into()),
          body: Some("hello".into()),
          parents: vec![parent_inscription_id.value()],
          ..default()
        }
        .to_witness(),
      )],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert!(
      context
        .get_inscription_entry(inscription_id)
        .unwrap()
        .unwrap()
        .parents
        .is_empty()
    );
  }
}

#[test]
fn inscription_with_parent_tag_and_parent_has_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        1,
        0,
        Inscription {
          content_type: Some("text/plain".into()),
          body: Some("hello".into()),
          parents: vec![parent_inscription_id.value()],
          ..default()
        }
        .to_witness(),
      )],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_two_parent_tags_and_parents_has_parent_entries() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let parent_txid_a = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let parent_txid_b = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "world").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id_a = InscriptionId {
      txid: parent_txid_a,
      index: 0,
    };
    let parent_inscription_id_b = InscriptionId {
      txid: parent_txid_b,
      index: 0,
    };

    let multi_parent_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      parents: vec![
        parent_inscription_id_a.value(),
        parent_inscription_id_b.value(),
      ],
      ..default()
    };
    let multi_parent_witness = multi_parent_inscription.to_witness();

    let revelation_input = (3, 1, 0, multi_parent_witness);

    let parent_b_input = (3, 2, 0, Witness::new());

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[revelation_input, parent_b_input],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id_a, parent_inscription_id_b]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_a)
        .unwrap(),
      vec![inscription_id]
    );
    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_b)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_repeated_parent_tags_and_parents_has_singular_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        1,
        0,
        Inscription {
          content_type: Some("text/plain".into()),
          body: Some("hello".into()),
          parents: vec![parent_inscription_id.value(), parent_inscription_id.value()],
          ..default()
        }
        .to_witness(),
      )],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_distinct_parent_tag_encodings_for_same_parent_has_singular_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let trailing_zero_inscription_id: Vec<u8> = parent_inscription_id
      .value()
      .into_iter()
      .chain(vec![0, 0, 0, 0])
      .collect();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        1,
        0,
        Inscription {
          content_type: Some("text/plain".into()),
          body: Some("hello".into()),
          parents: vec![parent_inscription_id.value(), trailing_zero_inscription_id],
          ..default()
        }
        .to_witness(),
      )],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_three_parent_tags_and_two_parents_has_two_parent_entries() {
  for context in Context::configurations() {
    context.mine_blocks(3);

    let parent_txid_a = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let parent_txid_b = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "world").to_witness())],
      ..default()
    });
    let parent_txid_c = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 0, 0, inscription("text/plain", "wazzup").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id_a = InscriptionId {
      txid: parent_txid_a,
      index: 0,
    };
    let parent_inscription_id_b = InscriptionId {
      txid: parent_txid_b,
      index: 0,
    };
    let parent_inscription_id_c = InscriptionId {
      txid: parent_txid_c,
      index: 0,
    };

    let multi_parent_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      parents: vec![
        parent_inscription_id_a.value(),
        parent_inscription_id_b.value(),
        parent_inscription_id_c.value(),
      ],
      ..default()
    };
    let multi_parent_witness = multi_parent_inscription.to_witness();

    let revealing_parent_a_input = (4, 1, 0, multi_parent_witness);

    let parent_c_input = (4, 3, 0, Witness::new());

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[revealing_parent_a_input, parent_c_input],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id_a, parent_inscription_id_c]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_a)
        .unwrap(),
      vec![inscription_id]
    );
    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_b)
        .unwrap(),
      Vec::new()
    );
    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_c)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_valid_and_malformed_parent_tags_only_lists_valid_entries() {
  for context in Context::configurations() {
    context.mine_blocks(3);

    let parent_txid_a = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });
    let parent_txid_b = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "world").to_witness())],
      ..default()
    });
    let parent_txid_c = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 0, 0, inscription("text/plain", "wazzup").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id_a = InscriptionId {
      txid: parent_txid_a,
      index: 0,
    };
    let parent_inscription_id_b = InscriptionId {
      txid: parent_txid_b,
      index: 0,
    };
    let parent_inscription_id_c = InscriptionId {
      txid: parent_txid_c,
      index: 0,
    };

    let malformed_inscription_id_b = parent_inscription_id_b
      .value()
      .into_iter()
      .chain(iter::once(0))
      .collect();

    let multi_parent_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      parents: vec![
        parent_inscription_id_a.value(),
        malformed_inscription_id_b,
        parent_inscription_id_c.value(),
      ],
      ..default()
    };
    let multi_parent_witness = multi_parent_inscription.to_witness();

    let revealing_parent_a_input = (4, 1, 0, multi_parent_witness);
    let parent_b_input = (4, 2, 0, Witness::new());
    let parent_c_input = (4, 3, 0, Witness::new());

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[revealing_parent_a_input, parent_b_input, parent_c_input],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id_a, parent_inscription_id_c]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_a)
        .unwrap(),
      vec![inscription_id]
    );
    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_b)
        .unwrap(),
      Vec::new()
    );
    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id_c)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn parents_can_be_in_preceding_input() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(2);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (2, 1, 0, Default::default()),
        (
          3,
          0,
          0,
          Inscription {
            content_type: Some("text/plain".into()),
            body: Some("hello".into()),
            parents: vec![parent_inscription_id.value()],
            ..default()
          }
          .to_witness(),
        ),
      ],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn parents_can_be_in_following_input() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(2);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (
          3,
          0,
          0,
          Inscription {
            content_type: Some("text/plain".into()),
            body: Some("hello".into()),
            parents: vec![parent_inscription_id.value()],
            ..default()
          }
          .to_witness(),
        ),
        (2, 1, 0, Default::default()),
      ],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![inscription_id]
    );
  }
}

#[test]
fn inscription_with_invalid_parent_tag_and_parent_has_no_parent_entry() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(
        2,
        1,
        0,
        Inscription {
          content_type: Some("text/plain".into()),
          body: Some("hello".into()),
          parents: vec![
            parent_inscription_id
              .value()
              .into_iter()
              .chain(iter::once(0))
              .collect(),
          ],
          ..default()
        }
        .to_witness(),
      )],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    assert!(
      context
        .get_inscription_entry(inscription_id)
        .unwrap()
        .unwrap()
        .parents
        .is_empty()
    );
  }
}

#[test]
fn inscription_with_pointer() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      pointer: Some(100u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 100,
      },
      Some(50 * COIN_VALUE + 100),
    );
  }
}

#[test]
fn inscription_with_pointer_greater_than_output_value_assigned_default() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      pointer: Some((50 * COIN_VALUE).to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscription_with_pointer_into_fee_ignored_and_assigned_default_location() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello".into()),
      pointer: Some((25 * COIN_VALUE).to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      fee: 25 * COIN_VALUE,
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscription_with_pointer_is_cursed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("pointer-child".into()),
      pointer: Some(0u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(inscription_id), -1);
  }
}

#[test]
fn inscription_with_pointer_to_parent_is_cursed_reinscription() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let parent_txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "parent").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let parent_inscription_id = InscriptionId {
      txid: parent_txid,
      index: 0,
    };

    let child_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("pointer-child".into()),
      parents: vec![parent_inscription_id.value()],
      pointer: Some(0u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, child_inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let child_inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      parent_inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      child_inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(child_inscription_id), -1);

    assert_eq!(
      context
        .get_parents_by_inscription_id(child_inscription_id),
      vec![parent_inscription_id]
    );

    assert_eq!(
      context
        .get_children_by_inscription_id(parent_inscription_id)
        .unwrap(),
      vec![child_inscription_id]
    );
  }
}

#[test]
fn inscriptions_in_same_input_with_pointers_to_same_output() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let builder = script::Builder::new();

    let builder = Inscription {
      pointer: Some(100u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let builder = Inscription {
      pointer: Some(300_000u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let builder = Inscription {
      pointer: Some(1_000_000u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let witness = Witness::from_slice(&[builder.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    context.mine_blocks(1);

    let first = InscriptionId { txid, index: 0 };
    let second = InscriptionId { txid, index: 1 };
    let third = InscriptionId { txid, index: 2 };

    context.assert_inscription_location(
      first,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 100,
      },
      Some(50 * COIN_VALUE + 100),
    );

    context.assert_inscription_location(
      second,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 300_000,
      },
      Some(50 * COIN_VALUE + 300_000),
    );

    context.assert_inscription_location(
      third,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 1_000_000,
      },
      Some(50 * COIN_VALUE + 1_000_000),
    );
  }
}

#[test]
fn inscriptions_in_same_input_with_pointers_to_different_outputs() {
  for context in Context::configurations() {
    context.mine_blocks_with_subsidy(1, 300_000);

    let builder = script::Builder::new();

    let builder = Inscription {
      pointer: Some(100u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let builder = Inscription {
      pointer: Some(100_111u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let builder = Inscription {
      pointer: Some(299_999u64.to_le_bytes().to_vec()),
      ..default()
    }
    .append_reveal_script_to_builder(builder);

    let witness = Witness::from_slice(&[builder.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      outputs: 3,
      ..default()
    });

    context.mine_blocks(1);

    let first = InscriptionId { txid, index: 0 };
    let second = InscriptionId { txid, index: 1 };
    let third = InscriptionId { txid, index: 2 };

    context.assert_inscription_location(
      first,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 100,
      },
      Some(50 * COIN_VALUE + 100),
    );

    context.assert_inscription_location(
      second,
      SatPoint {
        outpoint: OutPoint { txid, vout: 1 },
        offset: 111,
      },
      Some(50 * COIN_VALUE + 100_111),
    );

    context.assert_inscription_location(
      third,
      SatPoint {
        outpoint: OutPoint { txid, vout: 2 },
        offset: 99_999,
      },
      Some(50 * COIN_VALUE + 299_999),
    );
  }
}

#[test]
fn inscriptions_in_different_inputs_with_pointers_to_different_outputs() {
  for context in Context::configurations() {
    context.mine_blocks(3);

    let inscription_for_second_output = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello jupiter".into()),
      pointer: Some((50 * COIN_VALUE).to_le_bytes().to_vec()),
      ..default()
    };

    let inscription_for_third_output = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello mars".into()),
      pointer: Some((100 * COIN_VALUE).to_le_bytes().to_vec()),
      ..default()
    };

    let inscription_for_first_output = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello world".into()),
      pointer: Some(0u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (1, 0, 0, inscription_for_second_output.to_witness()),
        (2, 0, 0, inscription_for_third_output.to_witness()),
        (3, 0, 0, inscription_for_first_output.to_witness()),
      ],
      outputs: 3,
      ..default()
    });

    context.mine_blocks(1);

    let inscription_for_second_output = InscriptionId { txid, index: 0 };
    let inscription_for_third_output = InscriptionId { txid, index: 1 };
    let inscription_for_first_output = InscriptionId { txid, index: 2 };

    context.assert_inscription_location(
      inscription_for_second_output,
      SatPoint {
        outpoint: OutPoint { txid, vout: 1 },
        offset: 0,
      },
      Some(100 * COIN_VALUE),
    );

    context.assert_inscription_location(
      inscription_for_third_output,
      SatPoint {
        outpoint: OutPoint { txid, vout: 2 },
        offset: 0,
      },
      Some(150 * COIN_VALUE),
    );

    context.assert_inscription_location(
      inscription_for_first_output,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscriptions_in_different_inputs_with_pointers_to_same_output() {
  for context in Context::configurations() {
    context.mine_blocks(3);

    let first_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello jupiter".into()),
      ..default()
    };

    let second_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello mars".into()),
      pointer: Some(1u64.to_le_bytes().to_vec()),
      ..default()
    };

    let third_inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello world".into()),
      pointer: Some(2u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (1, 0, 0, first_inscription.to_witness()),
        (2, 0, 0, second_inscription.to_witness()),
        (3, 0, 0, third_inscription.to_witness()),
      ],
      outputs: 1,
      ..default()
    });

    context.mine_blocks(1);

    let first_inscription_id = InscriptionId { txid, index: 0 };
    let second_inscription_id = InscriptionId { txid, index: 1 };
    let third_inscription_id = InscriptionId { txid, index: 2 };

    context.assert_inscription_location(
      first_inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      second_inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 1,
      },
      Some(50 * COIN_VALUE + 1),
    );

    context.assert_inscription_location(
      third_inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 2,
      },
      Some(50 * COIN_VALUE + 2),
    );
  }
}

#[test]
fn inscriptions_with_pointers_to_same_sat_one_becomes_cursed_reinscriptions() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let inscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello jupiter".into()),
      ..default()
    };

    let cursed_reinscription = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("hello mars".into()),
      pointer: Some(0u64.to_le_bytes().to_vec()),
      ..default()
    };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[
        (1, 0, 0, inscription.to_witness()),
        (2, 0, 0, cursed_reinscription.to_witness()),
      ],
      outputs: 2,
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };
    let cursed_reinscription_id = InscriptionId { txid, index: 1 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    context.assert_inscription_location(
      cursed_reinscription_id,
      SatPoint {
        outpoint: OutPoint { txid, vout: 0 },
        offset: 0,
      },
      Some(50 * COIN_VALUE),
    );

    assert_eq!(context.inscription_number(inscription_id), 0);

    assert_eq!(
      context.inscription_number(cursed_reinscription_id),
      -1
    );
  }
}

#[test]
fn inscribe_into_fee() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });

    let blocks = context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: blocks[0].txs[0].txid.0,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn inscribe_into_fee_with_reduced_subsidy() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription.to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });

    let blocks = context.mine_blocks_with_subsidy(1, 25 * COIN_VALUE);

    let inscription_id = InscriptionId { txid, index: 0 };

    context.assert_inscription_location(
      inscription_id,
      SatPoint {
        outpoint: OutPoint {
          txid: blocks[0].txs[0].txid.0,
          vout: 0,
        },
        offset: 50 * COIN_VALUE,
      },
      Some(50 * COIN_VALUE),
    );
  }
}

#[test]
fn pre_jubilee_first_reinscription_after_cursed_inscription_is_blessed() {
  for context in Context::configurations() {
    context.mine_blocks(1);

    // Before the jubilee, an inscription on a sat using a pushnum opcode is
    // cursed and not vindicated.

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([])
      .push_opcode(opcodes::OP_PUSHNUM_1)
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert!(Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(!Charm::charms(entry.charms).contains(&Charm::Vindicated));

    let sat = entry.sat;

    assert_eq!(entry.inscription_number, -1);

    // Before the jubilee, reinscription on the same sat is not cursed and
    // not vindicated.

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 1, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert_eq!(entry.inscription_number, 0);

    assert!(!Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(!Charm::charms(entry.charms).contains(&Charm::Vindicated));

    assert_eq!(sat, entry.sat);

    // Before the jubilee, a third reinscription on the same sat is cursed
    // and not vindicated.

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 1, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert!(Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(!Charm::charms(entry.charms).contains(&Charm::Vindicated));

    assert_eq!(entry.inscription_number, -2);

    assert_eq!(sat, entry.sat);
  }
}

#[test]
fn post_jubilee_first_reinscription_after_vindicated_inscription_not_vindicated() {
  for context in Context::configurations() {
    context.mine_blocks(110);
    // After the jubilee, an inscription on a sat using a pushnum opcode is
    // vindicated and not cursed.

    let script = script::Builder::new()
      .push_opcode(opcodes::OP_FALSE)
      .push_opcode(opcodes::OP_IF)
      .push_slice(b"ord")
      .push_slice([])
      .push_opcode(opcodes::OP_PUSHNUM_1)
      .push_opcode(opcodes::OP_ENDIF)
      .into_script();

    let witness = Witness::from_slice(&[script.into_bytes(), Vec::new()]);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, witness)],
      ..default()
    });

    let inscription_id = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert!(!Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(Charm::charms(entry.charms).contains(&Charm::Vindicated));

    let sat = entry.sat;

    assert_eq!(entry.inscription_number, 0);

    // After the jubilee, a reinscription on the same is not cursed and not
    // vindicated.

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(111, 1, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert!(!Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(!Charm::charms(entry.charms).contains(&Charm::Vindicated));

    assert_eq!(entry.inscription_number, 1);

    assert_eq!(sat, entry.sat);

    // After the jubilee, a third reinscription on the same is vindicated and
    // not cursed.

    let inscription = Inscription::default();

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(112, 1, 0, inscription.to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    let inscription_id = InscriptionId { txid, index: 0 };

    let entry = context
      .get_inscription_entry(inscription_id)
      .unwrap()
      .unwrap();

    assert!(!Charm::charms(entry.charms).contains(&Charm::Cursed));

    assert!(Charm::charms(entry.charms).contains(&Charm::Vindicated));

    assert_eq!(entry.inscription_number, 2);

    assert_eq!(sat, entry.sat);
  }
}

#[test]
fn fee_spent_inscriptions_are_numbered_last_in_block() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
      fee: 50 * COIN_VALUE,
      ..default()
    });

    let a = InscriptionId { txid, index: 0 };

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(2, 0, 0, inscription("text/plain", "hello").to_witness())],
      ..default()
    });

    let b = InscriptionId { txid, index: 0 };

    context.mine_blocks(1);

    assert_eq!(context.inscription_number(a), 1);
    assert_eq!(context.inscription_number(b), 0);
  }
}

#[test]
fn same_tx_forward_parent_reference_does_not_panic() {
  for context in Context::configurations() {
    context.mine_blocks(2);

    let coinbase_1 = context.tx(1, 0);
    let coinbase_2 = context.tx(2, 0);

    // ord baut die Tx von Hand (bitcoin::Transaction): die txid haengt nicht vom Witness ab
    let output = vec![(coinbase_1.outputs[0].value + coinbase_2.outputs[0].value, context.script(false))];

    let txid = raw_tx(&[(coinbase_1.txid.0, 0, Vec::new(), Witness::new()), (coinbase_2.txid.0, 0, Vec::new(), Witness::new())], &output)
      .txid
      .0;

    let forward_parent_id = InscriptionId { txid, index: 1 };

    let witness_0 = Inscription {
      content_type: Some("text/plain".into()),
      body: Some("foo".into()),
      parents: vec![forward_parent_id.value()],
      ..default()
    }
    .to_witness();

    let witness_1 = inscription("text/plain", "bar").to_witness();

    let tx = raw_tx(&[(coinbase_1.txid.0, 0, Vec::new(), witness_0), (coinbase_2.txid.0, 0, Vec::new(), witness_1)], &output);
    assert_eq!(tx.txid.0, txid);

    context.state.borrow_mut().mempool.push(tx);

    context.mine_blocks(1);

    let child_id = InscriptionId { txid, index: 0 };

    assert_eq!(
      context.get_parents_by_inscription_id(child_id),
      Vec::<InscriptionId>::new(),
    );
  }
}

// ================================================================== eigene

/// Wie ord's lost_sats_are_tracked_correctly (dort mit --index-sats), hier ohne Sat-Index: ord schreibt dann
/// `inscription_updater.lost_sats` (Coinbase zahlt weniger als Subsidy + Gebuehren) – dieselben Zahlen
#[test]
fn lost_sats_are_tracked_without_sat_index() {
  let context = Context::builder().build();
  assert_eq!(context.statistic(Statistic::LostSats), 0);

  context.mine_blocks(1);
  assert_eq!(context.statistic(Statistic::LostSats), 0);

  context.mine_blocks_with_subsidy(1, 0);
  assert_eq!(context.statistic(Statistic::LostSats), 50 * COIN_VALUE);

  context.mine_blocks_with_subsidy(1, 0);
  assert_eq!(context.statistic(Statistic::LostSats), 100 * COIN_VALUE);

  context.mine_blocks(1);
  assert_eq!(context.statistic(Statistic::LostSats), 100 * COIN_VALUE);

}

// ================================================================== Runen (ord src/index/testing.rs)

impl Chain {
  /// Chain::network
  pub fn network(self) -> Network {
    match self {
      Chain::Regtest => Network::Regtest,
      Chain::Mainnet => Network::Bitcoin,
    }
  }

}

impl Context {
  /// index.block_count(): Bloecke einschliesslich ord's Genesis (Hoehe + 1)
  pub fn block_count(&self) -> usize {
    self.state.borrow().blocks.len()
  }

  /// mine_blocks_with_update(n, update): chaind indexiert jeden Block, sobald er da ist; ord's `update == false`
  /// (Kern dem Index voraus) laesst sich hier nicht nachstellen
  pub fn mine_blocks_with_update(&self, n: u64, _update: bool) -> Vec<Block> {
    self.mine_blocks(n)
  }

  pub fn assert_runes(
    &self,
    mut runes: impl AsMut<[(RuneId, RuneEntry)]>,
    mut balances: impl AsMut<[(OutPoint, Vec<(RuneId, u128)>)]>,
  ) {
    let runes = runes.as_mut();
    runes.sort_by_key(|(id, _)| *id);

    let balances = balances.as_mut();
    balances.sort_by_key(|(outpoint, _)| *outpoint);

    for (_, balances) in balances.iter_mut() {
      balances.sort_by_key(|(id, _)| *id);
    }

    assert_eq!(runes, self.ord.runes().unwrap());

    assert_eq!(balances, self.ord.get_rune_balances().unwrap());

    let mut outstanding: HashMap<RuneId, u128> = HashMap::new();

    for (_, balances) in balances {
      for (id, balance) in balances {
        *outstanding.entry(*id).or_default() += *balance;
      }
    }

    for (id, entry) in runes {
      assert_eq!(outstanding.get(id).copied().unwrap_or_default(), entry.supply() - entry.burned);
    }
  }

  pub fn etch(&self, runestone: Runestone, outputs: usize) -> (Txid, RuneId) {
    let block_count = self.block_count();

    self.mine_blocks(1);

    self.broadcast_tx(TransactionTemplate { inputs: &[(block_count, 0, 0, Witness::new())], p2tr: true, ..default() });

    self.mine_blocks(Runestone::COMMIT_CONFIRMATIONS.into());

    let mut witness = Witness::new();

    if let Some(etching) = runestone.etching {
      let tapscript = script::Builder::new().push_slice(etching.rune.unwrap().commitment().as_slice()).into_script();

      witness.push(tapscript);
    } else {
      witness.push(ScriptBuf::new());
    }

    witness.push([]);

    let txid = self.broadcast_tx(TransactionTemplate {
      inputs: &[(block_count + 1, 1, 0, witness)],
      op_return: Some(runestone.encipher()),
      outputs,
      ..default()
    });

    self.mine_blocks(1);

    (
      txid,
      RuneId { block: u64::try_from(block_count + usize::from(Runestone::COMMIT_CONFIRMATIONS) + 1).unwrap(), tx: 1 },
    )
  }
}

// ------------------------------------------------------------ Ord bis zur Spitze: die RAM-Schicht (2026-12-11)

impl Context {
  /// Ein eigener Ord-Index wie im Betrieb (ordrun: eigene Betraege, eigene Datenbank), mit den Einstellungen dieses
  /// Kontexts, ohne Bloecke
  fn own_ord(&self, name: &str) -> (Arc<OrdSink>, chaind_core::kv::Env) {
    let o = match self.ord.runes {
      Some(network) => OrdSink::with_runes(self.ord.heights, network),
      None => OrdSink::new(self.ord.heights),
    };
    let o = Arc::new(if self.ord.sats { o.with_sats() } else { o });
    o.set_blocks(Box::new(OwnStoreBlocks(self.store.clone())));
    let d = self.dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    let env = chaind_core::kv::Env::open(&d).unwrap();
    let mut w = env.write_txn().unwrap();
    o.open(&env, &mut w).unwrap();
    w.commit().unwrap();
    (o, env)
  }

  /// Bloecke from..=to in `w` des eigenen Ord-Index (wie ordrun auf die Platte und in die Schicht)
  fn own_blocks(&self, o: &OrdSink, w: &mut chaind_core::kv::RwTxn, from: u32, to: u32) -> Vec<[u8; 32]> {
    let state = self.state.borrow();
    let lookup = |txid: &Txid, vout: u32| -> Result<Option<(Vec<u8>, u32)>, String> {
      Ok(state.blocks.iter().enumerate().find_map(|(h, txs)| {
        txs.iter().find(|t| &t.txid.0 == txid).and_then(|t| t.outputs.get(vout as usize)).map(|o| (o.script_pubkey.clone(), h as u32))
      }))
    };
    (from..=to)
      .map(|h| {
        let id = self.store.id_at(h).unwrap().0;
        o.connect_own(w, &StoreBlocks(&self.store).block(h).unwrap(), h, id, &lookup).unwrap();
        id
      })
      .collect()
  }

  /// Auf die Platte bis `to`
  fn own_commit(&self, o: &OrdSink, env: &chaind_core::kv::Env, from: u32, to: u32) {
    let mut w = env.write_txn().unwrap();
    self.own_blocks(o, &mut w, from, to);
    w.commit().unwrap();
  }

  /// Die RAM-Schicht from..=to ueber der Platte (from - 1)
  fn own_layer(&self, o: &OrdSink, env: &chaind_core::kv::Env, from: u32, to: u32) {
    let mut w = env.write_txn().unwrap();
    let ids = self.own_blocks(o, &mut w, from, to);
    o.set_layer(Some(super::OrdLayer { layer: w.into_layer().unwrap(), settled: from - 1, top: to, ids }));
  }
}

/// Alle Eintraege, wie die Abfragen sie sehen (Platte + Schicht)
fn picture(o: &OrdSink) -> Vec<(Vec<u8>, Vec<u8>)> {
  o.db().unwrap().1.all(&o.read_txn().unwrap()).unwrap()
}

#[test]
fn a_ram_layer_shows_the_last_blocks_and_is_what_the_disk_holds_once_it_catches_up() {
  for context in Context::configurations() {
    context.mine_blocks(1);
    let txid = context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())], ..default() });
    let id = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);
    // moved on in block 3
    let moved = context.broadcast_tx(TransactionTemplate { inputs: &[(2, 1, 0, Default::default())], ..default() });
    context.mine_blocks(2);
    let (o, env) = context.own_ord("own-layer");
    // on disk up to block 1 (as at tip - LAG), blocks 2..=4 only in RAM
    context.own_commit(&o, &env, 1, 1);
    assert!(!o.inscription_exists(id).unwrap(), "not on disk yet");
    context.own_layer(&o, &env, 2, 4);
    assert!(o.inscription_exists(id).unwrap(), "seen from its first confirmation");
    assert_eq!(o.get_inscription_satpoint_by_id(id).unwrap().unwrap().outpoint, OutPoint { txid: moved, vout: 0 });
    assert_eq!(o.done(&o.read_txn().unwrap()).unwrap(), 4);
    let in_ram = picture(&o);
    // nothing of it is on disk
    assert_eq!(o.done(&env.read_txn().unwrap()).unwrap(), 1);
    // the disk catches up block by block under the layer: the picture stays the same
    for h in 2..=4 {
      context.own_commit(&o, &env, h, h);
      assert_eq!(picture(&o), in_ram, "disk at {h} under the layer");
    }
    // and without the layer the disk alone holds exactly what the layer showed
    o.set_layer(None);
    assert_eq!(picture(&o), in_ram);
  }
}

#[test]
fn a_reorg_inside_the_ram_layer_is_built_again_and_never_touches_the_disk() {
  // the context's own Ord (in the coin index's pass, no undo) stays LAG behind, as on the box
  let context = Context::builder().arg("--index-sats").lag(super::LAG).build();
  context.mine_blocks(2);
  let txid = context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, inscription("text/plain", "gone").to_witness())], ..default() });
  let id = InscriptionId { txid, index: 0 };
  context.mine_blocks(1);
  let (o, env) = context.own_ord("own-reorg");
  context.own_commit(&o, &env, 1, 1);
  context.own_layer(&o, &env, 2, 3);
  assert!(o.inscription_exists(id).unwrap());
  let disk = o.db().unwrap().1.all(&env.read_txn().unwrap()).unwrap();
  // block 3 goes, an empty block 3 comes
  let pinned = o.layer().unwrap();
  context.invalidate_tip();
  context.mine_blocks(1);
  // a query still holding the old layer: a reference into the replaced block is refused, never a wrong txid
  o.set_layer(Some(super::OrdLayer { layer: pinned.layer.clone(), settled: pinned.settled, top: pinned.top, ids: pinned.ids.clone() }));
  let refused = o.pinned(|| o.get_inscription_satpoint_by_id(id));
  assert!(refused.as_ref().is_err_and(|e| e.contains(super::REORG)), "{refused:?}");
  // the layer built again from the new chain: the inscription is gone, the disk is as it was
  context.own_layer(&o, &env, 2, 3);
  assert!(!o.inscription_exists(id).unwrap());
  assert_eq!(o.db().unwrap().1.all(&env.read_txn().unwrap()).unwrap(), disk);
}
