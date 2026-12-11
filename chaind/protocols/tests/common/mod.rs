//! Test chain for the protocols: chaind's real ltc index with the Ordinals sink and the ProtocolsSink after it, fed
//! with blocks mined here (adapted from chaind-ord's index test Context: transactions are serialized for real, the
//! coinbase is subsidy + fees unless given, block time = height).
#![allow(dead_code)]

use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::mempool::Mempool;
use chaind_core::module::Progress;
use chaind_core::ram::Pool;
use chaind_core::sink::BlockSink;
use chaind_core::store::ChainStore;
use chaind_core::ChainView;
use chaind_ltc::Index;
use chaind_ord::index::{Heights, OrdSink};
use chaind_ord::inscriptions::inscription_id::txid_hex;
use chaind_ord::inscriptions::Inscription;
use chaind_ord::script::{Builder, OP_ENDIF, OP_FALSE, OP_IF};
use chaind_protocols::rpc::{ProtoChain, RpcErr};
use chaind_protocols::store::{BlockHash, Plugin};
use chaind_protocols::{Config, ProtocolsSink};
use serde_json::Value;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub type Txid = [u8; 32];
pub const COIN: u64 = 100_000_000;
pub const SUBSIDY: u64 = 50 * COIN;
pub const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn test_params() -> &'static ChainParams {
  static P: OnceLock<ChainParams> = OnceLock::new();
  P.get_or_init(|| ChainParams { value_rules: None, block_rules: None, ..arcade_chain::params::LITECOIN_REGTEST.clone() })
}

/// P2WPKH 0014 + 20 bytes x
#[allow(non_snake_case)]
pub fn S(x: u8) -> Vec<u8> {
  let mut v = vec![0x00, 20];
  v.extend([x; 20]);
  v
}

pub fn hex(b: &[u8]) -> String {
  chaind_protocols::addr::hex(b)
}

/// A reveal witness: one envelope with content type and body
pub fn reveal(content_type: &str, body: &str) -> Vec<Vec<u8>> {
  reveal_bytes(content_type, body.as_bytes())
}

pub fn reveal_bytes(content_type: &str, body: &[u8]) -> Vec<Vec<u8>> {
  witness(Inscription { content_type: Some(content_type.into()), body: Some(body.into()), ..Default::default() })
}

pub fn witness(i: Inscription) -> Vec<Vec<u8>> {
  i.to_witness().0
}

/// An envelope with raw pushes: OP_FALSE OP_IF "ord" <pushes> OP_ENDIF, as tapscript + empty control block
pub fn envelope(pushes: &[&[u8]]) -> Vec<Vec<u8>> {
  let mut b = Builder::new().push_opcode(OP_FALSE).push_opcode(OP_IF).push_slice(b"ord");
  for p in pushes {
    b = b.push_slice(p);
  }
  vec![b.push_opcode(OP_ENDIF).into_bytes(), Vec::new()]
}

/// A tapscript given as raw bytes
pub fn tapscript(script: Vec<u8>) -> Vec<Vec<u8>> {
  vec![script, Vec::new()]
}

fn compact(v: &mut Vec<u8>, n: usize) {
  arcade_chain::encode::write_varint(v, n as u64);
}

pub fn raw_tx(inputs: &[(Txid, u32, Vec<u8>, Vec<Vec<u8>>)], outputs: &[(u64, Vec<u8>)]) -> Tx {
  let segwit = inputs.iter().any(|i| !i.3.is_empty());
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
      compact(&mut v, witness.len());
      for element in witness {
        compact(&mut v, element.len());
        v.extend(element);
      }
    }
  }
  v.extend(0u32.to_le_bytes());
  Tx::parse(&v).unwrap()
}

struct OwnStoreBlocks(Arc<ChainStore>);

impl chaind_core::sink::BlockSource for OwnStoreBlocks {
  fn block(&self, height: u32) -> Option<Block> {
    Block::parse_with(&self.0.block(height)?, &test_params().format).ok()
  }
}

pub struct Builder_ {
  bitcoin: bool,
  jubilee: u32,
  late: bool,
}

impl Builder_ {
  /// The jubilee height of the test chain (default far away)
  pub fn jubilee(mut self, h: u32) -> Self {
    self.jubilee = h;
    self
  }

  /// A second, dormant ProtocolsSink (own table) that can be activated later
  pub fn late_sink(mut self) -> Self {
    self.late = true;
    self
  }

  /// BRC-20 / SNS / .bitmap on Bitcoin with a stand-in EVM (Fake)
  pub fn bitcoin(mut self) -> Self {
    self.bitcoin = true;
    self
  }

  pub fn build(self) -> Context {
    Context::start(self.jubilee, self.late, self.bitcoin)
  }
}

pub struct Context {
  pub i: Arc<Index>,
  pub ord: Arc<OrdSink>,
  pub proto: Arc<ProtocolsSink>,
  pub late: Option<Arc<ProtocolsSink>>,
  /// the stand-in EVM (bitcoin())
  pub fake: Option<Arc<Fake>>,
  dir: std::path::PathBuf,
  pub store: Arc<ChainStore>,
  progress: Arc<Progress>,
  run: Option<std::thread::JoinHandle<()>>,
  blocks: RefCell<Vec<Vec<Tx>>>,
  mempool: RefCell<Vec<Tx>>,
  nonce: RefCell<u32>,
}

impl Drop for Context {
  fn drop(&mut self) {
    self.progress.stop.store(true, Ordering::SeqCst);
    self.progress.wake();
    if let Some(t) = self.run.take() {
      let _ = t.join();
    }
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

/// The protocol config of the test chain: replay floor 1 (chaind indexes from block 1)
pub fn config(jubilee: u32) -> Config {
  Config { start: 1, jubilee, network: "main", network_report: "Mainnet", chain: chaind_protocols::Chain::Litecoin }
}

impl Context {
  pub fn builder() -> Builder_ {
    Builder_ { jubilee: 1_000_000, late: false, bitcoin: false }
  }

  pub fn new() -> Context {
    Context::builder().build()
  }

  fn start(jubilee: u32, late: bool, bitcoin: bool) -> Context {
    static N: AtomicU32 = AtomicU32::new(0);
    let tag = format!("proto{}", N.fetch_add(1, Ordering::SeqCst));
    let dir = std::env::temp_dir().join(format!("chaind-protocols-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ord = Arc::new(OrdSink::new(Heights { first_inscription: 0, jubilee, coin: chaind_ord::sat::Coin::Litecoin }));
    let cfg = if bitcoin { btc_config() } else { config(jubilee) };
    let proto = Arc::new(ProtocolsSink::new(cfg, ord.clone()));
    let fake = bitcoin.then(|| Arc::new(Fake::default()));
    if let Some(f) = &fake {
      proto.set_prog(f.clone());
    }
    let mut sinks: Vec<Arc<dyn BlockSink>> = vec![ord.clone(), proto.clone()];
    let late = late.then(|| Arc::new(ProtocolsSink::new(config(jubilee), ord.clone()).with_table("protocols_late").dormant()));
    if let Some(l) = &late {
      sinks.push(l.clone());
    }
    let i = Arc::new(Index::open_with(&dir, sinks).unwrap());
    let store = Arc::new(ChainStore::open(&dir.join("blocks")).unwrap());
    ord.set_blocks(Box::new(OwnStoreBlocks(store.clone())));
    let progress = Arc::new(Progress::default());
    progress.live.store(true, Ordering::SeqCst);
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
      proto,
      late,
      fake,
      dir,
      store,
      progress,
      run,
      blocks: RefCell::new(vec![Vec::new()]),
      mempool: RefCell::new(Vec::new()),
      nonce: RefCell::new(0),
    }
  }

  pub fn height(&self) -> u32 {
    self.blocks.borrow().len() as u32 - 1
  }

  pub fn tx(&self, h: usize, i: usize) -> Tx {
    self.blocks.borrow()[h][i].clone()
  }

  pub fn txid(&self, h: usize, i: usize) -> Txid {
    self.tx(h, i).txid.0
  }

  /// "<txid>i<n>" of an inscription revealed in tx (h, i)
  pub fn id(&self, h: usize, i: usize, n: u32) -> String {
    format!("{}i{n}", txid_hex(&self.txid(h, i)))
  }

  pub fn id_of(txid: &Txid, n: u32) -> String {
    format!("{}i{n}", txid_hex(txid))
  }

  fn output_value(&self, txid: &Txid, vout: u32) -> u64 {
    let b = self.blocks.borrow();
    let m = self.mempool.borrow();
    b.iter().flatten().chain(m.iter()).find(|t| &t.txid.0 == txid).unwrap().outputs[vout as usize].value
  }

  fn fresh_script(&self) -> Vec<u8> {
    let mut n = self.nonce.borrow_mut();
    *n += 1;
    let mut v = vec![0x00, 20, 0xee];
    v.extend(&n.to_le_bytes());
    v.extend([0xee; 15]);
    v
  }

  /// A transaction into the mempool: inputs (block, tx, vout, witness), outputs (value, script)
  pub fn send(&self, inputs: &[(usize, usize, u32, Vec<Vec<u8>>)], outputs: &[(u64, Vec<u8>)]) -> Txid {
    let input: Vec<_> = inputs
      .iter()
      .map(|(h, t, vout, w)| {
        let txid = if *h == usize::MAX { self.mempool.borrow()[*t].txid.0 } else { self.txid(*h, *t) };
        (txid, *vout, Vec::new(), w.clone())
      })
      .collect();
    let tx = raw_tx(&input, outputs);
    let txid = tx.txid.0;
    self.mempool.borrow_mut().push(tx);
    txid
  }

  /// Mine the mempool; coinbase = subsidy + fees to a fresh script
  pub fn mine(&self) -> u32 {
    let fees = self.fees();
    let s = self.fresh_script();
    self.mine_cb(&[(SUBSIDY + fees, s)])
  }

  pub fn mine_n(&self, n: u32) {
    for _ in 0..n {
      self.mine();
    }
  }

  /// Fees of the mempool
  pub fn fees(&self) -> u64 {
    let m = self.mempool.borrow().clone();
    let mut fees = 0;
    for tx in &m {
      let input: u64 = tx.inputs.iter().map(|i| self.output_value(&i.prevout.txid.0, i.prevout.vout)).sum();
      let output: u64 = tx.outputs.iter().map(|o| o.value).sum();
      fees += input - output;
    }
    fees
  }

  /// Mine the mempool with these coinbase outputs
  pub fn mine_cb(&self, cb: &[(u64, Vec<u8>)]) -> u32 {
    let h = self.height() + 1;
    let mempool = std::mem::take(&mut *self.mempool.borrow_mut());
    let mut script_sig = vec![4];
    script_sig.extend(h.to_le_bytes());
    let coinbase = raw_tx(&[([0; 32], u32::MAX, script_sig, Vec::new())], cb);
    let mut txs = vec![coinbase];
    txs.extend(mempool);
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
    self.progress.htip.store(h, Ordering::SeqCst);
    self.progress.stored.store(h, Ordering::SeqCst);
    assert!(self.wait_index(h), "the index did not get past block {h}");
    self.blocks.borrow_mut().push(b.txs.clone());
    h
  }

  fn wait_index(&self, h: u32) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(20) {
      if self.progress.indexed.load(Ordering::SeqCst) == h && self.i.indexed() == h {
        return true;
      }
      self.progress.wake();
      std::thread::sleep(std::time::Duration::from_micros(200));
    }
    false
  }

  /// Wake the index until `sink` has caught up with the Ordinals sink
  pub fn wait_caught_up(&self, sink: &ProtocolsSink) {
    let t0 = std::time::Instant::now();
    loop {
      let (env, _) = sink.db().unwrap();
      let r = env.read_txn().unwrap();
      let ord = self.ord.done(&r).unwrap();
      if sink.stored_done(&r).unwrap() == Some(ord) && ord == self.height() {
        return;
      }
      drop(r);
      assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the sink did not catch up");
      self.progress.wake();
      std::thread::sleep(std::time::Duration::from_millis(5));
    }
  }

  pub fn rpc(&self, method: &str, params: Value) -> Result<Value, RpcErr> {
    self.rpc_on(&self.proto, method, params)
  }

  pub fn rpc_on(&self, sink: &ProtocolsSink, method: &str, params: Value) -> Result<Value, RpcErr> {
    let p = if params.is_null() { vec![] } else { vec![params] };
    chaind_protocols::rpc::call(sink, &View(self), method, &p).expect("a protocols method")
  }

  pub fn ok(&self, method: &str, params: Value) -> Value {
    self.rpc(method, params).unwrap_or_else(|e| panic!("{method}: {e:?}"))
  }

  /// The per-block hash record of a plugin
  pub fn hash(&self, p: Plugin, h: u32) -> BlockHash {
    self.proto.read(|r, db| Ok(db.get(r, &p.key_hash(h))?.and_then(|v| BlockHash::load(&v)).unwrap())).unwrap()
  }

  /// The rows of a plugin in block h are exactly these
  #[track_caller]
  pub fn assert_rows(&self, p: Plugin, h: u32, rows: &[String]) {
    let got = self.hash(p, h);
    assert_eq!((got.count as usize, got.block), (rows.len(), chaind_protocols::hash::rows_hash(rows)), "rows of {p:?} at {h}: expected {rows:?}");
  }

  pub fn dump(&self, sink: &ProtocolsSink) -> Vec<(Vec<u8>, Vec<u8>)> {
    sink.read(|r, db| db.dump(r)).unwrap()
  }
}

struct View<'a>(&'a Context);

impl ProtoChain for View<'_> {
  fn ready(&self) -> Result<(), RpcErr> {
    Ok(())
  }
  fn block_hash(&self, height: u32) -> Option<String> {
    if height == 0 {
      return Some(test_params().genesis_hash().to_hex());
    }
    self.0.store.id_at(height).map(|h| h.to_hex())
  }
  fn block_time(&self, height: u32) -> Option<u32> {
    (height <= self.0.height()).then_some(height)
  }
  fn block(&self, height: u32) -> Option<Block> {
    Block::parse_with(&self.0.store.block(height)?, &test_params().format).ok()
  }
  fn source_tip(&self) -> u32 {
    self.0.height()
  }
}

thread_local! {
  static FUND: RefCell<usize> = const { RefCell::new(1) };
}

impl Context {
  /// A new context with `n` blocks mined (their coinbases fund the reveals)
  pub fn funded(n: u32) -> Context {
    let c = Context::new();
    c.mine_n(n);
    FUND.with(|f| *f.borrow_mut() = 1);
    c
  }

  /// The next unused coinbase (block, 0, 0), worth SUBSIDY
  pub fn fund(&self) -> (usize, usize, u32) {
    let h = FUND.with(|f| {
      let mut f = f.borrow_mut();
      let h = *f;
      *f += 1;
      h
    });
    assert!(h as u32 <= self.height(), "out of funding coinbases");
    (h, 0, 0)
  }

  /// A reveal of one inscription into one output owned by `owner`
  pub fn inscribe(&self, content_type: &str, body: &str, owner: &[u8]) -> Txid {
    self.inscribe_w(reveal(content_type, body), owner)
  }

  pub fn inscribe_w(&self, w: Vec<Vec<u8>>, owner: &[u8]) -> Txid {
    let (h, t, v) = self.fund();
    self.send(&[(h, t, v, w)], &[(SUBSIDY, owner.to_vec())])
  }

  /// Where a txid is: (block, position)
  pub fn pos(&self, txid: &Txid) -> (usize, usize) {
    for (h, b) in self.blocks.borrow().iter().enumerate() {
      if let Some(i) = b.iter().position(|t| &t.txid.0 == txid) {
        return (h, i);
      }
    }
    panic!("tx not mined")
  }

  /// Spend output `vout` of a mined tx to these outputs
  pub fn spend(&self, txid: &Txid, vout: u32, outputs: &[(u64, Vec<u8>)]) -> Txid {
    let (h, i) = self.pos(txid);
    self.send(&[(h, i, vout, Vec::new())], outputs)
  }
}

/// Ord up to the tip (2026-12-11): an Ord index of its own with its protocols, as on the box (ordrun: own values, own
/// database), for the RAM layer
pub struct Own {
  pub ord: Arc<OrdSink>,
  pub proto: Arc<ProtocolsSink>,
  pub env: chaind_core::kv::Env,
}

impl Context {
  pub fn own(&self, name: &str) -> Own {
    self.own_with(name, None)
  }

  /// As `own`, on Bitcoin with a stand-in EVM
  pub fn own_btc(&self, name: &str, fake: Arc<Fake>) -> Own {
    self.own_with(name, Some(fake))
  }

  fn own_with(&self, name: &str, fake: Option<Arc<Fake>>) -> Own {
    let ord = Arc::new(OrdSink::new(Heights { first_inscription: 0, jubilee: 1_000_000, coin: chaind_ord::sat::Coin::Litecoin }));
    ord.set_blocks(Box::new(OwnStoreBlocks(self.store.clone())));
    let cfg = if fake.is_some() { btc_config() } else { config(1_000_000) };
    let proto = Arc::new(ProtocolsSink::new(cfg, ord.clone()));
    if let Some(f) = fake {
      proto.set_prog(f);
    }
    let d = self.dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    let env = chaind_core::kv::Env::open(&d).unwrap();
    let mut w = env.write_txn().unwrap();
    ord.open(&env, &mut w).unwrap();
    proto.open(&env, &mut w).unwrap();
    w.commit().unwrap();
    Own { ord, proto, env }
  }

  /// Blocks from..=to into `w`: Ord, then its protocols (as ordrun does)
  fn own_blocks(&self, o: &Own, w: &mut chaind_core::kv::RwTxn, from: u32, to: u32) -> Vec<[u8; 32]> {
    // as ordrun: the EVM back to the table first
    o.proto.prog_to_table(w).unwrap();
    let blocks = self.blocks.borrow();
    let lookup = |txid: &Txid, vout: u32| -> Result<Option<(Vec<u8>, u32)>, String> {
      Ok(blocks.iter().enumerate().find_map(|(h, txs)| {
        txs.iter().find(|t| &t.txid.0 == txid).and_then(|t| t.outputs.get(vout as usize)).map(|o| (o.script_pubkey.clone(), h as u32))
      }))
    };
    (from..=to)
      .map(|h| {
        let id = self.store.id_at(h).unwrap().0;
        let b = Block::parse_with(&self.store.block(h).unwrap(), &test_params().format).unwrap();
        o.ord.connect_own(w, &b, h, id, &lookup).unwrap();
        o.proto.connect(w, &b, h, &[]).unwrap();
        id
      })
      .collect()
  }

  /// On disk
  pub fn own_commit(&self, o: &Own, from: u32, to: u32) {
    let mut w = o.env.write_txn().unwrap();
    self.own_blocks(o, &mut w, from, to);
    o.proto.prog_commit().unwrap();
    w.commit().unwrap();
  }

  /// In RAM above the disk (from - 1)
  pub fn own_layer(&self, o: &Own, from: u32, to: u32) {
    let mut w = o.env.write_txn().unwrap();
    let ids = self.own_blocks(o, &mut w, from, to);
    o.ord.set_layer(Some(chaind_ord::index::OrdLayer { layer: w.into_layer().unwrap(), settled: from - 1, top: to, ids }));
  }
}

/// The Bitcoin protocol config of the test chain (testnet4 addresses), replay floor 1 as `config`
pub fn btc_config() -> Config {
  Config { start: 1, jubilee: 0, network: "testnet4", network_report: "Testnet4", chain: chaind_protocols::Chain::Bitcoin }
}

impl Context {
  /// `funded` on Bitcoin with the stand-in EVM
  pub fn funded_btc(n: u32) -> Context {
    let c = Context::builder().bitcoin().build();
    c.mine_n(n);
    FUND.with(|f| *f.borrow_mut() = 1);
    c
  }

  pub fn fake(&self) -> &Fake {
    self.fake.as_deref().expect("a Bitcoin context")
  }
}

/// A stand-in for brc20-prog: one EVM account per (script, ticker), every call logged. Its EVM blocks: the genesis and
/// Bitcoin block 0 are there from the start (the tests' chain indexes from block 1), so Bitcoin block h is EVM h+1.
pub struct Fake {
  pub calls: Mutex<Vec<String>>,
  bal: Mutex<std::collections::HashMap<(String, String), u128>>,
  /// events of the block being built, then per EVM block
  pending: Mutex<Vec<chaind_protocols::prog::ProgEvent>>,
  blocks: Mutex<Vec<Vec<chaind_protocols::prog::ProgEvent>>>,
  /// EVM blocks at the last commit
  committed: Mutex<usize>,
  /// a withdraw more than this fails (the EVM's own rules)
  pub refuse_above: Mutex<u128>,
}

impl Default for Fake {
  fn default() -> Fake {
    Fake {
      calls: Mutex::new(Vec::new()),
      bal: Mutex::new(Default::default()),
      pending: Mutex::new(Vec::new()),
      blocks: Mutex::new(vec![Vec::new(), Vec::new()]),
      committed: Mutex::new(2),
      refuse_above: Mutex::new(u128::MAX),
    }
  }
}

impl Fake {
  pub fn calls(&self) -> Vec<String> {
    self.calls.lock().unwrap().clone()
  }

  /// The EVM wallet of a script (any fixed 20 bytes)
  pub fn wallet(pk: &str) -> String {
    format!("0x{}", &chaind_protocols::addr::hex(&chaind_protocols::hash::sha256(pk.as_bytes()))[..40])
  }

  pub fn contract(ticker: &str) -> String {
    format!("0x{}", &chaind_protocols::addr::hex(&chaind_protocols::hash::sha256(ticker.as_bytes()))[24..])
  }

  fn log(&self, s: String) {
    self.calls.lock().unwrap().push(s);
  }
}

impl chaind_protocols::prog::Prog for Fake {
  fn deposit(&self, to: &str, ticker: &str, amount: u128, b: &chaind_protocols::prog::BlockInfo, tx_idx: u64, id: &str) -> Result<(), String> {
    self.log(format!("deposit;{to};{ticker};{amount};{};{tx_idx};{id}", b.height));
    let mut bal = self.bal.lock().unwrap();
    let mut p = self.pending.lock().unwrap();
    if !bal.keys().any(|k| k.1 == ticker) {
      p.push(chaind_protocols::prog::ProgEvent::Created { ticker: ticker.into(), contract: Fake::contract(ticker) });
    }
    *bal.entry((to.into(), ticker.into())).or_default() += amount;
    let t = (chaind_protocols::prog::ZERO_ADDRESS.to_string(), Fake::wallet(to), amount);
    p.push(chaind_protocols::prog::ProgEvent::Transfer { contract: Fake::contract(ticker), transfer: Ok(t) });
    Ok(())
  }
  fn withdraw(&self, from: &str, ticker: &str, amount: u128, b: &chaind_protocols::prog::BlockInfo, tx_idx: u64, id: &str) -> Result<bool, String> {
    self.log(format!("withdraw;{from};{ticker};{amount};{};{tx_idx};{id}", b.height));
    let mut bal = self.bal.lock().unwrap();
    let have = bal.get(&(from.to_string(), ticker.to_string())).copied().unwrap_or(0);
    if amount > have || amount > *self.refuse_above.lock().unwrap() {
      return Ok(false);
    }
    bal.insert((from.into(), ticker.into()), have - amount);
    let t = (Fake::wallet(from), chaind_protocols::prog::ZERO_ADDRESS.to_string(), amount);
    self.pending.lock().unwrap().push(chaind_protocols::prog::ProgEvent::Transfer { contract: Fake::contract(ticker), transfer: Ok(t) });
    Ok(true)
  }
  fn deploy(&self, from: &str, data: Option<&str>, base64: Option<&str>, b: &chaind_protocols::prog::BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> Result<(), String> {
    self.log(format!("deploy;{from};{data:?};{base64:?};{};{tx_idx};{id};{byte_len};{btc_txid}", b.height));
    Ok(())
  }
  fn call(&self, from: &str, contract: Option<&str>, ci: Option<&str>, data: Option<&str>, base64: Option<&str>, b: &chaind_protocols::prog::BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> Result<(), String> {
    self.log(format!("call;{from};{contract:?};{ci:?};{data:?};{base64:?};{};{tx_idx};{id};{byte_len};{btc_txid}", b.height));
    Ok(())
  }
  fn transact(&self, data: Option<&str>, base64: Option<&str>, b: &chaind_protocols::prog::BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> Result<u64, String> {
    self.log(format!("transact;{data:?};{base64:?};{};{tx_idx};{id};{byte_len};{btc_txid}", b.height));
    Ok(2)
  }
  fn finalise(&self, b: &chaind_protocols::prog::BlockInfo, tx_count: u64) -> Result<(), String> {
    if tx_count > 0 {
      self.log(format!("finalise;{};{tx_count}", b.height));
    }
    let ev = std::mem::take(&mut *self.pending.lock().unwrap());
    self.blocks.lock().unwrap().push(ev);
    Ok(())
  }
  fn balance(&self, pkscript: &str, ticker: &str) -> Result<u128, String> {
    Ok(self.bal.lock().unwrap().get(&(pkscript.to_string(), ticker.to_string())).copied().unwrap_or(0))
  }
  fn latest(&self) -> Result<u64, String> {
    Ok(self.blocks.lock().unwrap().len() as u64 - 1)
  }
  fn discard(&self) -> Result<(), String> {
    let n = *self.committed.lock().unwrap();
    self.blocks.lock().unwrap().truncate(n);
    Ok(())
  }
  fn reorg(&self, to: u64) -> Result<(), String> {
    assert!(self.latest()? - to <= 10, "the EVM takes back at most 10 blocks");
    self.blocks.lock().unwrap().truncate(to as usize + 1);
    Ok(())
  }
  fn block_extras(&self, evm_block: u64) -> Result<(String, Vec<chaind_protocols::prog::ProgEvent>), String> {
    let b = self.blocks.lock().unwrap();
    let ev = b.get(evm_block as usize).ok_or_else(|| format!("fake: no EVM block {evm_block}"))?.clone();
    Ok((format!("{evm_block:064x}"), ev))
  }
  fn commit(&self) -> Result<(), String> {
    *self.committed.lock().unwrap() = self.blocks.lock().unwrap().len();
    Ok(())
  }
}
